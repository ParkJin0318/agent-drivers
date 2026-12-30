use std::fs;
use std::path::Path;

use agent_core::app_name;
use agent_core::paths::{basename, join, modified_ms, names_in, read_text};
use indexmap::{IndexMap, IndexSet};
use jskit::json::{pretty, stringify};
use jskit::regex::RegexExt;
use jskit::{Result, bail, re, string_enum, text, time};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::paths::remove_all;

pub fn agy_plugin_mark() -> String {
    format!(".{}-pack", app_name())
}

pub const AGY_PACK_HOOKS: &str = "hooks/agy-hooks.json";
const PACK_FOLDERS: [&str; 3] = ["skills", "agents", "hooks"];
const CONVERSION: &str = "3";

pub fn agy_pack_name(pack: &str, name: &str) -> String {
    format!("{pack}-{name}")
}

const ALL_AGENT_TOOLS: &[&str] = &["read_file", "edit_file", "write_file", "run_command", "manage_task", "search_web"];

fn native_tools(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "Read" | "Glob" | "Grep" => &["read_file"],
        "Edit" | "MultiEdit" => &["edit_file"],
        "Write" => &["write_file"],
        "Bash" => &["run_command", "manage_task"],
        "WebSearch" | "WebFetch" => &["search_web"],
        _ => return None,
    })
}

fn stripped<'a>(text: &'a str, start: &[char], end: &[char]) -> &'a str {
    let text = text.strip_prefix(start).unwrap_or(text);
    text.strip_suffix(end).unwrap_or(text)
}

fn agent_tools(granted: Option<&str>) -> Vec<String> {
    let Some(granted) = granted.filter(|granted| !text::trim(granted).is_empty()) else {
        return ALL_AGENT_TOOLS.iter().map(|&tool| tool.to_owned()).collect();
    };
    let mut mapped = IndexSet::new();
    for name in stripped(granted, &['['], &[']']).split(',') {
        let name = stripped(text::trim(name), &['"', '\''], &['"', '\'']);
        if let Some(native) = native_tools(name) {
            mapped.extend(native.iter().map(|&tool| tool.to_owned()));
        } else if let Some(mcp) = re!(r"^mcp__([^_]+(?:_[^_]+)*)__(.+)$").groups(name) {
            mapped.insert(format!("mcp_{}_{}", mcp[1].as_deref().unwrap_or(""), mcp[2].as_deref().unwrap_or("")));
        }
    }
    mapped.into_iter().collect()
}

struct Frontmatter<'a> {
    lines: Vec<&'a str>,
    body: &'a str,
}

fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let last = lines.len() - 1;
    for line in &mut lines[..last] {
        *line = line.strip_suffix('\r').unwrap_or(line);
    }
    lines
}

fn split_frontmatter(text: &str) -> Frontmatter<'_> {
    let Some(found) = re!(r"^---\r?\n([\s\S]*?)\r?\n---[ \t]*\r?\n?").captures(text).ok().flatten() else {
        return Frontmatter { lines: Vec::new(), body: text };
    };
    Frontmatter { lines: split_lines(found.get(1).map_or("", |part| part.as_str())), body: &text[found.get(0).map_or(0, |whole| whole.end())..] }
}

fn is_continued(line: &str) -> bool {
    line.starts_with(text::is_space)
}

fn frontmatter_field(lines: &[&str], key: &str) -> Option<String> {
    let at = lines.iter().position(|line| line.strip_prefix(key).is_some_and(|rest| rest.starts_with(':')))?;
    let mut field = vec![text::trim(&lines[at][key.len() + 1..])];
    field.extend(lines[at + 1..].iter().take_while(|line| is_continued(line)));
    Some(field.join("\n"))
}

fn convert_skill(text: &str, name: &str) -> String {
    let Frontmatter { lines, body } = split_frontmatter(text);
    let mut kept = String::new();
    let mut dropping = false;
    for line in lines {
        dropping = line.starts_with("name:") || (dropping && is_continued(line));
        if !dropping {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    format!("---\nname: {name}\n{kept}---\n{body}")
}

fn convert_agent(text: &str, name: &str) -> String {
    let Frontmatter { lines, body } = split_frontmatter(text);
    let description =
        frontmatter_field(&lines, "description").unwrap_or_else(|| stringify(text::slice(text::trim(body).split('\n').next().unwrap_or(""), 0, 200)));
    let tools = agent_tools(frontmatter_field(&lines, "tools").as_deref()).join(", ");
    format!("---\nname: {name}\ndescription: {description}\nsubagent: true\nmainAgent: false\ntools: [{tools}]\n---\n{body}")
}

string_enum! {
    pub enum AgyPluginState { Ours = "ours", Stale = "stale", Foreign = "foreign", Absent = "absent" }
}

fn pack_manifest(pack: &str) -> Map<String, Value> {
    let source = read_text(&join(pack, &[".claude-plugin", "plugin.json"])).ok().and_then(|text| jskit::json::parse(&text)).unwrap_or_default();
    let field = |key: &str| source.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned);
    let mut manifest = Map::new();
    manifest.insert("name".to_owned(), field("name").unwrap_or_else(|| basename(pack).to_owned()).into());
    for key in ["version", "description"] {
        if let Some(text) = field(key) {
            manifest.insert(key.to_owned(), text.into());
        }
    }
    manifest
}

struct PluginMark {
    source: String,
    fingerprint: String,
}

fn read_mark(target: &str) -> Option<PluginMark> {
    let mark = read_text(&join(target, &[&agy_plugin_mark()])).ok()?;
    let mut lines = mark.split('\n').map(|line| text::trim(line).to_owned());
    Some(PluginMark { source: lines.next().unwrap_or_default(), fingerprint: lines.next().unwrap_or_default() })
}

pub fn agy_plugin_state(target: &str, pack: Option<&str>) -> AgyPluginState {
    let Ok(stat) = fs::symlink_metadata(target) else { return AgyPluginState::Absent };
    match read_mark(target).filter(|_| stat.is_dir()) {
        None => AgyPluginState::Foreign,
        Some(mark) if pack.is_none_or(|pack| mark.source == pack) => AgyPluginState::Ours,
        Some(_) => AgyPluginState::Stale,
    }
}

pub fn agy_plugin_source(target: &str) -> Option<String> {
    read_mark(target).map(|mark| mark.source)
}

fn visit(hash: &mut Sha256, path: &str, relative: &str) -> Result<()> {
    let Ok(stat) = fs::metadata(path) else { return Ok(()) };
    if !stat.is_dir() {
        hash.update(format!("{relative}:{}:{}\n", stat.len(), modified_ms(&stat).trunc() as i64));
        return Ok(());
    }
    let mut names = names_in(path)?;
    names.sort_by(|lhs, rhs| text::compare(lhs, rhs));
    for name in names {
        visit(hash, &join(path, &[&name]), &format!("{relative}/{name}"))?;
    }
    Ok(())
}

pub fn pack_fingerprint(pack: &str) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(CONVERSION);
    for folder in PACK_FOLDERS {
        visit(&mut hash, &join(pack, &[folder]), folder)?;
    }
    visit(&mut hash, &join(pack, &[".claude-plugin", "plugin.json"]), "plugin.json")?;
    Ok(hash.finalize().iter().take(12).map(|byte| format!("{byte:02x}")).collect())
}

const STAGING_STALE_MS: f64 = 60_000.0;

fn is_stale_staging(path: &str, name: &str) -> bool {
    re!(r"\.[0-9]+\.[0-9]{13}$").test(name) && fs::metadata(path).is_ok_and(|stat| time::now_ms() as f64 - modified_ms(&stat) > STAGING_STALE_MS)
}

fn swap_directory(target: &str, build: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let staging = format!("{target}.{}.{}", std::process::id(), time::now_ms());
    remove_all(&staging)?;
    fs::create_dir_all(&staging)?;
    let swap = || -> Result<()> {
        build(&staging)?;
        remove_all(target)?;
        fs::rename(&staging, target)?;
        Ok(())
    };
    swap().inspect_err(|_| {
        let _ = remove_all(&staging);
    })
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    let stat = fs::metadata(source)?;
    if stat.is_dir() {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            let name = entry?.file_name();
            copy_tree(&source.join(&name), &target.join(&name))?;
        }
        fs::set_permissions(target, stat.permissions())?;
    } else if stat.is_file() {
        fs::copy(source, target)?;
    } else {
        bail!("cannot copy a special file: {}", source.display());
    }
    Ok(())
}

pub fn write_agy_plugin(target: &str, pack: &str) -> Result<bool> {
    let fingerprint = pack_fingerprint(pack)?;
    if read_mark(target).is_some_and(|mark| mark.source == pack && mark.fingerprint == fingerprint) {
        return Ok(false);
    }
    let manifest = pack_manifest(pack);
    let pack_name = manifest["name"].as_str().unwrap_or_default().to_owned();
    swap_directory(target, |staging| {
        fs::write(join(staging, &["plugin.json"]), format!("{}\n", pretty(&manifest)))?;
        let hooks = join(pack, &[AGY_PACK_HOOKS]);
        if Path::new(&hooks).exists() {
            fs::write(join(staging, &["hooks.json"]), read_text(&hooks)?)?;
        }
        let hooks = join(pack, &["hooks"]);
        if Path::new(&hooks).exists() {
            copy_tree(Path::new(&hooks), &Path::new(staging).join("hooks"))?;
            for definition in ["hooks.json", "agy-hooks.json"] {
                remove_all(&join(staging, &["hooks", definition]))?;
            }
        }
        for skill in folder_names(&join(pack, &["skills"])) {
            let source = join(pack, &["skills", &skill]);
            let definition = join(&source, &["SKILL.md"]);
            if !Path::new(&definition).exists() {
                continue;
            }
            let name = agy_pack_name(&pack_name, &skill);
            let copied = join(staging, &["skills", &name]);
            fs::create_dir_all(join(staging, &["skills"]))?;
            copy_tree(Path::new(&source), Path::new(&copied))?;
            fs::write(join(&copied, &["SKILL.md"]), convert_skill(&read_text(&definition)?, &name))?;
        }
        for file in file_names(&join(pack, &["agents"])) {
            let Some(agent) = file.strip_suffix(".md") else { continue };
            let name = agy_pack_name(&pack_name, agent);
            fs::create_dir_all(join(staging, &["agents"]))?;
            let source = read_text(&join(pack, &["agents", &file]))?;
            fs::write(join(staging, &["agents", &format!("{name}.md")]), convert_agent(&source, &name))?;
        }
        fs::write(join(staging, &[&agy_plugin_mark()]), format!("{pack}\n{fingerprint}\n"))?;
        Ok(())
    })?;
    Ok(true)
}

fn entries(directory: &str, wanted: fn(&fs::Metadata) -> bool) -> Vec<String> {
    let mut names = names_in(directory).unwrap_or_default();
    names.retain(|name| !name.starts_with('.') && fs::metadata(join(directory, &[name])).is_ok_and(|stat| wanted(&stat)));
    names.sort_by(|lhs, rhs| text::compare(lhs, rhs));
    names
}

fn folder_names(directory: &str) -> Vec<String> {
    entries(directory, fs::Metadata::is_dir)
}

fn file_names(directory: &str) -> Vec<String> {
    entries(directory, fs::Metadata::is_file)
}

pub fn write_agy_plugin_stub(target: &str, name: &str) -> Result<bool> {
    if read_mark(target).is_some_and(|mark| mark.source.is_empty() && mark.fingerprint == "stub") {
        return Ok(false);
    }
    swap_directory(target, |staging| {
        let manifest = json!({ "name": name, "description": "앱이 이 세션에 싣지 않는 팩의 자리입니다." });
        fs::write(join(staging, &["plugin.json"]), format!("{}\n", pretty(&manifest)))?;
        fs::write(join(staging, &[&agy_plugin_mark()]), "\nstub\n")?;
        Ok(())
    })?;
    Ok(true)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgyPluginSync {
    pub directory: String,
    pub packs: Vec<String>,
    pub shadow: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgyPluginSyncResult {
    pub written: Vec<String>,
    pub removed: Vec<String>,
    pub blocked: Vec<String>,
}

pub fn sync_agy_plugins(input: &AgyPluginSync) -> Result<AgyPluginSyncResult> {
    fs::create_dir_all(&input.directory)?;
    let mut result = AgyPluginSyncResult::default();
    let wanted: IndexMap<&str, &str> = input.packs.iter().map(|pack| (basename(pack), pack.as_str())).collect();
    let shadows: IndexSet<&str> = input.shadow.iter().map(String::as_str).filter(|name| !wanted.contains_key(name)).collect();
    for (&name, &pack) in &wanted {
        let target = join(&input.directory, &[name]);
        if agy_plugin_state(&target, None) == AgyPluginState::Foreign {
            result.blocked.push(name.to_owned());
        } else if write_agy_plugin(&target, pack)? {
            result.written.push(name.to_owned());
        }
    }
    for &name in &shadows {
        let target = join(&input.directory, &[name]);
        if agy_plugin_state(&target, None) == AgyPluginState::Foreign {
            result.blocked.push(name.to_owned());
        } else {
            write_agy_plugin_stub(&target, name)?;
        }
    }
    for entry in names_in(&input.directory)? {
        if wanted.contains_key(entry.as_str()) || shadows.contains(entry.as_str()) {
            continue;
        }
        let target = join(&input.directory, &[&entry]);
        if is_stale_staging(&target, &entry) {
            remove_all(&target)?;
        } else if agy_plugin_state(&target, None) == AgyPluginState::Ours {
            remove_all(&target)?;
            result.removed.push(entry);
        }
    }
    Ok(result)
}

pub fn agy_pack_bins(packs: &[String]) -> Vec<String> {
    packs.iter().map(|pack| join(pack, &["bin"])).filter(|path| Path::new(path).exists()).collect()
}
