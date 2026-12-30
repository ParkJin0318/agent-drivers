use std::fs;

use agent_core::paths::{join, relative};
use agent_core::uri::decode_uri_component;
use agent_protocol::{JsonObject, ToolImage, jget, jnum, jobj, jstr, jstring, parse_json};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use indexmap::IndexMap;
use jskit::json::stringify;
use jskit::{Num, text};
use rusqlite::types::ValueRef;
use serde_json::{Value, json};

use crate::proto_wire::{ProtoField, proto_fields, proto_message, proto_messages, proto_number, proto_text};
use crate::summaries_db::open_agy_database;
use crate::tool_result::{AgyToolResult, agy_result_text, is_session_mcp_tool};

const STEP_USER_INPUT: i64 = 14;
const STEP_PLANNER_RESPONSE: i64 = 15;
const STEP_ERROR_MESSAGE: i64 = 17;
const STEP_CHECKPOINT: i64 = 23;
const STEP_GENERIC: i64 = 132;
const STATUS_DONE: i64 = 3;

const STEP_METADATA: u64 = 5;
const STEP_ERROR: u64 = 31;
const STEP_BODY_USER_INPUT: u64 = 19;
const STEP_BODY_PLANNER_RESPONSE: u64 = 20;
const STEP_BODY_ERROR_MESSAGE: u64 = 24;
const STEP_BODY_GENERIC: u64 = 140;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRow {
    pub idx: i64,
    pub step_type: i64,
    pub status: i64,
    pub step_payload: Option<Vec<u8>>,
}

impl StepRow {
    fn fields(&self) -> Vec<ProtoField<'_>> {
        proto_fields(self.step_payload.as_deref().unwrap_or_default())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AgyReplayEntry {
    Update { index: i64, update: Value },
    Checkpoint { index: i64 },
}

fn is_conversation_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub fn agy_conversation_path(root: &str, conversation_id: &str) -> Option<String> {
    is_conversation_id(conversation_id).then(|| join(root, &["conversations", &format!("{conversation_id}.db")]))
}

fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn content_of(text: &str) -> Value {
    json!({ "type": "content", "content": text_block(text) })
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "run_command" | "call_mcp_tool" => "execute",
        "read_file" | "view_file" | "list_dir" => "read",
        "write_file" | "edit_file" | "write_to_file" => "edit",
        "search_web" | "grep_search" | "find_by_name" => "search",
        _ => "other",
    }
}

fn is_file_tool(name: &str) -> bool {
    matches!(name, "read_file" | "view_file" | "write_file" | "edit_file" | "write_to_file")
}

fn rooted(path: &str) -> String {
    if path.starts_with('/') { path.to_owned() } else { format!("/{path}") }
}

fn shown_path(cwd: &str, path: &str, directory: bool) -> String {
    let shown = relative(cwd, &rooted(path));
    format!("{}{}", if shown.is_empty() { "." } else { &shown }, if directory { "/" } else { "" })
}

fn file_argument<'a>(name: &str, args: &'a JsonObject) -> Option<&'a str> {
    let given = |key: &str| jstr(args.get(key));
    is_file_tool(name).then(|| given("Path").or_else(|| given("AbsolutePath")).or_else(|| given("TargetFile")))?
}

fn title_and_locations(name: &str, args: &JsonObject, cwd: &str) -> (String, Option<Value>) {
    let given = |key: &str| jstr(args.get(key));
    let quoted = |text: Option<&str>| stringify(text.unwrap_or(""));
    let located = |path: &str| Some(json!([{ "path": rooted(path) }]));
    if let Some(path) = file_argument(name, args) {
        return (format!("File {}", shown_path(cwd, path, false)), located(path));
    }
    let title = match name {
        "run_command" => given("CommandLine").map(str::to_owned),
        "list_dir" => match given("DirectoryPath") {
            Some(path) => return (format!("Directory {}", shown_path(cwd, path, true)), located(path)),
            None => None,
        },
        "find_by_name" => given("SearchDirectory").map(|directory| format!("Files named {} in {}", quoted(given("Pattern")), shown_path(cwd, directory, true))),
        "grep_search" => given("SearchPath").map(|path| format!("Grep {} in {}", quoted(given("Query")), shown_path(cwd, path, false))),
        "search_web" => Some(format!("{} on Web", quoted(given("query").or_else(|| given("Query"))))),
        "call_mcp_tool" => Some(format!("MCP Tool {}", given("ToolName").or_else(|| given("toolName")).unwrap_or(""))),
        _ => None,
    };
    (title.unwrap_or_else(|| format!("Run {name}")), None)
}

fn edit_diff(edit: &[ProtoField<'_>], path: &str) -> Option<Value> {
    let inner = proto_message(edit, 3);
    let lines = proto_messages(&proto_message(&inner, 3), 3);
    if lines.is_empty() {
        return None;
    }
    let (mut before, mut after) = (Vec::new(), Vec::new());
    for line in &lines {
        let text = proto_text(line, 1).unwrap_or_default();
        let kind = proto_number(line, 2).unwrap_or(0.0);
        if kind != 1.0 {
            before.push(text.clone());
        }
        if kind != 2.0 {
            after.push(text);
        }
    }
    let mut diff = json!({ "type": "diff", "path": path, "newText": after.join("\n") });
    if proto_number(edit, 1) != Some(1.0) {
        diff["oldText"] = before.join("\n").into();
    }
    Some(diff)
}

fn uri_name(uri: &str) -> String {
    let tail = uri.trim_end_matches('/').rsplit('/').next().unwrap_or(uri);
    decode_uri_component(tail).unwrap_or_else(|_| tail.to_owned())
}

fn user_blocks(input: &[ProtoField<'_>]) -> Vec<Value> {
    let items = proto_messages(input, 3);
    if items.is_empty() {
        return proto_text(input, 2).filter(|text| !text.is_empty()).map(|text| text_block(&text)).into_iter().collect();
    }
    items
        .iter()
        .filter_map(|item| {
            if let Some(text) = proto_text(item, 1) {
                return (!text.is_empty()).then(|| text_block(&text));
            }
            let scope = proto_message(item, 2);
            if let Some(file) = proto_text(&proto_message(&scope, 1), 5) {
                return Some(json!({ "type": "resource_link", "uri": file, "name": uri_name(&file) }));
            }
            if let Some(directory) = proto_text(&proto_message(&scope, 2), 5) {
                return Some(json!({ "type": "resource_link", "uri": directory, "name": format!("{}/", uri_name(&directory)) }));
            }
            let command = proto_text(&proto_message(&proto_message(&scope, 27), 1), 1).filter(|command| !command.is_empty())?;
            Some(text_block(&format!("/{command}")))
        })
        .collect()
}

fn error_of(error: &[ProtoField<'_>]) -> Option<String> {
    let text = proto_text(error, 2).or_else(|| proto_text(error, 3)).or_else(|| proto_text(error, 1))?;
    let text = text::trim(&text);
    (!text.is_empty()).then(|| text.to_owned())
}

fn command_result(result_text: Option<String>, payload_type: &str, payload: &[ProtoField<'_>]) -> (String, Option<f64>) {
    if payload_type.ends_with("/gemini_coder.Step") {
        let body = proto_message(payload, 28);
        return (proto_text(&proto_message(&body, 21), 1).unwrap_or_default(), proto_number(&body, 6));
    }
    let output = result_text.unwrap_or_default();
    let known = payload_type.ends_with(".RunCommand") && proto_number(payload, 8) != Some(1.0);
    (output, known.then(|| proto_number(payload, 1).unwrap_or(0.0)))
}

fn session_tool_result(result: &[ProtoField<'_>]) -> Option<AgyToolResult> {
    let text = agy_result_text(proto_text(result, 1).as_deref());
    let images: Vec<ToolImage> = proto_messages(result, 4)
        .iter()
        .filter_map(|media| {
            let media_type = proto_text(media, 1).filter(|kind| kind.starts_with("image/"))?;
            let data = media.iter().filter(|field| field.number == 2).find_map(|field| field.bytes).filter(|data| !data.is_empty())?;
            Some(ToolImage { media_type, data: STANDARD.encode(data) })
        })
        .collect();
    if text.is_none() && images.is_empty() {
        return None;
    }
    Some(AgyToolResult { text, images: (!images.is_empty()).then_some(images) })
}

fn tool_call(step: &[ProtoField<'_>], status: i64, cwd: &str) -> Option<Value> {
    let metadata = proto_message(step, STEP_METADATA);
    let call = proto_message(&metadata, 4);
    let id = proto_text(&call, 1)?;
    let name = proto_text(&call, 2)?;
    let args = jobj(parse_json(&proto_text(&call, 3).unwrap_or_default()).as_ref()).cloned().unwrap_or_default();
    let result = proto_message(&proto_message(step, STEP_BODY_GENERIC), 2);
    let result_text = proto_text(&result, 1);
    let payload = proto_message(&result, 6);
    let payload_type = proto_text(&payload, 1).unwrap_or_default();
    let payload_value = proto_message(&payload, 2);
    let failed = status != STATUS_DONE;
    let (title, locations) = title_and_locations(&name, &args, cwd);
    let path = file_argument(&name, &args);
    let mut update = json!({
        "sessionUpdate": "tool_call", "toolCallId": id, "name": name, "args": args,
        "status": if failed { "failed" } else { "completed" },
        "kind": tool_kind(&name), "title": title, "rawInput": args,
    });
    if let Some(locations) = locations {
        update["locations"] = locations;
    }
    if failed && let Some(error_text) = error_of(&proto_message(step, STEP_ERROR)) {
        update["rawOutput"] = error_text.as_str().into();
        update["content"] = json!([content_of(&error_text)]);
        return Some(update);
    }
    if name == "run_command" {
        let (output, exit_code) = command_result(result_text, &payload_type, &payload_value);
        update["rawOutput"] = json!({ "output": output });
        if let Some(exit_code) = exit_code {
            update["rawOutput"]["exit_code"] = json!(Num(exit_code));
        }
        update["content"] = json!([content_of(&output)]);
    } else if failed {
        return Some(update);
    } else if name == "call_mcp_tool" {
        let answer = if payload_type.ends_with(".McpTool") {
            proto_text(&payload_value, 3)
        } else if payload_type.ends_with("/gemini_coder.Step") {
            proto_text(&proto_message(&payload_value, 47), 3)
        } else {
            None
        };
        if let Some(text) = answer.or(result_text) {
            update["rawOutput"] = text.as_str().into();
            update["content"] = json!([content_of(&text)]);
        }
    } else if let Some(path) = path.filter(|_| payload_type.ends_with(".FileEdit")) {
        update["rawOutput"] = json!({});
        if let Some(diff) = edit_diff(&payload_value, jstr(args.get("Path")).unwrap_or(path)) {
            update["content"] = json!([diff]);
        }
    } else if is_session_mcp_tool(&name)
        && let Some(answer) = session_tool_result(&result)
    {
        let mut content: Vec<Value> = answer.text.as_deref().map(content_of).into_iter().collect();
        if let Some(text) = answer.text {
            update["rawOutput"] = text.into();
        }
        for image in answer.images.into_iter().flatten() {
            content.push(json!({ "type": "content", "content": { "type": "image", "mimeType": image.media_type, "data": image.data } }));
        }
        update["content"] = content.into();
    }
    Some(update)
}

pub fn agy_tool_results(root: &str, conversation_id: &str) -> IndexMap<String, AgyToolResult> {
    let rows = agy_conversation_path(root, conversation_id).and_then(|path| read_agy_steps(&path)).unwrap_or_default();
    rows.iter()
        .filter(|row| row.step_type == STEP_GENERIC && row.status == STATUS_DONE)
        .filter_map(|row| {
            let step = row.fields();
            let metadata = proto_message(&step, STEP_METADATA);
            let call = proto_message(&metadata, 4);
            let id = proto_text(&call, 1)?;
            proto_text(&call, 2).filter(|name| is_session_mcp_tool(name))?;
            Some((id, session_tool_result(&proto_message(&proto_message(&step, STEP_BODY_GENERIC), 2))?))
        })
        .collect()
}

pub fn agy_replay_entries(rows: &[StepRow], cwd: &str) -> Vec<AgyReplayEntry> {
    let base = fs::canonicalize(cwd).map_or_else(|_| cwd.to_owned(), |path| path.to_string_lossy().into_owned());
    let mut entries = Vec::new();
    let mut answered = false;
    for row in rows {
        let step = row.fields();
        let index = row.idx;
        let mut push = |update: Value| entries.push(AgyReplayEntry::Update { index, update });
        match row.step_type {
            STEP_USER_INPUT => {
                for content in user_blocks(&proto_message(&step, STEP_BODY_USER_INPUT)) {
                    push(json!({ "sessionUpdate": "user_message_chunk", "content": content }));
                }
                answered = false;
            }
            STEP_PLANNER_RESPONSE => {
                let response = proto_message(&step, STEP_BODY_PLANNER_RESPONSE);
                if let Some(thinking) = proto_text(&response, 3).filter(|thinking| !thinking.is_empty()) {
                    push(json!({ "sessionUpdate": "agent_thought_chunk", "content": text_block(&thinking) }));
                }
                if let Some(text) = proto_text(&response, 8).or_else(|| proto_text(&response, 1)).filter(|text| !text.is_empty()) {
                    let text = if answered { format!("\n\n{text}") } else { text };
                    push(json!({ "sessionUpdate": "agent_message_chunk", "content": text_block(&text) }));
                    answered = true;
                }
            }
            STEP_ERROR_MESSAGE => {
                let body = proto_message(&step, STEP_BODY_ERROR_MESSAGE);
                if let Some(text) = error_of(&proto_message(&body, 3)).filter(|_| proto_number(&body, 5) == Some(1.0)) {
                    push(json!({ "sessionUpdate": "agent_message_chunk", "content": text_block(&format!("\n⚠ {text}\n")) }));
                    answered = true;
                }
            }
            STEP_GENERIC => {
                if let Some(update) = tool_call(&step, row.status, &base) {
                    push(update);
                }
            }
            STEP_CHECKPOINT if row.status == STATUS_DONE => entries.push(AgyReplayEntry::Checkpoint { index }),
            _ => {}
        }
    }
    entries
}

pub fn read_agy_steps(path: &str) -> Option<Vec<StepRow>> {
    let db = open_agy_database(path)?;
    let read = || -> rusqlite::Result<Vec<StepRow>> {
        let mut query = db.prepare("SELECT idx, step_type, status, step_payload FROM steps ORDER BY idx")?;
        let rows = query.query_map([], |row| {
            Ok(StepRow {
                idx: row.get(0)?,
                step_type: row.get::<_, Option<i64>>(1)?.unwrap_or_default(),
                status: row.get::<_, Option<i64>>(2)?.unwrap_or_default(),
                step_payload: match row.get_ref(3)? {
                    ValueRef::Blob(bytes) => Some(bytes.to_vec()),
                    _ => None,
                },
            })
        })?;
        rows.collect()
    };
    read().ok()
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgySubagentSpawn {
    pub id: String,
    pub step: f64,
}

pub fn agy_subagent_spawns(root: &str, conversation_id: &str) -> Vec<AgySubagentSpawn> {
    if !is_conversation_id(conversation_id) {
        return Vec::new();
    }
    let directory = join(root, &["brain", conversation_id, ".system_generated", "subagents"]);
    let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
    let mut found: Vec<AgySubagentSpawn> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
        .filter_map(|entry| {
            let parsed = parse_json(&String::from_utf8_lossy(&fs::read(entry.path()).ok()?))?;
            let id = jstring(jget(&parsed, &["conversationId"])).filter(|id| is_conversation_id(id))?;
            Some(AgySubagentSpawn { id, step: jnum(jget(&parsed, &["spawnStepIndex"])).unwrap_or(9_007_199_254_740_991.0) })
        })
        .collect();
    found.sort_by(|lhs, rhs| lhs.step.total_cmp(&rhs.step));
    found
}
