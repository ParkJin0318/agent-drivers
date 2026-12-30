use std::fs;

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use agent_core::paths::join;

use crate::paths::remove_all;

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        out.push(if value > 0 { byte | 0x80 } else { byte });
        if value == 0 {
            return out;
        }
    }
}

pub fn num(field: u64, value: u64) -> Vec<u8> {
    [varint(field << 3), varint(value)].concat()
}

pub fn bytes(field: u64, value: impl AsRef<[u8]>) -> Vec<u8> {
    let body = value.as_ref();
    [&varint((field << 3) | 2), &varint(body.len() as u64), body].concat()
}

pub fn message(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeStep {
    pub r#type: i64,
    pub status: i64,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FakeCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

impl FakeCall {
    pub fn new(id: &str, name: &str, args: Value) -> Self {
        FakeCall { id: id.to_owned(), name: name.to_owned(), args }
    }
}

const DONE: i64 = 3;

fn metadata(call: Option<&FakeCall>) -> Vec<u8> {
    let call = call.map(|call| bytes(4, message(&[bytes(1, &call.id), bytes(2, &call.name), bytes(3, call.args.to_string())])));
    bytes(5, call.unwrap_or_default())
}

fn step(r#type: i64, status: i64, body: &[Vec<u8>]) -> FakeStep {
    FakeStep { r#type, status, payload: [num(1, r#type as u64), num(4, status as u64), message(body)].concat() }
}

pub fn user_input(text: &str) -> FakeStep {
    step(14, DONE, &[metadata(None), bytes(19, bytes(2, text))])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeUserItem {
    Text(String),
    File(String),
    Directory(String),
    Command(String),
    Embedded(String),
}

pub fn user_items(response: &str, items: &[FakeUserItem]) -> FakeStep {
    let encoded = items.iter().map(|item| {
        let mention = match item {
            FakeUserItem::Text(text) => return bytes(3, bytes(1, text)),
            FakeUserItem::File(file) => bytes(1, bytes(5, file)),
            FakeUserItem::Directory(directory) => bytes(2, bytes(5, directory)),
            FakeUserItem::Command(command) => bytes(27, bytes(1, message(&[bytes(1, command), bytes(2, "<PLAN>…</PLAN>")]))),
            FakeUserItem::Embedded(embedded) => bytes(11, bytes(1, embedded)),
        };
        bytes(3, bytes(2, mention))
    });
    let body: Vec<Vec<u8>> = std::iter::once(bytes(2, response)).chain(encoded).collect();
    step(14, DONE, &[metadata(None), bytes(19, message(&body))])
}

pub fn planner(thinking: Option<&str>, response: Option<&str>) -> FakeStep {
    let body: Vec<Vec<u8>> = [response.map(|text| bytes(1, text)), thinking.map(|text| bytes(3, text))].into_iter().flatten().collect();
    step(15, DONE, &[metadata(None), bytes(20, message(&body))])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakePayload {
    pub r#type: String,
    pub value: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeMedia {
    pub mime_type: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeToolStep {
    pub status: Option<i64>,
    pub result: Option<String>,
    pub error: Option<String>,
    pub payload: Option<FakePayload>,
    pub media: Option<Vec<FakeMedia>>,
}

pub fn tool_step(call: &FakeCall, options: FakeToolStep) -> FakeStep {
    let answered = options.result.is_some() || options.payload.is_some() || options.media.is_some();
    let mut parts: Vec<Vec<u8>> = options.result.iter().map(|result| bytes(1, result)).collect();
    for media in options.media.iter().flatten() {
        parts.push(bytes(4, message(&[bytes(1, &media.mime_type), bytes(2, &media.data)])));
    }
    if let Some(payload) = &options.payload {
        parts.push(bytes(6, message(&[bytes(1, format!("type.googleapis.com/{}", payload.r#type)), bytes(2, &payload.value)])));
    }
    let mut body = vec![metadata(Some(call))];
    if let Some(error) = &options.error {
        body.push(bytes(31, message(&[bytes(2, error), bytes(3, error)])));
    }
    body.push(bytes(140, if answered { bytes(2, message(&parts)) } else { Vec::new() }));
    step(132, options.status.unwrap_or(DONE), &body)
}

pub fn error_message(text: &str, shown: bool) -> FakeStep {
    let error = bytes(3, message(&[bytes(1, "Agent execution terminated due to error."), bytes(2, text), bytes(3, text)]));
    let shown = if shown { num(5, 1) } else { Vec::new() };
    step(17, DONE, &[metadata(None), bytes(24, message(&[error, shown]))])
}

pub fn checkpoint() -> FakeStep {
    step(23, DONE, &[metadata(None)])
}

pub fn file_edit(path: &str, lines: &[&str], created: bool) -> FakePayload {
    let typed: Vec<Vec<u8>> = lines
        .iter()
        .map(|line| {
            let kind = match line.as_bytes().first() {
                Some(b'+') => 1,
                Some(b'-') => 2,
                _ => 3,
            };
            bytes(3, message(&[bytes(1, &line[1..]), num(2, kind)]))
        })
        .collect();
    FakePayload {
        r#type: "exa.cortex.core.tools.FileEdit".to_owned(),
        value: message(&[num(1, if created { 1 } else { 3 }), bytes(2, path), bytes(3, bytes(3, message(&typed)))]),
    }
}

pub fn mcp_answer(server: &str, answer: &str) -> FakePayload {
    FakePayload { r#type: "exa.cortex.core.tools.McpTool".to_owned(), value: message(&[bytes(1, server), bytes(3, answer)]) }
}

pub fn ran_command(exit_code: u64) -> FakePayload {
    let code = if exit_code == 0 { Vec::new() } else { num(1, exit_code) };
    FakePayload { r#type: "exa.cortex.core.tools.RunCommand".to_owned(), value: message(&[code, bytes(5, "zsh")]) }
}

pub fn write_agy_conversation(root: &str, conversation_id: &str, steps: &[FakeStep]) -> String {
    let directory = join(root, &["conversations"]);
    fs::create_dir_all(&directory).unwrap();
    let path = join(&directory, &[&format!("{conversation_id}.db")]);
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL DEFAULT 0, status INTEGER NOT NULL DEFAULT 0, metadata BLOB, step_payload BLOB);",
    )
    .unwrap();
    for (index, entry) in steps.iter().enumerate() {
        db.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?, ?, ?, ?)",
            params![index as i64, entry.r#type, entry.status, entry.payload],
        )
        .unwrap();
    }
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
    db.close().unwrap();
    for suffix in ["-wal", "-shm"] {
        remove_all(&format!("{path}{suffix}")).unwrap();
    }
    path
}

pub fn write_agy_subagent(root: &str, parent_id: &str, child_id: &str, spawn_step_index: i64) {
    let directory = join(root, &["brain", parent_id, ".system_generated", "subagents"]);
    fs::create_dir_all(&directory).unwrap();
    let state = json!({ "conversationId": child_id, "state": "SUBAGENT_STATE_ALIVE", "spawnStepIndex": spawn_step_index });
    fs::write(join(&directory, &[&format!("{child_id}.json")]), state.to_string()).unwrap();
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeSummary {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub parent: Option<String>,
}

impl FakeSummary {
    pub fn new(id: &str, title: &str, cwd: &str) -> Self {
        FakeSummary { id: id.to_owned(), title: title.to_owned(), cwd: cwd.to_owned(), parent: None }
    }
}

pub fn write_agy_summaries(root: &str, conversations: &[FakeSummary]) {
    fs::create_dir_all(root).unwrap();
    let db = Connection::open(join(root, &["conversation_summaries.db"])).unwrap();
    db.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, preview TEXT, workspace_uris TEXT, last_modified_time TEXT, parent_conversation_id TEXT);",
    )
    .unwrap();
    for conversation in conversations {
        db.execute(
            "INSERT INTO conversation_summaries VALUES (?, ?, '', ?, '2026-11-25 07:59:57.294687+00:00', ?)",
            params![
                conversation.id,
                conversation.title,
                json!([format!("file://{}", conversation.cwd)]).to_string(),
                conversation.parent.as_deref().unwrap_or("")
            ],
        )
        .unwrap();
    }
    db.close().unwrap();
}
