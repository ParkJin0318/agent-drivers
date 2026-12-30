#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Once};

use agent_claude::{ClaudeAgentOptions, claude_agent, project_directory_name};
use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentSessionSpec, AgentTransport, AgentTransportEvents, AgentTurnEvent, PromptInput, SessionOpen, TurnResult,
};
use agent_protocol::i18n::{CatalogTranslator, KO_CATALOG};
use agent_protocol::{
    AgentKind, BackgroundTaskUpdate, ElicitationRequest, McpServerState, PermissionDecision, PermissionOptionKind, PermissionRequest, SessionUpdate,
    set_translator,
};
use jskit::rt::{self, AbortSignal, Deferred, LocalFuture};
use jskit::{Result, err};
use serde_json::{Value, json};
use tempfile::TempDir;

pub fn korean() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| set_translator(Arc::new(CatalogTranslator::new("ko-KR", serde_json::from_str(KO_CATALOG).unwrap()))));
}

pub fn run<T>(future: impl Future<Output = T>) -> T {
    korean();
    rt::run(future)
}

pub async fn until(condition: impl Fn() -> bool) {
    let deadline = jskit::time::now_ms() + 3_000;
    while !condition() {
        assert!(jskit::time::now_ms() <= deadline, "until: 시간 초과");
        rt::sleep(5).await;
    }
}

pub fn value(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

fn matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            expected.iter().all(|(key, expected)| actual.get(key).is_some_and(|actual| matches(actual, expected)))
        }
        (Value::Array(actual), Value::Array(expected)) => {
            actual.len() == expected.len() && actual.iter().zip(expected).all(|(actual, expected)| matches(actual, expected))
        }
        _ => actual == expected,
    }
}

#[track_caller]
pub fn has(actual: impl serde::Serialize, expected: Value) {
    let actual = value(actual);
    assert!(matches(&actual, &expected), "\n{actual:#}\ndoes not hold\n{expected:#}");
}

pub fn kind_is(update: &Value, kind: &str) -> bool {
    update["kind"] == kind
}

pub fn of_kind(updates: &[Value], kind: &str) -> Vec<Value> {
    updates.iter().filter(|update| kind_is(update, kind)).cloned().collect()
}

pub fn fake_models() -> Value {
    json!([
        { "value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default", "description": "Opus", "supportsEffort": true, "supportedEffortLevels": ["low", "medium", "high", "xhigh"], "supportsFastMode": true, "supportsAutoMode": true },
        { "value": "sonnet", "resolvedModel": "claude-sonnet-5-5", "displayName": "Sonnet", "description": "Sonnet", "supportsEffort": true, "supportedEffortLevels": ["low", "medium", "high"], "supportsAutoMode": true },
        { "value": "haiku", "resolvedModel": "claude-haiku-5-5", "displayName": "Haiku", "description": "Haiku" },
    ])
}

pub type Script = Rc<dyn Fn(Rc<FakeClaude>, Value) -> LocalFuture<()>>;
type Reply = Rc<dyn Fn(&Value) -> std::result::Result<Value, String>>;

pub struct FakeClaude {
    this: Weak<FakeClaude>,
    pub sent: RefCell<Vec<Value>>,
    pub requests: RefCell<Vec<Value>>,
    pub users: RefCell<Vec<Value>>,
    pub initialize: RefCell<Value>,
    pub settings: RefCell<Value>,
    replies: RefCell<HashMap<String, Reply>>,
    script: RefCell<Option<Script>>,
    events: RefCell<Option<Rc<dyn AgentTransportEvents>>>,
    running: Cell<bool>,
    busy: Cell<bool>,
    counter: Cell<u32>,
    waiting: RefCell<HashMap<String, Deferred<Value>>>,
}

impl FakeClaude {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|this| FakeClaude {
            this: this.clone(),
            sent: RefCell::default(),
            requests: RefCell::default(),
            users: RefCell::default(),
            initialize: RefCell::new(json!({})),
            settings: RefCell::new(json!({
                "applied": { "model": "claude-sonnet-5-5", "effort": "medium", "ultracode": false, "ultracodeAvailable": true }, "effective": { "model": "sonnet" },
            })),
            replies: RefCell::default(),
            script: RefCell::default(),
            events: RefCell::default(),
            running: Cell::new(false),
            busy: Cell::new(false),
            counter: Cell::new(0),
            waiting: RefCell::default(),
        })
    }

    pub fn reply(&self, subtype: &str, answer: Value) {
        self.reply_with(subtype, move |_| Ok(answer.clone()));
    }

    pub fn reply_with(&self, subtype: &str, answer: impl Fn(&Value) -> std::result::Result<Value, String> + 'static) {
        self.replies.borrow_mut().insert(subtype.to_owned(), Rc::new(answer));
    }

    pub fn script(&self, script: impl Fn(&Rc<FakeClaude>, &Value) + 'static) {
        *self.script.borrow_mut() = Some(Rc::new(move |fake, message| {
            script(&fake, &message);
            rt::ready(())
        }));
    }

    pub fn script_with<F: Future<Output = ()> + 'static>(&self, script: impl Fn(Rc<FakeClaude>, Value) -> F + 'static) {
        *self.script.borrow_mut() = Some(Rc::new(move |fake, message| rt::boxed(script(fake, message))));
    }

    pub fn exit(&self, code: i32, stderr_tail: &str) {
        if !self.running.replace(false) {
            return;
        }
        let (events, tail) = (self.events.borrow().clone(), stderr_tail.to_owned());
        rt::spawn(async move {
            if let Some(events) = events {
                events.exited(code, tail);
            }
        });
    }

    pub fn emit(&self, message: Value) {
        let (events, line) = (self.events.borrow().clone(), message.to_string());
        rt::spawn(async move {
            if let Some(events) = events {
                events.line(&line);
            }
        });
    }

    pub async fn ask(&self, request: Value) -> Value {
        self.counter.set(self.counter.get() + 1);
        let (id, answer) = (format!("cli_{}", self.counter.get()), Deferred::new());
        self.waiting.borrow_mut().insert(id.clone(), answer.clone());
        self.emit(json!({ "type": "control_request", "request_id": id, "request": request }));
        answer.wait().await
    }

    pub fn result(&self, patch: Value) {
        self.result_only(patch);
        self.idle();
    }

    pub fn result_only(&self, patch: Value) {
        let mut message = json!({
            "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn", "total_cost_usd": 0.25,
            "usage": { "input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 0 },
            "modelUsage": { "claude-sonnet-5-5": { "contextWindow": 200_000 } },
        });
        merge(&mut message, &patch);
        self.emit(message);
    }

    pub fn state(&self, state: &str) {
        self.emit(json!({ "type": "system", "subtype": "session_state_changed", "state": state }));
    }

    pub fn idle(&self) {
        self.busy.set(false);
        self.state("idle");
    }

    pub fn asked(&self, subtype: &str) -> Vec<Value> {
        self.requests.borrow().iter().filter(|request| request["subtype"] == subtype).cloned().collect()
    }

    fn answer(&self, request: &Value) -> std::result::Result<Value, String> {
        let subtype = request["subtype"].as_str().unwrap();
        let custom = self.replies.borrow().get(subtype).cloned();
        if let Some(custom) = custom {
            return custom(request);
        }
        Ok(match subtype {
            "initialize" => {
                let mut answer = json!({
                    "models": fake_models(), "commands": [{ "name": "compact", "description": "Compact the conversation", "argumentHint": "[instructions]" }],
                    "current_permission_mode": "default", "fast_mode_state": "off", "account": { "email": "dev@example.com", "apiProvider": "firstParty" },
                });
                merge(&mut answer, &self.initialize.borrow());
                answer
            }
            "get_settings" => self.settings.borrow().clone(),
            "get_context_usage" => json!({ "totalTokens": 1200, "maxTokens": 200_000 }),
            "mcp_status" => json!({ "mcpServers": [{ "name": "knowledge", "status": "connected", "scope": "user" }] }),
            _ => json!({}),
        })
    }
}

pub fn merge(target: &mut Value, patch: &Value) {
    for (key, value) in patch.as_object().unwrap() {
        target[key] = value.clone();
    }
}

impl AgentTransport for FakeClaude {
    fn start(&self, events: Rc<dyn AgentTransportEvents>) -> Result<Option<u32>> {
        *self.events.borrow_mut() = Some(events);
        self.running.set(true);
        Ok(None)
    }

    fn write(&self, line: &str) {
        let message: Value = serde_json::from_str(line).unwrap();
        self.sent.borrow_mut().push(message.clone());
        match message["type"].as_str() {
            Some("control_request") => {
                let request = message["request"].clone();
                self.requests.borrow_mut().push(request.clone());
                let id = &message["request_id"];
                let response = match self.answer(&request) {
                    Ok(response) => json!({ "subtype": "success", "request_id": id, "response": response }),
                    Err(error) => json!({ "subtype": "error", "request_id": id, "error": error }),
                };
                self.emit(json!({ "type": "control_response", "response": response }));
            }
            Some("control_response") => {
                let response = &message["response"];
                let answer = self.waiting.borrow_mut().remove(response["request_id"].as_str().unwrap());
                if let Some(answer) = answer {
                    answer.resolve(match response["subtype"] == "error" {
                        true => json!({ "error": response["error"] }),
                        false if response["response"].is_null() => json!({}),
                        false => response["response"].clone(),
                    });
                }
            }
            Some("user") => {
                self.users.borrow_mut().push(message.clone());
                if !self.busy.replace(true) {
                    self.state("running");
                }
                let mut echoed = message.clone();
                echoed["isReplay"] = json!(true);
                self.emit(echoed);
                let script = self.script.borrow().clone();
                match script {
                    None => self.result(json!({})),
                    Some(script) => {
                        rt::spawn(script(self.this.upgrade().unwrap(), message));
                    }
                }
            }
            _ => {}
        }
    }

    fn close_input(&self) {
        self.exit(0, "");
    }

    fn signal(&self, _signal: i32) {
        self.exit(143, "");
    }

    fn is_running(&self) -> bool {
        self.running.get()
    }
}

pub fn stream_event(fake: &FakeClaude, event: Value, parent: Option<&str>) {
    fake.emit(json!({ "type": "stream_event", "event": event, "parent_tool_use_id": parent }));
}

pub fn stream_text(fake: &FakeClaude, id: &str, text: &str, parent: Option<&str>) {
    let event = |body: Value| stream_event(fake, body, parent);
    event(json!({ "type": "message_start", "message": { "id": id } }));
    event(json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }));
    event(json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": text } }));
    fake.emit(json!({
        "type": "assistant", "parent_tool_use_id": parent, "uuid": format!("uuid-{id}"),
        "message": { "id": id, "model": "claude-sonnet-5-5", "content": [{ "type": "text", "text": text }], "usage": { "input_tokens": 900, "output_tokens": 100 } },
    }));
    event(json!({ "type": "content_block_stop", "index": 0 }));
}

pub fn stream_tool(fake: &FakeClaude, id: &str, tool_id: &str, name: &str, input: Value) {
    let event = |body: Value| stream_event(fake, body, None);
    event(json!({ "type": "message_start", "message": { "id": id } }));
    event(json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": tool_id, "name": name, "input": {} } }));
    fake.emit(json!({
        "type": "assistant", "parent_tool_use_id": null, "uuid": format!("uuid-{id}"),
        "message": { "id": id, "model": "claude-sonnet-5-5", "content": [{ "type": "tool_use", "id": tool_id, "name": name, "input": input }] },
    }));
}

pub fn tool_result(fake: &FakeClaude, tool_id: &str, content: &str, extra: Value) {
    let mut message = json!({
        "type": "user", "parent_tool_use_id": null,
        "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": tool_id, "content": content, "is_error": false }] },
    });
    merge(&mut message, &extra);
    fake.emit(message);
}

pub fn base_spec() -> AgentSessionSpec {
    AgentSessionSpec {
        env: [("HOME".to_owned(), "/tmp/no-home".to_owned())].into_iter().collect(),
        ..AgentSessionSpec::new(AgentKind::Claude, "/tmp/repo", "/bin/claude")
    }
}

pub fn spec_in(home: &str, cwd: &str) -> AgentSessionSpec {
    AgentSessionSpec { cwd: cwd.to_owned(), env: [("HOME".to_owned(), home.to_owned())].into_iter().collect(), ..base_spec() }
}

type Decide = Rc<dyn Fn(&PermissionRequest) -> LocalFuture<PermissionDecision>>;
type Answer = Rc<dyn Fn(&ElicitationRequest) -> Value>;

pub struct Seen {
    pub updates: RefCell<Vec<Value>>,
    pub permissions: RefCell<Vec<Value>>,
    pub questions: RefCell<Vec<Value>>,
    pub tasks: RefCell<Vec<Value>>,
    pub mcp: RefCell<Vec<Value>>,
    pub turns: RefCell<Vec<Value>>,
    pub withdrawn: RefCell<Vec<AbortSignal>>,
    pub exits: RefCell<Vec<(i32, String)>>,
    decide: RefCell<Decide>,
    answer: RefCell<Answer>,
}

impl AgentConnectionEvents for Seen {
    fn update(&self, update: SessionUpdate) {
        self.updates.borrow_mut().push(value(update));
    }

    fn permission(&self, request: PermissionRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>> {
        self.permissions.borrow_mut().push(value(&request));
        self.withdrawn.borrow_mut().push(withdrawn.unwrap());
        let decided = (self.decide.borrow().clone())(&request);
        rt::boxed(async move { Ok(decided.await) })
    }

    fn elicitation(&self, request: ElicitationRequest, _withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        self.questions.borrow_mut().push(value(&request));
        rt::ready(Ok((self.answer.borrow().clone())(&request)))
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        self.tasks.borrow_mut().push(value(update));
    }

    fn mcp_servers(&self, servers: Vec<McpServerState>) {
        self.mcp.borrow_mut().push(value(servers));
    }

    fn agent_turn(&self, event: AgentTurnEvent) {
        self.turns.borrow_mut().push(value(event));
    }

    fn exited(&self, code: i32, stderr_tail: String) {
        self.exits.borrow_mut().push((code, stderr_tail));
    }
}

#[derive(Clone)]
pub struct Harness {
    pub fake: Rc<FakeClaude>,
    pub connection: Rc<dyn AgentConnection>,
    pub seen: Rc<Seen>,
}

impl Harness {
    pub fn updates(&self) -> Vec<Value> {
        self.seen.updates.borrow().clone()
    }

    pub fn turns(&self) -> Vec<Value> {
        self.seen.turns.borrow().clone()
    }

    pub fn clear(&self) {
        self.seen.updates.borrow_mut().clear();
    }

    pub fn decide(&self, decision: PermissionDecision) {
        self.decide_with(move |_| rt::ready(decision.clone()));
    }

    pub fn decide_with(&self, decide: impl Fn(&PermissionRequest) -> LocalFuture<PermissionDecision> + 'static) {
        *self.seen.decide.borrow_mut() = Rc::new(decide);
    }

    pub fn answer(&self, answer: Value) {
        *self.seen.answer.borrow_mut() = Rc::new(move |_| answer.clone());
    }

    pub async fn say(&self, text: &str) -> Result<TurnResult> {
        self.connection.prompt(PromptInput::text(text)).await
    }
}

pub fn harness_with(spec: AgentSessionSpec, open: SessionOpen) -> Harness {
    let fake = FakeClaude::new();
    let connection = claude_agent(ClaudeAgentOptions::default()).connect(spec, open, Some(fake.clone())).unwrap();
    let seen = Rc::new(Seen {
        updates: RefCell::default(),
        permissions: RefCell::default(),
        questions: RefCell::default(),
        tasks: RefCell::default(),
        mcp: RefCell::default(),
        turns: RefCell::default(),
        withdrawn: RefCell::default(),
        exits: RefCell::default(),
        decide: RefCell::new(Rc::new(|request| {
            let option = request.options.iter().find(|option| option.kind == PermissionOptionKind::AllowOnce).unwrap();
            rt::ready(PermissionDecision::Selected { option_id: option.option_id.clone(), feedback: None })
        })),
        answer: RefCell::new(Rc::new(|_| json!({ "action": "cancel" }))),
    });
    connection.start(seen.clone()).unwrap();
    Harness { fake, connection, seen }
}

pub fn harness() -> Harness {
    harness_with(base_spec(), SessionOpen::New)
}

pub async fn opened() -> Harness {
    let made = harness();
    made.connection.open().await.unwrap();
    made
}

#[track_caller]
pub fn fails<T: std::fmt::Debug>(result: Result<T>, text: &str) {
    let error = result.unwrap_err();
    assert!(error.message().contains(text), "{:?} does not hold {text:?}", error.message());
}

pub fn text_error(text: &str) -> jskit::Error {
    err!("{text}")
}

pub struct Transcript {
    pub root: TempDir,
    pub home: String,
    pub cwd: String,
}

pub fn transcript(session_id: &str, entries: &[Value]) -> Transcript {
    let root = tempfile::tempdir().unwrap();
    let (home, cwd) = (root.path().join("home"), root.path().join("repo"));
    std::fs::create_dir_all(&cwd).unwrap();
    let real = std::fs::canonicalize(&cwd).unwrap();
    let directory = home.join(".claude/projects").join(project_directory_name(&real.to_string_lossy()));
    std::fs::create_dir_all(&directory).unwrap();
    let mut parent = Value::Null;
    let mut lines = String::new();
    for entry in entries {
        let mut line = json!({ "parentUuid": parent, "isSidechain": false, "sessionId": session_id });
        merge(&mut line, entry);
        if entry["uuid"].is_string() {
            parent = entry["uuid"].clone();
        }
        lines.push_str(&format!("{line}\n"));
    }
    std::fs::write(directory.join(format!("{session_id}.jsonl")), lines).unwrap();
    let text = |path: &Path| path.to_string_lossy().into_owned();
    Transcript { home: text(&home), cwd: text(&cwd), root }
}
