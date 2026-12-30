use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use agent_core::paths::{join, modified_ms};
use agent_core::{ForkPoint, ListedSession};
use agent_protocol::{JsonObject, jarr, jget, jstr, jstring};
use indexmap::IndexMap;
use jskit::regex::RegexExt;
use jskit::{json, re, time};
use serde_json::{Value, json};

use crate::history::{project_directory_name, title_of_file};
use crate::human_turn::{block_type, is_claude_human_turn};

fn project_directory(home: &str, cwd: &str) -> PathBuf {
    let real = fs::canonicalize(cwd).map_or_else(|_| cwd.to_owned(), |real| real.to_string_lossy().into_owned());
    projects_root(home).join(project_directory_name(&real))
}

pub(crate) fn projects_root(home: &str) -> PathBuf {
    join(home, &[".claude", "projects"]).into()
}

pub(crate) fn projects_root_in(given: Option<&String>, home: &str) -> PathBuf {
    given.map_or_else(|| projects_root(home), |root| join(root, &[]).into())
}

pub fn claude_transcript_path(home: &str, cwd: &str, session_id: &str) -> Option<String> {
    if !re!(r"^[A-Za-z0-9-]+$").test(session_id) {
        return None;
    }
    let file = format!("{session_id}.jsonl");
    let direct = project_directory(home, cwd).join(&file);
    if direct.exists() {
        return Some(direct.to_string_lossy().into_owned());
    }
    fs::read_dir(projects_root(home))
        .ok()?
        .flatten()
        .map(|directory| directory.path().join(&file))
        .find(|candidate| candidate.exists())
        .map(|found| found.to_string_lossy().into_owned())
}

const CHAIN_TYPES: [&str; 5] = ["user", "assistant", "attachment", "system", "progress"];

#[derive(Default)]
struct ClaudeChain {
    entries: IndexMap<String, JsonObject>,
    chain: Vec<usize>,
}

impl ClaudeChain {
    fn take(self, order: Vec<usize>) -> Vec<JsonObject> {
        let mut entries: Vec<Option<JsonObject>> = self.entries.into_values().map(Some).collect();
        order.into_iter().filter_map(|index| entries[index].take()).collect()
    }
}

fn read_chain(path: &Path, up_to: Option<&str>, sidechain: bool) -> ClaudeChain {
    let Ok(bytes) = fs::read(path) else { return ClaudeChain::default() };
    let text = String::from_utf8_lossy(&bytes);
    let mut entries: IndexMap<String, JsonObject> = IndexMap::new();
    let mut leaf: Option<String> = None;
    for line in text.split('\n').filter(|line| line.contains("\"uuid\"")) {
        let Some(Value::Object(entry)) = json::parse(line) else { continue };
        let Some(uuid) = jstring(entry.get("uuid")) else { continue };
        if !jstr(entry.get("type")).is_some_and(|kind| CHAIN_TYPES.contains(&kind)) || (entry.get("isSidechain") == Some(&Value::Bool(true))) != sidechain {
            continue;
        }
        entries.insert(uuid.clone(), entry);
        leaf = Some(uuid);
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = up_to.filter(|id| entries.contains_key(*id)).map(str::to_owned).or(leaf);
    while let Some((index, _, entry)) = cursor.as_deref().and_then(|id| entries.get_full(id)) {
        if !seen.insert(index) {
            break;
        }
        chain.push(index);
        cursor = jstring(entry.get("parentUuid")).or_else(|| jstring(entry.get("logicalParentUuid")));
    }
    chain.reverse();
    ClaudeChain { entries, chain }
}

fn block_ids<'a>(entry: &'a JsonObject, kind: &str) -> Vec<&'a str> {
    if jstr(entry.get("type")) != Some(kind) {
        return Vec::new();
    }
    let (block, key) = if kind == "assistant" { ("tool_use", "id") } else { ("tool_result", "tool_use_id") };
    jarr(jget(entry.get("message"), &["content"]))
        .into_iter()
        .flatten()
        .filter(|each| block_type(each) == Some(block))
        .filter_map(|each| jstr(jget(each, &[key])))
        .collect()
}

fn assistant_message(entry: &JsonObject) -> Option<&str> {
    if jstr(entry.get("type")) == Some("assistant") { jstr(jget(entry.get("message"), &["id"])) } else { None }
}

fn recovered_order(ClaudeChain { entries, chain }: &ClaudeChain) -> Option<Vec<usize>> {
    let mut anchors: HashMap<&str, usize> = HashMap::new();
    let mut resolved: HashSet<&str> = HashSet::new();
    let on_chain: HashSet<usize> = chain.iter().copied().collect();
    for (at, index) in chain.iter().enumerate() {
        let entry = &entries[*index];
        if let Some(message) = assistant_message(entry) {
            anchors.insert(message, at);
        }
        resolved.extend(block_ids(entry, "user"));
    }
    if anchors.is_empty() || on_chain.len() == entries.len() {
        return None;
    }
    let mut call_message: HashMap<&str, &str> = HashMap::new();
    let mut recovered: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, entry) in entries.values().enumerate() {
        if let Some(message) = assistant_message(entry)
            && let Some(at) = anchors.get(message)
        {
            for id in block_ids(entry, "assistant") {
                call_message.insert(id, message);
            }
            if !on_chain.contains(&index) {
                recovered.entry(*at).or_default().push(index);
            }
            continue;
        }
        if on_chain.contains(&index) {
            continue;
        }
        let ids = block_ids(entry, "user");
        let Some(owner) = ids.iter().filter(|id| !resolved.contains(*id)).find_map(|id| call_message.get(id)) else { continue };
        recovered.entry(anchors[owner]).or_default().push(index);
        resolved.extend(ids);
    }
    if recovered.is_empty() {
        return None;
    }
    Some(chain.iter().enumerate().flat_map(|(at, index)| std::iter::once(*index).chain(recovered.remove(&at).unwrap_or_default())).collect())
}

fn recover_parallel_calls(found: ClaudeChain) -> Vec<JsonObject> {
    let order = recovered_order(&found).unwrap_or_else(|| found.chain.clone());
    found.take(order)
}

pub fn read_claude_transcript(path: &str, up_to: Option<&str>) -> Vec<JsonObject> {
    recover_parallel_calls(read_chain(Path::new(path), up_to, false))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeSubagentTranscript {
    pub tool_use_id: String,
    pub entries: Vec<JsonObject>,
}

pub fn read_claude_subagents(path: &str) -> Vec<ClaudeSubagentTranscript> {
    let directory = Path::new(path.strip_suffix(".jsonl").unwrap_or(path)).join("subagents");
    let Ok(listed) = fs::read_dir(&directory) else { return Vec::new() };
    let mut stems: Vec<String> =
        listed.flatten().filter_map(|entry| re!(r"^(agent-[A-Za-z0-9_-]+)\.meta\.json$").group(&entry.file_name().to_string_lossy(), 1)).collect();
    stems.sort_by_key(|stem| format!("{stem}.meta.json"));
    let mut subagents: Vec<(f64, ClaudeSubagentTranscript)> = stems
        .into_iter()
        .filter_map(|stem| {
            let meta = fs::read(directory.join(format!("{stem}.meta.json"))).ok()?;
            let tool_use_id = jstring(jget(&json::parse(&String::from_utf8_lossy(&meta))?, &["toolUseId"]))?;
            let file = directory.join(format!("{stem}.jsonl"));
            let mut entries = recover_parallel_calls(read_chain(&file, None, true));
            for entry in &mut entries {
                entry.insert("parent_tool_use_id".to_owned(), Value::String(tool_use_id.clone()));
            }
            if entries.is_empty() {
                return None;
            }
            Some((modified_ms(&fs::metadata(&file).ok()?), ClaudeSubagentTranscript { tool_use_id, entries }))
        })
        .collect();
    subagents.sort_by(|left, right| left.0.total_cmp(&right.0));
    subagents.into_iter().map(|(_, subagent)| subagent).collect()
}

pub fn read_claude_chain(path: &str, up_to: Option<&str>) -> Vec<JsonObject> {
    let found = read_chain(Path::new(path), up_to, false);
    let order = found.chain.clone();
    found.take(order)
}

pub fn queued_turn(entry: &JsonObject) -> Option<JsonObject> {
    let attachment = entry.get("attachment");
    if jstr(jget(attachment, &["type"])) != Some("queued_command") || jstr(jget(attachment, &["commandMode"])) != Some("prompt") {
        return None;
    }
    let content = jget(attachment, &["prompt"]).filter(|prompt| !prompt.is_null()).cloned().unwrap_or_else(|| json!([]));
    let mut turn = JsonObject::new();
    turn.insert("type".to_owned(), json!("user"));
    turn.insert("message".to_owned(), json!({ "role": "user", "content": content }));
    if let Some(id) = jstr(jget(attachment, &["source_uuid"])).or_else(|| jstr(entry.get("uuid"))) {
        turn.insert("uuid".to_owned(), json!(id));
    }
    if let Some(origin) = jget(attachment, &["origin"]) {
        turn.insert("origin".to_owned(), origin.clone());
    }
    Some(turn)
}

pub fn human_turn_id(entry: &JsonObject) -> Option<String> {
    match jstr(entry.get("type")) {
        Some("attachment") => queued_turn(entry).filter(is_claude_human_turn).and_then(|line| jstring(line.get("uuid"))),
        Some("user") if is_claude_human_turn(entry) => jstring(entry.get("uuid")),
        _ => None,
    }
}

pub fn claude_fork_target(chain: &[JsonObject], point: &ForkPoint) -> Option<String> {
    let mut humans = chain.iter().enumerate().filter_map(|(index, entry)| Some((index, human_turn_id(entry)?)));
    let at = match point {
        ForkPoint::Message(message) => {
            let entry = chain.iter().rev().find(|entry| assistant_message(entry) == Some(message))?;
            return jstring(entry.get("uuid"));
        }
        ForkPoint::Cursor(cursor) => humans.find(|(_, id)| id == cursor)?.0,
        ForkPoint::Turn(turn) => humans.nth(usize::try_from(*turn).ok()?)?.0,
    };
    let entry = chain[..at].iter().rev().find(|entry| jstr(entry.get("type")) == Some("assistant"))?;
    jstring(entry.get("uuid"))
}

pub fn claude_human_turn(chain: &[JsonObject], point: &ForkPoint) -> Option<String> {
    match point {
        ForkPoint::Message(_) => None,
        ForkPoint::Cursor(cursor) => Some(cursor.clone()),
        ForkPoint::Turn(turn) => chain.iter().filter_map(human_turn_id).nth(usize::try_from(*turn).ok()?),
    }
}

pub fn list_claude_sessions(home: &str, cwd: &str, limit: Option<usize>) -> Vec<ListedSession> {
    let directory = project_directory(home, cwd);
    let Ok(listed) = fs::read_dir(&directory) else { return Vec::new() };
    let mut files: Vec<(String, f64)> = listed
        .flatten()
        .filter_map(|entry| {
            let session_id = entry.file_name().to_string_lossy().strip_suffix(".jsonl")?.to_owned();
            Some((session_id, modified_ms(&fs::metadata(entry.path()).ok()?)))
        })
        .collect();
    files.sort_by(|left, right| right.1.total_cmp(&left.1));
    files.truncate(limit.unwrap_or(100));
    files
        .into_iter()
        .map(|(session_id, modified_at)| ListedSession {
            title: title_of_file(&directory.join(format!("{session_id}.jsonl"))),
            session_id,
            updated_at: Some(time::iso(modified_at as i64)),
            cwd: Some(cwd.to_owned()),
        })
        .collect()
}
