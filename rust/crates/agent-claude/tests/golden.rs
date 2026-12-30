#[path = "support/golden.rs"]
mod kit;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use agent_claude::*;
use agent_core::{HistoryLatest, HistorySearch};
use agent_protocol::i18n::{CatalogTranslator, KO_CATALOG};
use agent_protocol::{BackgroundTaskUpdate, JsonObject, McpServerState, SessionUpdate, set_translator};
use jskit::rt;
use kit::{Folder, Wrong, golden, object, plain, point, string};
use serde_json::{Value, json};

fn plan_steps(steps: &Value) -> Vec<Value> {
    let mut plan = ClaudePlan::new();
    let step = |step: &Value| {
        let (used, call) = step.get("use").map_or_else(|| (false, &step["result"]), |call| (true, call));
        let call = call.as_array().unwrap();
        let first = call[0].as_str().unwrap();
        plain(if used { plan.tool_use(first, call[1].as_str().unwrap(), call.get(2)) } else { plan.tool_result(first, call.get(1), call.get(2)) })
    };
    steps.as_array().unwrap().iter().map(step).collect()
}

#[test]
fn 도구의_꼴은_ts_와_같다() {
    let mut wrong = Wrong::default();
    for case in golden("tools") {
        let out = case.get("out");
        let label = case.to_string().chars().take(300).collect::<String>();
        match string(&case, "fn") {
            "facts" => wrong.check(label, tool_facts(string(&case, "name"), case.get("input"), string(&case, "cwd")), out),
            "content" => wrong.check(label, content_text(case.get("content")), out),
            "result" => wrong.check(label, tool_result_text(string(&case, "name"), case.get("content"), case.get("structured")), out),
            "images" => wrong.check(label, tool_result_images(case.get("content")), out),
            "imageBody" => wrong.exact(label, without_image_body(case.get("structured")), out),
            "inputObject" => wrong.exact(label, input_object(case.get("input")), out),
            "plan" => wrong.check(label, plan_steps(&case["steps"]), out),
            "partial" => wrong.exact(label, parse_partial_json(string(&case, "text")), out),
            other => panic!("모르는 갈래 {other}"),
        }
    }
    wrong.done();
}

#[derive(Default)]
struct Sink(RefCell<Vec<Value>>);

impl ClaudeStreamSink for Sink {
    fn update(&self, update: SessionUpdate) {
        self.0.borrow_mut().push(json!(["update", update]));
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        self.0.borrow_mut().push(json!(["task", update]));
    }

    fn mcp_servers(&self, servers: Vec<McpServerState>) {
        self.0.borrow_mut().push(json!(["mcp", servers]));
    }
}

fn play(case: &Value) -> Vec<Value> {
    let sink = Rc::new(Sink::default());
    let stream = ClaudeStream::new(sink.clone(), string(case, "cwd"));
    for step in case["steps"].as_array().unwrap() {
        if let Some(message) = step.get("m") {
            stream.receive(object(message), step.get("r").is_some());
        } else if let Some(context) = step.get("context") {
            stream.set_context(context[0].as_f64(), context[1].as_f64(), context.get(2).map(|breakdown| serde_json::from_value(breakdown.clone()).unwrap()));
        } else {
            stream.replayed();
        }
    }
    sink.0.take()
}

fn compare_events(wrong: &mut Wrong, name: &str, got: Vec<Value>, wanted: &Value) {
    let wanted = wanted.as_array().unwrap();
    for index in 0..got.len().max(wanted.len()) {
        wrong.check(format!("{name} {index}"), got.get(index), wanted.get(index));
    }
}

#[test]
fn 메시지_매핑은_ts_와_같다() {
    let mut wrong = Wrong::default();
    let cases = golden("messages");
    for case in cases.iter().chain(&golden("messages-mixed")) {
        compare_events(&mut wrong, string(case, "name"), play(case), &case["english"]);
    }
    for case in golden("decoders") {
        let input = case.get("input");
        let label = case.to_string();
        match string(&case, "fn") {
            "commands" => wrong.check(label, decode_commands(input), case.get("out")),
            "rateLimit" => wrong.check(label, decode_rate_limit(input), case.get("out")),
            "mcpServers" => wrong.check(label, decode_mcp_servers(input), case.get("out")),
            "task" => wrong.check(label, decode_task(object(&case["input"])), case.get("out")),
            other => panic!("모르는 갈래 {other}"),
        }
    }
    set_translator(Arc::new(CatalogTranslator::new("ko-KR", serde_json::from_str(KO_CATALOG).unwrap())));
    for case in &cases {
        compare_events(&mut wrong, &format!("한국어 {}", string(case, "name")), play(case), case.get("korean").unwrap_or(&case["english"]));
    }
    wrong.done();
}

fn ids(entries: &[JsonObject]) -> Vec<Value> {
    entries.iter().map(|entry| entry["uuid"].clone()).collect()
}

fn user_line(line: ClaudeUserLine) -> Value {
    match line {
        ClaudeUserLine::Human => json!({ "kind": "human" }),
        ClaudeUserLine::Command { text } => json!({ "kind": "command", "text": text }),
        ClaudeUserLine::Interrupted => json!({ "kind": "interrupted" }),
        ClaudeUserLine::Hidden => json!({ "kind": "hidden" }),
    }
}

fn said(content: Value) -> JsonObject {
    object(&json!({ "type": "user", "uuid": "u", "parentUuid": null, "message": { "role": "user", "content": content } })).clone()
}

fn subagents(path: &str) -> Vec<Value> {
    read_claude_subagents(path).into_iter().map(|subagent| json!({ "toolUseID": subagent.tool_use_id, "entries": subagent.entries })).collect()
}

fn check_chain(wrong: &mut Wrong, case: &Value) {
    let folder = Folder::new(&json!([{ "path": "t.jsonl", "parts": [case["text"]] }]));
    let path = format!("{}/t.jsonl", folder.root);
    let up_to = case.get("upTo").and_then(Value::as_str);
    let name = string(case, "name");
    let chain = read_claude_chain(&path, up_to);
    wrong.check(format!("{name} chain"), ids(&chain), case.get("chain"));
    wrong.check(format!("{name} transcript"), ids(&read_claude_transcript(&path, up_to)), case.get("transcript"));
    wrong.check(format!("{name} humans"), chain.iter().map(human_turn_id).collect::<Vec<_>>(), case.get("humans"));
    wrong.exact(format!("{name} queued"), chain.iter().map(queued_turn).collect::<Vec<_>>(), case.get("queued"));
    for each in case["points"].as_array().unwrap() {
        let at = point(&each["point"]);
        wrong.check(format!("{name} target {}", each["point"]), claude_fork_target(&chain, &at), each.get("target"));
        wrong.check(format!("{name} human {}", each["point"]), claude_human_turn(&chain, &at), each.get("human"));
    }
}

fn check_home(wrong: &mut Wrong, case: &Value) {
    let folder = Folder::new(&case["files"]);
    for lookup in case["lookups"].as_array().unwrap() {
        let out = claude_transcript_path(&folder.root, &folder.place(string(lookup, "cwd")), string(lookup, "id"));
        wrong.check(lookup, folder.hide(out), lookup.get("out"));
    }
    for list in case["lists"].as_array().unwrap() {
        let limit = list.get("limit").and_then(Value::as_u64).map(|limit| limit as usize);
        wrong.check(list, folder.hide(list_claude_sessions(&folder.root, &folder.place(string(list, "cwd")), limit)), list.get("out"));
    }
}

#[test]
fn 전사_읽기는_ts_와_같다() {
    let mut wrong = Wrong::default();
    for case in golden("transcripts") {
        match string(&case, "fn") {
            "chain" => check_chain(&mut wrong, &case),
            "missing" => {
                wrong.check("missing", read_claude_chain("/없는/파일.jsonl", None), case.get("chain"));
                wrong.check("missing", read_claude_transcript("/없는/파일.jsonl", None), case.get("transcript"));
                wrong.check("missing", subagents("/없는/파일.jsonl"), case.get("subagents"));
            }
            "subagents" => {
                let folder = Folder::new(&case["files"]);
                wrong.exact("subagents", subagents(&folder.place(string(&case, "path"))), case.get("out"));
            }
            "home" => check_home(&mut wrong, &case),
            "words" => {
                let text = string(&case, "text");
                wrong.check(&case, claude_command_text(text), case.get("command"));
                wrong.check(&case, user_line(claude_user_line(&said(json!(text)))), case.get("line"));
                wrong.check(&case, user_line(claude_user_line(&said(json!([{ "type": "text", "text": text }])))), case.get("blocks"));
            }
            "line" => {
                let entry = object(&case["entry"]);
                wrong.check(&case, user_line(claude_user_line(entry)), case.get("out"));
                wrong.check(&case, is_claude_human_turn(entry), case.get("human"));
                wrong.check(&case, claude_user_text(entry.get("message").and_then(|message| message.get("content"))), case.get("text"));
                wrong.exact(&case, queued_turn(entry), case.get("queued"));
            }
            other => panic!("모르는 갈래 {other}"),
        }
    }
    wrong.done();
}

fn check_search(wrong: &mut Wrong, case: &Value) {
    let folder = Folder::new(&case["files"]);
    let (home, projects_root) = match string(case, "kind") {
        "home" => (folder.root.clone(), None),
        _ => ("/없는/집".to_owned(), Some(format!("{}/projects", folder.root))),
    };
    for search in case["searches"].as_array().unwrap() {
        let options = HistorySearch { home: home.clone(), limit: search["limit"].as_u64().unwrap() as usize, projects_root: projects_root.clone() };
        wrong.check(search, folder.hide(rt::run(search_claude_sessions(string(search, "query"), &options))), search.get("out"));
    }
    for latest in case["latest"].as_array().unwrap() {
        let excluding = latest["excluding"].as_array().unwrap().iter().map(|id| id.as_str().unwrap().to_owned()).collect();
        let options = HistoryLatest { home: home.clone(), excluding, projects_root: projects_root.clone() };
        wrong.check(latest, folder.hide(latest_claude_session_in(&folder.place(string(latest, "cwd")), &options)), latest.get("out"));
    }
}

fn check_many(wrong: &mut Wrong, case: &Value) {
    let user = |text: &str| Value::String(format!("{}\n", json!({ "type": "user", "message": { "role": "user", "content": text } })));
    let file = |index: u64| {
        let text = if index == 402 { "맨 끝".to_owned() } else { format!("말 {index}") };
        json!({ "path": format!("projects/-m/s{index}.jsonl"), "parts": [user(&text)], "at": case["at"].as_u64().unwrap() - index * 1000 })
    };
    let folder = Folder::new(&(0..case["count"].as_u64().unwrap()).map(file).collect());
    let options = HistorySearch { home: "/없는/집".to_owned(), limit: 5, projects_root: Some(format!("{}/projects", folder.root)) };
    wrong.check("many", rt::run(search_claude_sessions("맨 끝", &options)), case.get("out"));
}

#[test]
fn 지난_세션_찾기는_ts_와_같다() {
    let mut wrong = Wrong::default();
    for case in golden("history") {
        match string(&case, "fn") {
            "directory" => wrong.check(&case, project_directory_name(string(&case, "cwd")), case.get("out")),
            "title" => {
                let folder = Folder::new(&json!([{ "path": "t.jsonl", "parts": case["parts"] }]));
                wrong.check(string(&case, "name"), title_of_file(Path::new(&format!("{}/t.jsonl", folder.root))), case.get("out"));
            }
            "titleOfDirectory" => {
                let folder = Folder::new(&json!([{ "path": "t.jsonl", "directory": true }]));
                wrong.check("titleOfDirectory", title_of_file(Path::new(&format!("{}/t.jsonl", folder.root))), case.get("out"));
            }
            "noTitle" => wrong.check("noTitle", title_of_file(Path::new("/없는/파일.jsonl")), case.get("out")),
            "search" => check_search(&mut wrong, &case),
            "many" => check_many(&mut wrong, &case),
            other => panic!("모르는 갈래 {other}"),
        }
    }
    wrong.done();
}
