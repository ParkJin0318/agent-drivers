use std::fs;
use std::path::Path;
use std::rc::Rc;

use agent_protocol::{ToolKind, jget, jstr, jstring, parse_json};
use indexmap::IndexMap;
use jskit::regex::RegexExt;
use jskit::{Error, re, rt, text};
use serde_json::json;

use crate::paths::{basename, failure_text, join};
use crate::tools::{BuiltinTool, ToolShape, clip, done, fail, object};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSkill {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub file: String,
}

const SUMMARY_LENGTH: usize = 100;
const SKILL_LIMIT: usize = 12_000;

fn read_lossy(path: &str) -> std::io::Result<String> {
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn plugin_name(pack: &str) -> String {
    read_lossy(&join(pack, ".claude-plugin/plugin.json"))
        .ok()
        .and_then(|manifest| jstring(jget(&parse_json(&manifest), &["name"])))
        .unwrap_or_else(|| basename(pack).to_owned())
}

pub fn frontmatter(source: &str) -> (IndexMap<String, String>, &str) {
    let mut fields = IndexMap::new();
    let Some(head) = re!(r"^---\n([\s\S]*?)\n---\n?").captures(source).ok().flatten() else { return (fields, source) };
    let mut lines = head[1].split('\n').peekable();
    while let Some(line) = lines.next() {
        let Some(pair) = re!(r"^([A-Za-z][A-Za-z0-9_-]*):\s*([^\r\x{2028}\x{2029}]*)$").groups(line) else { continue };
        let [_, Some(key), Some(value)] = &pair[..] else { continue };
        let mut value = text::trim(value).to_owned();
        if matches!(value.as_str(), ">" | ">-" | "|" | "|-") {
            let mut folded = Vec::new();
            while let Some(line) = lines.next_if(|line| line.starts_with(text::is_space) && !text::trim(line).is_empty()) {
                folded.push(text::trim(line));
            }
            value = folded.join(if value.starts_with('|') { "\n" } else { " " });
        }
        let bare = value.strip_prefix(['"', '\'']).unwrap_or(&value);
        fields.insert(key.clone(), bare.strip_suffix(['"', '\'']).unwrap_or(bare).to_owned());
    }
    (fields, &source[head[0].len()..])
}

fn summary_of(description: &str) -> String {
    let end = [" — ", ". ", "。"].iter().filter_map(|mark| description.find(mark)).min().unwrap_or(description.len());
    let first = text::trim(&description[..end]);
    if text::len(first) > SUMMARY_LENGTH { format!("{}…", text::slice(first, 0, SUMMARY_LENGTH as i64 - 1)) } else { first.to_owned() }
}

pub fn pack_skills(packs: &[String]) -> Vec<LocalSkill> {
    let mut skills = Vec::new();
    for pack in packs {
        let directory = join(pack, "skills");
        let Ok(entries) = fs::read_dir(&directory) else { continue };
        let mut names: Vec<String> = entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        names.sort_by(|left, right| text::compare(left, right));
        let plugin = plugin_name(pack);
        for entry in names {
            let file = format!("{directory}/{entry}/SKILL.md");
            let Ok(source) = read_lossy(&file) else { continue };
            let (fields, _) = frontmatter(&source);
            let name = fields.get("name").filter(|name| !name.is_empty()).cloned().unwrap_or(entry);
            let summary = summary_of(fields.get("description").map_or("", String::as_str));
            skills.push(LocalSkill { id: format!("{plugin}:{name}"), name, summary, file });
        }
    }
    skills
}

pub fn skill_tool(skills: &[LocalSkill]) -> Option<BuiltinTool> {
    if skills.is_empty() {
        return None;
    }
    let listing: Vec<String> =
        skills.iter().map(|skill| if skill.summary.is_empty() { format!("- {}", skill.id) } else { format!("- {}: {}", skill.id, skill.summary) }).collect();
    let skills = skills.to_vec();
    Some(BuiltinTool {
        name: "Skill".to_owned(),
        description: format!(
            "스킬(작업 절차서)을 이름으로 불러 그 본문을 읽습니다. 요청이 스킬의 영역이면 일을 시작하기 전에 먼저 부릅니다. 쓸 수 있는 스킬:\n{}",
            listing.join("\n")
        ),
        parameters: object(json!({
            "type": "object",
            "properties": { "skill": { "type": "string", "description": "목록에 있는 스킬 이름 그대로" } },
            "required": ["skill"],
        })),
        kind: ToolKind::Read,
        edits: false,
        shape: Rc::new(|input, _| {
            let title = format!("Skill {}", jstr(jget(input, &["skill"])).unwrap_or_default());
            ToolShape::titled(ToolKind::Read, text::trim(&title))
        }),
        run: Rc::new(move |input, _| {
            let wanted = text::trim(jstr(jget(&input, &["skill"])).unwrap_or_default());
            let known = skills.iter().find(|skill| skill.id == wanted).or_else(|| skills.iter().find(|skill| skill.name == wanted));
            let Some(skill) = known else {
                let ids: Vec<&str> = skills.iter().map(|skill| skill.id.as_str()).collect();
                return rt::ready(Ok(fail(format!("없는 스킬입니다: {wanted}. 쓸 수 있는 스킬: {}", ids.join(", ")))));
            };
            rt::ready(read_lossy(&skill.file).map_err(|error| Error::msg(failure_text(&error, "open", &skill.file))).map(|source| {
                let folder = Path::new(&skill.file).parent().unwrap_or(Path::new("/")).display();
                let body = text::trim(frontmatter(&source).1);
                done(clip(&format!("# {}\n(스킬 폴더: {folder} — 본문이 가리키는 파일은 이 폴더 기준입니다)\n\n{body}", skill.id), SKILL_LIMIT))
            }))
        }),
    })
}
