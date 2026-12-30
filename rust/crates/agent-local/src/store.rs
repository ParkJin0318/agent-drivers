use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_core::{ListedSession, PromptFile, SessionStore};
use agent_protocol::{CompactionStatus, SessionUpdate, ToolCallUpdate, ToolDiff, ToolKind, ToolLocation, ToolStatus, jget, jstr, parse_json};
use jskit::{Error, Result, bail, json, text, time};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json as value};

use crate::endpoint::{ChatContent, ChatContentPart, ChatMessage};
use crate::paths::failure_text;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTool {
    pub name: String,
    pub title: String,
    pub kind: ToolKind,
    pub failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolLocation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diffs: Option<Vec<ToolDiff>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StoredLine {
    Session {
        id: String,
        cwd: String,
        created_at: String,
    },
    Message {
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        message: ChatMessage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<PromptFile>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<StoredTool>,
    },
    Interrupted {
        at: String,
    },
    Compacted {
        at: String,
        id: String,
    },
    #[serde(untagged)]
    Unknown(Value),
}

const HEAD_BYTES: usize = 64 * 1024;
const TITLE_LENGTH: usize = 60;
const DIFF_LIMIT: usize = 200_000;
const LIST_LIMIT: usize = 50;

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn parse_lines(source: &str) -> Vec<StoredLine> {
    source
        .split('\n')
        .filter_map(parse_json)
        .filter(|line| jstr(jget(line, &["type"])).is_some())
        .map(|line| serde_json::from_value(line.clone()).unwrap_or(StoredLine::Unknown(line)))
        .collect()
}

fn read_head(path: &str) -> io::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?.take(HEAD_BYTES as u64).read_to_end(&mut bytes)?;
    if bytes.len() == HEAD_BYTES {
        bytes.truncate(bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn message_text(message: &ChatMessage) -> String {
    match message {
        ChatMessage::System { content } | ChatMessage::Tool { content, .. } | ChatMessage::User { content: ChatContent::Text(content) } => content.clone(),
        ChatMessage::Assistant { content, .. } => content.clone().unwrap_or_default(),
        ChatMessage::User { content: ChatContent::Parts(parts) } => {
            let texts = parts.iter().filter_map(|part| match part {
                ChatContentPart::Text { text } => Some(text.as_str()),
                ChatContentPart::ImageUrl { .. } => None,
            });
            texts.collect::<Vec<_>>().join("\n")
        }
    }
}

fn short_title(human: &str) -> Option<String> {
    let line = human.split('\n').map(text::trim).find(|line| !line.is_empty())?;
    Some(if text::len(line) > TITLE_LENGTH { format!("{}…", text::slice(line, 0, TITLE_LENGTH as i64 - 1)) } else { line.to_owned() })
}

fn first_human_text(lines: &[StoredLine]) -> Option<String> {
    lines.iter().find_map(|line| match line {
        StoredLine::Message { message: message @ ChatMessage::User { .. }, display, .. } => Some(display.clone().unwrap_or_else(|| message_text(message))),
        _ => None,
    })
}

pub fn stored_tool(tool: StoredTool) -> StoredTool {
    let size: usize = tool.diffs.iter().flatten().map(|diff| text::len(&diff.new_text) + diff.old_text.as_deref().map_or(0, text::len)).sum();
    if size <= DIFF_LIMIT { tool } else { StoredTool { diffs: None, ..tool } }
}

fn told<T>(outcome: io::Result<T>, action: &str, path: &str) -> Result<T> {
    outcome.map_err(|error| Error::msg(failure_text(&error, action, path)))
}

pub struct LocalSessionFiles {
    pub directory: String,
}

impl LocalSessionFiles {
    pub fn new(directory: impl Into<String>) -> Rc<Self> {
        Rc::new(LocalSessionFiles { directory: directory.into() })
    }

    fn session_file(&self, id: &str) -> String {
        format!("{}/{id}.jsonl", self.directory)
    }

    fn title_file(&self, id: &str) -> String {
        format!("{}/{id}.title", self.directory)
    }

    pub fn exists(&self, id: &str) -> bool {
        safe_id(id) && Path::new(&self.session_file(id)).exists()
    }

    pub fn create(&self, id: &str, cwd: &str) -> Result<()> {
        if !safe_id(id) {
            bail!("세션 id 가 올바르지 않습니다: {id}");
        }
        told(fs::create_dir_all(&self.directory), "mkdir", &self.directory)?;
        let path = self.session_file(id);
        if Path::new(&path).exists() {
            return Ok(());
        }
        let line = StoredLine::Session { id: id.to_owned(), cwd: cwd.to_owned(), created_at: time::now_iso() };
        told(fs::write(&path, format!("{}\n", json::stringify(&line))), "open", &path)
    }

    pub fn append(&self, id: &str, line: &StoredLine) -> Result<()> {
        let path = self.session_file(id);
        let opened = OpenOptions::new().append(true).create(true).open(&path);
        told(opened.and_then(|mut file| file.write_all(format!("{}\n", json::stringify(line)).as_bytes())), "open", &path)
    }

    pub fn read(&self, id: &str) -> Option<Vec<StoredLine>> {
        if !self.exists(id) {
            return None;
        }
        let bytes = fs::read(self.session_file(id)).ok()?;
        Some(parse_lines(&String::from_utf8_lossy(&bytes)))
    }

    pub fn title(&self, id: &str) -> Option<String> {
        let bytes = fs::read(self.title_file(id)).ok()?;
        let title = String::from_utf8_lossy(&bytes);
        Some(text::trim(&title).to_owned()).filter(|title| !title.is_empty())
    }

    pub fn rename(&self, id: &str, title: &str) -> Result<bool> {
        if !self.exists(id) {
            return Ok(false);
        }
        let target = self.title_file(id);
        let staging = format!("{target}.{}", std::process::id());
        told(fs::write(&staging, text::trim(title)), "open", &staging)?;
        told(fs::rename(&staging, &target), "rename", &staging)?;
        Ok(true)
    }

    pub fn copy(&self, from: &str, to: &str, keep: impl FnOnce(Vec<StoredLine>) -> Vec<StoredLine>) -> Result<bool> {
        let Some(lines) = self.read(from).filter(|_| safe_id(to)) else { return Ok(false) };
        let mut body = String::new();
        for line in keep(lines) {
            let line = match line {
                StoredLine::Session { cwd, .. } => StoredLine::Session { id: to.to_owned(), cwd, created_at: time::now_iso() },
                line => line,
            };
            body.push_str(&json::stringify(&line));
            body.push('\n');
        }
        let path = self.session_file(to);
        told(fs::write(&path, body), "open", &path)?;
        let title = self.title_file(from);
        if Path::new(&title).exists() {
            told(fs::copy(&title, self.title_file(to)), "copyfile", &title)?;
        }
        Ok(true)
    }

    pub fn info(&self, id: &str) -> Option<ListedSession> {
        if !self.exists(id) {
            return None;
        }
        let modified = fs::metadata(self.session_file(id)).and_then(|file| file.modified()).ok()?;
        self.entry(id, modified)
    }

    fn entry(&self, id: &str, modified: SystemTime) -> Option<ListedSession> {
        let lines = parse_lines(&read_head(&self.session_file(id)).ok()?);
        let Some(StoredLine::Session { cwd, .. }) = lines.first() else { return None };
        let human = first_human_text(&lines)?;
        Some(ListedSession {
            session_id: id.to_owned(),
            cwd: Some(cwd.clone()),
            updated_at: Some(time::iso(modified.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64))),
            title: self.title(id).or_else(|| short_title(&human)),
        })
    }

    pub fn list(&self, cwd: Option<&str>, limit: Option<usize>) -> Vec<ListedSession> {
        let entries = fs::read_dir(&self.directory).into_iter().flatten().flatten();
        let mut files: Vec<(String, SystemTime)> = entries
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                Some((name.strip_suffix(".jsonl")?.to_owned(), fs::metadata(entry.path()).ok()?.modified().ok()?))
            })
            .collect();
        files.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
        files
            .into_iter()
            .filter_map(|(id, modified)| self.entry(&id, modified))
            .filter(|entry| cwd.is_none() || entry.cwd.as_deref() == cwd)
            .take(limit.unwrap_or(LIST_LIMIT))
            .collect()
    }
}

struct StoredResult<'a> {
    text: &'a str,
    tool: Option<&'a StoredTool>,
}

fn replayed_call(id: &str, name: &str, arguments: &str, result: Option<&StoredResult<'_>>) -> SessionUpdate {
    let tool = result.and_then(|result| result.tool);
    let failed = result.is_none() || tool.is_some_and(|tool| tool.failed);
    let update = ToolCallUpdate {
        tool_call_id: id.to_owned(),
        name: Some(name.to_owned()),
        title: Some(tool.map_or(name, |tool| &tool.title).to_owned()),
        kind: Some(tool.map_or(ToolKind::Other, |tool| tool.kind)),
        status: Some(if failed { ToolStatus::Failed } else { ToolStatus::Completed }),
        raw_input: Some(parse_json(arguments).unwrap_or_else(|| value!({ "arguments": arguments }))),
        text: result.map(|result| result.text.to_owned()),
        locations: tool.and_then(|tool| tool.locations.clone()),
        diffs: tool.and_then(|tool| tool.diffs.clone()),
        ..Default::default()
    };
    SessionUpdate::ToolCall { update: Box::new(update), created: true }
}

pub fn replay_updates(lines: &[StoredLine]) -> Vec<SessionUpdate> {
    let mut results: HashMap<&str, StoredResult<'_>> = HashMap::new();
    for line in lines {
        if let StoredLine::Message { message: ChatMessage::Tool { tool_call_id, content }, tool, .. } = line {
            results.insert(tool_call_id, StoredResult { text: content, tool: tool.as_ref() });
        }
    }
    let mut updates = Vec::new();
    for line in lines {
        match line {
            StoredLine::Interrupted { .. } => updates.push(SessionUpdate::Interrupted),
            StoredLine::Compacted { id, .. } => {
                updates.push(SessionUpdate::Compaction { id: id.clone(), status: CompactionStatus::Completed, summary: None, error: None });
            }
            StoredLine::Message { id, message: message @ ChatMessage::User { .. }, display, files, .. } => {
                let text = display.clone().unwrap_or_else(|| message_text(message));
                if !text.is_empty() {
                    updates.push(SessionUpdate::UserText { text, message_id: id.clone() });
                }
                updates.extend(files.iter().flatten().map(|file| SessionUpdate::UserFile { path: file.path.clone(), directory: file.directory }));
            }
            StoredLine::Message { id, message: ChatMessage::Assistant { content, reasoning_content, tool_calls }, .. } => {
                if let Some(text) = reasoning_content.clone().filter(|text| !text.is_empty()) {
                    updates.push(SessionUpdate::Thought { text, parent_tool_use_id: None });
                }
                if let Some(text) = content.clone().filter(|text| !text.is_empty()) {
                    updates.push(SessionUpdate::AgentText { text, message_id: id.clone(), parent_tool_use_id: None });
                }
                let calls = tool_calls.iter().flatten();
                updates.extend(calls.map(|call| replayed_call(&call.id, &call.function.name, &call.function.arguments, results.get(call.id.as_str()))));
            }
            _ => {}
        }
    }
    updates
}

struct LocalSessionStore(Rc<LocalSessionFiles>);

impl SessionStore for LocalSessionStore {
    fn list(&self, cwd: &str, limit: Option<usize>) -> Result<Vec<ListedSession>> {
        Ok(self.0.list(Some(cwd), limit))
    }

    fn info(&self, session_id: &str, _cwd: &str) -> Result<Option<ListedSession>> {
        Ok(self.0.info(session_id))
    }

    fn read(&self, session_id: &str, _cwd: &str) -> Result<Option<Vec<SessionUpdate>>> {
        let Some(lines) = self.0.read(session_id) else { return Ok(None) };
        let mut updates = replay_updates(&lines);
        if let Some(title) = self.0.title(session_id) {
            updates.push(SessionUpdate::SessionInfo { title: Some(title) });
        }
        Ok(Some(updates))
    }

    fn rename(&self, session_id: &str, _cwd: &str, title: &str) -> Result<bool> {
        self.0.rename(session_id, title)
    }
}

pub fn local_session_store(files: Rc<LocalSessionFiles>) -> Rc<dyn SessionStore> {
    Rc::new(LocalSessionStore(files))
}
