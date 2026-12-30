use std::collections::HashSet;
use std::fs;
use std::path::Path;

use agent_protocol::JsonObject;
use jskit::regex::RegexExt;
use jskit::rt::LocalFuture;
use jskit::{Result, json, re, string_enum, text};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AgentCliContext, AgentRoots, QuickOutput, run_quick};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPluginItem {
    pub name: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

string_enum! {
    pub enum AgentPluginAction { Enable = "enable", Disable = "disable", Uninstall = "uninstall", Install = "install" }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSkillItem {
    pub name: String,
    pub source: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookItem {
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
    pub source: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSubagentItem {
    pub name: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxChoice {
    pub value: String,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSandboxState {
    pub mode: String,
    pub path: String,
    pub choices: Vec<SandboxChoice>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseNoteLine {
    pub version: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReleaseNotes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub lines: Vec<ReleaseNoteLine>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCommand {
    pub executable: String,
    pub args: Vec<String>,
    pub label: String,
}

pub trait AgentExtras {
    fn list_plugins(&self, context: &AgentCliContext) -> LocalFuture<Result<Vec<AgentPluginItem>>>;
    fn plugin_action(&self, action: AgentPluginAction, target: &str) -> Vec<String>;
    fn list_skills(&self, roots: &AgentRoots) -> Vec<AgentSkillItem>;
    fn list_hooks(&self, roots: &AgentRoots) -> Vec<AgentHookItem>;
    fn list_agents(&self, context: &AgentCliContext, roots: &AgentRoots) -> LocalFuture<Result<Vec<AgentSubagentItem>>>;
    fn sandbox_state(&self, roots: &AgentRoots) -> AgentSandboxState;
    fn set_sandbox_mode(&self, roots: &AgentRoots, mode: &str) -> Result<()>;
    fn release_notes(&self, context: &AgentCliContext, roots: &AgentRoots) -> LocalFuture<Result<AgentReleaseNotes>>;
    fn doctor_command(&self, executable: &str) -> DoctorCommand;
}

pub const QUICK_TIMEOUT_MS: u64 = 15_000;

pub async fn run_cli(context: &AgentCliContext, args: &[&str], timeout_ms: u64) -> Result<QuickOutput> {
    run_quick(&context.executable, args, &context.cwd, &context.env, timeout_ms).await
}

pub fn read_json_object(path: &Path) -> JsonObject {
    match fs::read(path).ok().and_then(|bytes| json::parse(&String::from_utf8_lossy(&bytes))) {
        Some(Value::Object(object)) => object,
        _ => JsonObject::new(),
    }
}

pub fn write_json_object(path: &Path, data: &JsonObject) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.tmp", std::process::id()));
    fs::write(&temp, format!("{}\n", json::pretty(data)))?;
    fs::rename(&temp, path)?;
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
}

pub fn read_skill_frontmatter(file: &Path) -> SkillFrontmatter {
    let Ok(bytes) = fs::read(file) else { return SkillFrontmatter::default() };
    let source = String::from_utf8_lossy(&bytes);
    let head = text::slice(&source, 0, 2048);
    let Some(body) = re!(r"^---\r?\n([\s\S]*?)\r?\n---").group(head, 1) else { return SkillFrontmatter::default() };
    let unquote = |value: &str| re!(r#"^["']|["']$"#).replace_with(text::trim(value), |_| String::new());
    let name = re!(r"(?m)^name:\s*(.+)$").group(&body, 1).map(|name| unquote(&name));
    let found = re!(r"(?m)^description:\s*(.*)$").captures(&body).ok().flatten();
    let mut description = found.as_ref().and_then(|found| found.get(1)).map(|value| unquote(value.as_str()));
    if matches!(description.as_deref(), Some(">-" | ">" | "|" | "")) {
        let end = found.as_ref().and_then(|found| found.get(0)).map_or(0, |whole| whole.end());
        description = body[end..].split('\n').find(|line| re!(r"^\s+\S").test(line)).map(|line| text::trim(line).to_owned());
    }
    SkillFrontmatter { name: name.filter(|name| !name.is_empty()), description: description.filter(|text| !text.is_empty()) }
}

pub fn sorted_entries(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
    names.sort_by(|left, right| text::compare(left, right));
    names
}

pub fn scan_skills_dir(dir: &Path, source: &str, out: &mut Vec<AgentSkillItem>, seen: &mut HashSet<String>) {
    for entry in sorted_entries(dir) {
        let file = dir.join(&entry).join("SKILL.md");
        if !file.exists() {
            continue;
        }
        let meta = read_skill_frontmatter(&file);
        let name = meta.name.unwrap_or(entry);
        if !seen.insert(format!("{source}:{name}")) {
            continue;
        }
        out.push(AgentSkillItem { name, source: source.to_owned(), path: file.to_string_lossy().into_owned(), description: meta.description });
    }
}

pub fn scan_agents_dir(dir: &Path, source: &str, out: &mut Vec<AgentSubagentItem>, seen: &mut HashSet<String>) {
    for entry in sorted_entries(dir) {
        let Some(stem) = entry.strip_suffix(".md") else { continue };
        let path = dir.join(&entry);
        let meta = read_skill_frontmatter(&path);
        let name = meta.name.unwrap_or_else(|| stem.to_owned());
        if !seen.insert(name.clone()) {
            continue;
        }
        out.push(AgentSubagentItem { name, source: source.to_owned(), path: Some(path.to_string_lossy().into_owned()), description: meta.description });
    }
}

pub fn extract_hook_groups(raw: Option<&Value>, source: &str, path: &str, out: &mut Vec<AgentHookItem>) {
    let Some(Value::Object(events)) = raw else { return };
    for (event, groups) in events {
        let Value::Array(groups) = groups else { continue };
        for group in groups {
            if !group.is_object() {
                continue;
            }
            let mut push = |command: &str, matcher: Option<String>| {
                out.push(AgentHookItem { event: event.clone(), matcher, command: command.to_owned(), source: source.to_owned(), path: path.to_owned() });
            };
            if let Some(command) = group.get("command").and_then(Value::as_str) {
                push(command, None);
                continue;
            }
            let matcher = group.get("matcher").and_then(Value::as_str).filter(|matcher| !matcher.is_empty());
            for handler in group.get("hooks").and_then(Value::as_array).into_iter().flatten() {
                if let Some(command) = handler.get("command").and_then(Value::as_str) {
                    push(command, matcher.map(str::to_owned));
                }
            }
        }
    }
}

pub fn parse_changelog(source: &str) -> AgentReleaseNotes {
    let mut notes = AgentReleaseNotes::default();
    let mut version = String::new();
    for raw in source.split('\n') {
        let trimmed = text::trim(raw);
        if trimmed.is_empty() {
            continue;
        }
        if let Some(groups) = re!(r"^(?:##\s+v?([0-9]+\.[0-9]+\.[0-9]+[^\s]*)|([0-9]+\.[0-9]+\.[0-9]+):)$").groups(trimmed) {
            version = groups[1].clone().or_else(|| groups[2].clone()).unwrap_or_default();
            notes.version.get_or_insert_with(|| version.clone());
            continue;
        }
        if let Some(bullet) = re!(r"^[·•*-]\s+(.+)$").group(trimmed, 1).filter(|_| !version.is_empty()) {
            notes.lines.push(ReleaseNoteLine { version: version.clone(), text: text::trim(&bullet).to_owned() });
            if notes.lines.len() >= 60 {
                break;
            }
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 스킬_머리말에서_이름과_설명을_읽는다() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, body: &str| {
            fs::create_dir_all(dir.path().join(name)).unwrap();
            fs::write(dir.path().join(name).join("SKILL.md"), body).unwrap();
        };
        write("b", "---\nname: \"둘째\"\ndescription: >-\n  접힌 설명\n---\n본문");
        write("a", "본문만 있다");
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        scan_skills_dir(dir.path(), "User", &mut out, &mut seen);
        assert_eq!(out.iter().map(|item| (item.name.as_str(), item.description.as_deref())).collect::<Vec<_>>(), [("a", None), ("둘째", Some("접힌 설명"))]);
    }

    #[test]
    fn 깨진_바이트는_대신_글자로_읽고_앞에_붙은_표식은_떼지_않는다() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, b"{\"a\":\"x\xffy\"}").unwrap();
        assert_eq!(Value::Object(read_json_object(&file)), json!({ "a": "x\u{fffd}y" }));
        fs::write(&file, "\u{feff}{\"a\":1}").unwrap();
        assert!(read_json_object(&file).is_empty());
        fs::write(&file, "\u{feff}---\nname: x\n---\n").unwrap();
        assert_eq!(read_skill_frontmatter(&file), SkillFrontmatter::default());
    }

    #[test]
    fn 훅은_두_꼴을_모두_읽는다() {
        let mut out = Vec::new();
        let raw = json!({ "Stop": [{ "command": "a" }, { "matcher": "Bash", "hooks": [{ "command": "b" }, { "type": "x" }] }], "Bad": 1 });
        extract_hook_groups(Some(&raw), "User", "/p", &mut out);
        assert_eq!(out.iter().map(|item| (item.command.as_str(), item.matcher.as_deref())).collect::<Vec<_>>(), [("a", None), ("b", Some("Bash"))]);
    }

    #[test]
    fn 변경_기록은_판마다_줄을_모은다() {
        let notes = parse_changelog("## v1.2.3\n- 하나\n1.2.2:\n• 둘\n말");
        assert_eq!(notes.version.as_deref(), Some("1.2.3"));
        assert_eq!(notes.lines.iter().map(|line| (line.version.as_str(), line.text.as_str())).collect::<Vec<_>>(), [("1.2.3", "하나"), ("1.2.2", "둘")]);
    }
}
