#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Once};

use agent_agy::{AgyBlanks, AgyConnection, AgyConnectionInit, AgyServer, AgyToolResult, FlowServer};
use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentLaunchCommand, AgentSessionSpec, AgentTransport, AgentTransportEvents, PromptInput, SessionOpen,
};
use agent_protocol::i18n::{CatalogTranslator, KO_CATALOG};
use agent_protocol::{AgentKind, BackgroundTaskUpdate, ElicitationRequest, PermissionDecision, PermissionRequest, SessionUpdate, set_translator};
use futures::FutureExt;
use futures::stream::{self, LocalBoxStream, StreamExt};
use indexmap::IndexMap;
use jskit::rt::{self, AbortSignal, Deferred, LocalFuture};
use jskit::{Result, err};
use serde_json::{Value, json};
use tempfile::TempDir;

/// The golden values were recorded in Seoul; call before anything reads the local time.
pub fn seoul() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe { std::env::set_var("TZ", "Asia/Seoul") });
}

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

#[track_caller]
pub fn fails<T: std::fmt::Debug>(result: Result<T>, part: &str) {
    let message = result.expect_err("오류를 던져야 한다").message();
    assert!(message.contains(part), "{message} 에 {part} 가 없다");
}

pub fn deciding(option_id: &str, feedback: Option<&str>) -> PermissionDecision {
    PermissionDecision::Selected { option_id: option_id.to_owned(), feedback: feedback.map(str::to_owned) }
}

pub fn say(text: &str) -> PromptInput {
    PromptInput::text(text)
}

pub struct FakeError {
    pub code: i64,
    pub message: String,
}

pub fn fault(code: i64, message: &str) -> Option<FakeError> {
    Some(FakeError { code, message: message.to_owned() })
}

#[derive(Clone)]
pub struct FakeModes {
    pub current: String,
    pub ids: Vec<String>,
}

pub fn modes(current: &str, ids: &[&str]) -> FakeModes {
    FakeModes { current: current.to_owned(), ids: ids.iter().map(|id| (*id).to_owned()).collect() }
}

#[derive(Default)]
pub struct FakeAgyInit {
    pub session_id: Option<String>,
    pub modes: Option<FakeModes>,
    pub config_options: Option<Vec<Value>>,
    pub new_session_error: Option<FakeError>,
    pub mode_only: bool,
}

pub fn named(session_id: &str) -> FakeAgyInit {
    FakeAgyInit { session_id: Some(session_id.to_owned()), ..FakeAgyInit::default() }
}

pub fn with_modes(modes: FakeModes) -> FakeAgyInit {
    FakeAgyInit { modes: Some(modes), ..FakeAgyInit::default() }
}

fn default_config(modes: &FakeModes) -> Vec<Value> {
    vec![
        json!({
            "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "sonnet",
            "options": [{ "value": "sonnet", "name": "Sonnet" }, { "value": "haiku", "name": "Haiku" }],
        }),
        json!({
            "id": "effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": "medium",
            "options": [{ "value": "low", "name": "Low" }, { "value": "medium", "name": "Medium" }, { "value": "high", "name": "High" }],
        }),
        json!({
            "id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": modes.current,
            "options": modes.ids.iter().map(|id| json!({ "value": id, "name": id })).collect::<Vec<_>>(),
        }),
    ]
}

pub struct Turn {
    pub session_id: String,
    pub prompt: Vec<Value>,
    pub text: String,
}

type Script = Rc<dyn Fn(Rc<FakeAgy>, Turn) -> LocalFuture<Result<Option<String>>>>;

pub struct FakeAgy {
    this: Weak<FakeAgy>,
    pub received: RefCell<Vec<Value>>,
    pub session_params: RefCell<Vec<Value>>,
    pub prompts: RefCell<Vec<Turn>>,
    pub config_changes: RefCell<Vec<Value>>,
    pub closed: RefCell<Vec<String>>,
    pub client_capabilities: RefCell<Option<Value>>,
    pub cancelled: Cell<u32>,
    pub replay: RefCell<Vec<Value>>,
    pub replays: RefCell<HashMap<String, Vec<Value>>>,
    pub listed: RefCell<Vec<Value>>,
    script: RefCell<Option<Script>>,
    pub config_error: RefCell<Option<FakeError>>,
    events: RefCell<Option<Rc<dyn AgentTransportEvents>>>,
    running: Cell<bool>,
    next_id: Cell<i64>,
    waiting: RefCell<HashMap<i64, Deferred<Value>>>,
    config: RefCell<Vec<Value>>,
    sessions: Cell<u32>,
    session_id: Option<String>,
    modes: FakeModes,
    new_session_error: Option<FakeError>,
}

impl FakeAgy {
    pub fn new(init: FakeAgyInit) -> Rc<Self> {
        let modes = init.modes.unwrap_or_else(|| modes("default", &["default", "acceptEdits", "plan", "bypassPermissions"]));
        let config =
            init.config_options.unwrap_or_else(|| default_config(&modes).into_iter().filter(|option| !init.mode_only || option["id"] != "mode").collect());
        Rc::new_cyclic(|this| FakeAgy {
            this: this.clone(),
            received: RefCell::default(),
            session_params: RefCell::default(),
            prompts: RefCell::default(),
            config_changes: RefCell::default(),
            closed: RefCell::default(),
            client_capabilities: RefCell::default(),
            cancelled: Cell::new(0),
            replay: RefCell::default(),
            replays: RefCell::default(),
            listed: RefCell::default(),
            script: RefCell::default(),
            config_error: RefCell::default(),
            events: RefCell::default(),
            running: Cell::new(false),
            next_id: Cell::new(1),
            waiting: RefCell::default(),
            config: RefCell::new(config),
            sessions: Cell::new(0),
            session_id: init.session_id,
            modes,
            new_session_error: init.new_session_error,
        })
    }

    pub fn script<F: Future<Output = Result<Option<String>>> + 'static>(&self, script: impl Fn(Rc<FakeAgy>, Turn) -> F + 'static) {
        *self.script.borrow_mut() = Some(Rc::new(move |agent, turn| rt::boxed(script(agent, turn))));
    }

    pub fn closed(&self) -> Vec<String> {
        self.closed.borrow().clone()
    }

    pub fn session_methods(&self) -> Vec<String> {
        self.session_params.borrow().iter().map(|entry| entry["method"].as_str().unwrap().to_owned()).collect()
    }

    pub fn config_changes(&self) -> Value {
        Value::Array(self.config_changes.borrow().clone())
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

    pub fn update(&self, session_id: &str, update: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session_id, "update": update } }));
    }

    pub fn request(&self, method: &str, params: Value) -> LocalFuture<Value> {
        let id = 10_000 + self.next_id.get();
        self.next_id.set(self.next_id.get() + 1);
        let answer = Deferred::new();
        self.waiting.borrow_mut().insert(id, answer.clone());
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        rt::boxed(async move { answer.wait().await })
    }

    pub fn say(&self, session_id: &str, text: &str) {
        self.update(session_id, json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }));
    }

    pub fn session_id(&self) -> String {
        self.session_id.clone().unwrap_or_else(|| format!("fake-session-{}", self.sessions.get()))
    }

    fn send(&self, message: Value) {
        let (events, line) = (self.events.borrow().clone(), message.to_string());
        rt::spawn(async move {
            if let Some(events) = events {
                events.line(&line);
            }
        });
    }

    fn reply(&self, id: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn refuse(&self, id: &Value, code: i64, message: &str) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }));
    }

    fn answer(&self, id: Value, method: &str, params: Value) {
        match method {
            "initialize" => {
                *self.client_capabilities.borrow_mut() = params.get("clientCapabilities").cloned();
                self.reply(
                    &id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": true, "promptCapabilities": { "image": true },
                            "sessionCapabilities": { "resume": {}, "close": {}, "load": {}, "list": {}, "additionalDirectories": {} },
                        },
                        "authMethods": [],
                    }),
                );
            }
            "session/new" | "session/load" | "session/resume" => {
                let new = method == "session/new";
                self.session_params.borrow_mut().push(json!({ "method": method, "params": params }));
                if let Some(error) = self.new_session_error.as_ref().filter(|_| new) {
                    return self.refuse(&id, error.code, &error.message);
                }
                if new {
                    self.sessions.set(self.sessions.get() + 1);
                }
                let session_id = if new { self.session_id() } else { params["sessionId"].as_str().unwrap().to_owned() };
                if method == "session/load" {
                    let updates = self.replays.borrow().get(&session_id).cloned().unwrap_or_else(|| self.replay.borrow().clone());
                    for update in updates {
                        self.update(&session_id, update);
                    }
                }
                let mut opened = if new { json!({ "sessionId": session_id }) } else { json!({}) };
                opened["modes"] = json!({
                    "currentModeId": self.modes.current,
                    "availableModes": self.modes.ids.iter().map(|mode| json!({ "id": mode, "name": mode })).collect::<Vec<_>>(),
                });
                opened["configOptions"] = Value::Array(self.config.borrow().clone());
                self.reply(&id, opened);
            }
            "session/prompt" => {
                let prompt = params["prompt"].as_array().cloned().unwrap_or_default();
                let text = prompt_text(&prompt);
                let session_id = params["sessionId"].as_str().unwrap().to_owned();
                self.prompts.borrow_mut().push(Turn { session_id: session_id.clone(), prompt: prompt.clone(), text: text.clone() });
                let agent = self.this.upgrade().unwrap();
                let script = self.script.borrow().clone();
                let mut turn = script.map_or_else(|| rt::ready(Ok(None)), |script| script(agent.clone(), Turn { session_id, prompt, text }));
                let done = (&mut turn).now_or_never();
                rt::spawn(async move {
                    let stop = match done {
                        Some(stop) => stop,
                        None => turn.await,
                    };
                    match stop {
                        Ok(stop) => agent.reply(
                            &id,
                            json!({ "stopReason": stop.as_deref().unwrap_or("end_turn"), "usage": { "inputTokens": 10, "outputTokens": 5, "totalTokens": 15 } }),
                        ),
                        Err(error) => agent.refuse(&id, -32603, &error.message()),
                    }
                });
            }
            "session/set_config_option" => {
                if let Some(error) = &*self.config_error.borrow() {
                    return self.refuse(&id, error.code, &error.message);
                }
                let (config_id, value) = (params["configId"].clone(), params["value"].clone());
                self.config_changes.borrow_mut().push(json!({ "configId": config_id, "value": value }));
                for option in self.config.borrow_mut().iter_mut().filter(|option| option["id"] == config_id) {
                    option["currentValue"] = value.clone();
                }
                let options = self.config.borrow().clone();
                self.reply(&id, json!({ "configOptions": options }));
            }
            "session/set_mode" => {
                self.config_changes.borrow_mut().push(json!({ "configId": "mode", "value": params["modeId"] }));
                self.reply(&id, json!({}));
            }
            "session/list" => self.reply(&id, json!({ "sessions": *self.listed.borrow() })),
            "session/close" => {
                self.closed.borrow_mut().push(params["sessionId"].as_str().unwrap().to_owned());
                self.reply(&id, json!({}));
            }
            _ => self.refuse(&id, -32601, &format!("fake: {method}")),
        }
    }
}

fn prompt_text(prompt: &[Value]) -> String {
    prompt.iter().filter(|block| block["type"] == "text").map(|block| block["text"].as_str().unwrap()).collect::<Vec<_>>().join("\n")
}

impl AgentTransport for FakeAgy {
    fn start(&self, events: Rc<dyn AgentTransportEvents>) -> Result<Option<u32>> {
        *self.events.borrow_mut() = Some(events);
        self.running.set(true);
        Ok(None)
    }

    fn write(&self, line: &str) {
        let message: Value = serde_json::from_str(line).unwrap();
        self.received.borrow_mut().push(message.clone());
        let id = message.get("id").cloned();
        let Some(method) = message["method"].as_str() else {
            let answer = id.and_then(|id| id.as_i64()).and_then(|id| self.waiting.borrow_mut().remove(&id));
            if let Some(answer) = answer {
                answer.resolve(message["result"].clone());
            }
            return;
        };
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        match id {
            Some(id) => self.answer(id, method, params),
            None if method == "session/cancel" => self.cancelled.set(self.cancelled.get() + 1),
            None => {}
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

type Reply = Rc<dyn Fn(&Value) -> Result<Value>>;
type Stream = Rc<dyn Fn(&Value, AbortSignal) -> LocalBoxStream<'static, Result<Value>>>;

pub struct FakeServer {
    pub calls: RefCell<Vec<Value>>,
    replies: HashMap<String, Reply>,
    available: Cell<bool>,
    stream: Option<Stream>,
}

pub fn fake_server(replies: Value) -> FakeServer {
    let mut server = FakeServer { calls: RefCell::default(), replies: HashMap::new(), available: Cell::new(true), stream: None };
    for (method, reply) in replies.as_object().unwrap().clone() {
        server.replies.insert(method, Rc::new(move |_| Ok(reply.clone())));
    }
    server
}

impl FakeServer {
    pub fn on(mut self, method: &str, reply: impl Fn(&Value) -> Result<Value> + 'static) -> Self {
        self.replies.insert(method.to_owned(), Rc::new(reply));
        self
    }

    pub fn failing(self, method: &str, message: &str) -> Self {
        let message = message.to_owned();
        self.on(method, move |_| Err(err!("{message}")))
    }

    pub fn unreachable(self) -> Self {
        self.available.set(false);
        self
    }

    pub fn set_available(&self, available: bool) {
        self.available.set(available);
    }

    pub fn streaming(mut self, flow: &Rc<FakeFlow>) -> Self {
        let flow = flow.clone();
        self.stream = Some(Rc::new(move |body, signal| flow.stream(body, signal)));
        self
    }

    pub fn broken_stream(mut self, message: &str) -> Self {
        let message = message.to_owned();
        self.stream = Some(Rc::new(move |_, _| stream::iter([Err(err!("{message}"))]).boxed_local()));
        self
    }

    pub fn calls(&self) -> Value {
        Value::Array(self.calls.borrow().clone())
    }

    pub fn methods(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|call| call["method"].as_str().unwrap().to_owned()).collect()
    }

    pub fn last(&self) -> Value {
        self.calls.borrow().last().unwrap().clone()
    }

    pub fn last_of(&self, count: usize) -> Value {
        let calls = self.calls.borrow();
        Value::Array(calls[calls.len() - count..].to_vec())
    }

    pub fn body(&self, method: &str) -> Value {
        self.calls.borrow().iter().find(|call| call["method"] == method).unwrap()["body"].clone()
    }
}

impl FlowServer for FakeServer {
    fn call(&self, method: &str, body: Value, _timeout_ms: Option<u64>) -> LocalFuture<Result<Value>> {
        self.calls.borrow_mut().push(json!({ "method": method, "body": body }));
        settled(self.replies.get(method).map_or_else(|| Ok(json!({})), |reply| reply(&body)))
    }

    fn stream(&self, _method: &str, body: Value, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>> {
        (self.stream.as_ref().unwrap())(&body, signal)
    }
}

fn settled<T: 'static>(value: T) -> LocalFuture<T> {
    rt::boxed(async move {
        rt::tick().await;
        value
    })
}

impl AgyServer for FakeServer {
    fn available(&self, _timeout_ms: Option<u64>) -> LocalFuture<bool> {
        settled(self.available.get())
    }

    fn streams(&self) -> bool {
        self.stream.is_some()
    }
}

#[derive(Default)]
struct FlowQueue {
    frames: VecDeque<Value>,
    wake: Option<Deferred<()>>,
}

#[derive(Default)]
pub struct FakeFlow {
    queues: RefCell<HashMap<String, FlowQueue>>,
    pub opened: RefCell<Vec<String>>,
    pub closed: RefCell<Vec<String>>,
}

struct OpenStream {
    flow: Rc<FakeFlow>,
    conversation_id: String,
    signal: AbortSignal,
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.flow.closed.borrow_mut().push(self.conversation_id.clone());
    }
}

pub fn fake_flow() -> Rc<FakeFlow> {
    Rc::default()
}

impl FakeFlow {
    pub fn push(&self, conversation_id: &str, update: Value) {
        let wake = {
            let mut queues = self.queues.borrow_mut();
            let queue = queues.entry(conversation_id.to_owned()).or_default();
            queue.frames.push_back(json!({ "update": update }));
            queue.wake.clone()
        };
        if let Some(wake) = wake {
            wake.resolve(());
        }
    }

    pub fn has_opened(&self, conversation_id: &str) -> bool {
        self.opened.borrow().iter().any(|id| id == conversation_id)
    }

    pub fn has_closed(&self, conversation_id: &str) -> bool {
        self.closed.borrow().iter().any(|id| id == conversation_id)
    }

    pub fn stream(self: &Rc<Self>, body: &Value, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>> {
        let (flow, conversation_id) = (self.clone(), body["conversationId"].as_str().unwrap().to_owned());
        let start = async move {
            flow.opened.borrow_mut().push(conversation_id.clone());
            OpenStream { flow, conversation_id, signal }
        };
        stream::once(start)
            .flat_map(|open| {
                stream::unfold(open, |open| async move {
                    loop {
                        let wake = {
                            let mut queues = open.flow.queues.borrow_mut();
                            let queue = queues.entry(open.conversation_id.clone()).or_default();
                            if let Some(frame) = queue.frames.pop_front() {
                                drop(queues);
                                return Some((Ok(frame), open));
                            }
                            if open.signal.aborted() {
                                return None;
                            }
                            let wake = Deferred::new();
                            queue.wake = Some(wake.clone());
                            wake
                        };
                        let aborted = wake.clone();
                        open.signal.on_abort(move || {
                            aborted.resolve(());
                        });
                        wake.wait().await;
                    }
                })
            })
            .boxed_local()
    }
}

pub fn base_spec() -> AgentSessionSpec {
    let mut spec = AgentSessionSpec::new(AgentKind::Agy, "/tmp/repo", "/bin/agy");
    spec.env.insert("HOME".to_owned(), "/tmp/no-home".to_owned());
    spec
}

pub fn spec_with(change: impl FnOnce(&mut AgentSessionSpec)) -> AgentSessionSpec {
    let mut spec = base_spec();
    change(&mut spec);
    spec
}

pub fn resume(session_id: &str, replay: bool) -> Option<SessionOpen> {
    Some(SessionOpen::Resume { session_id: session_id.to_owned(), replay })
}

type Decide = Rc<dyn Fn(&PermissionRequest) -> PermissionDecision>;
type ToolResults = Rc<dyn Fn(&str) -> IndexMap<String, AgyToolResult>>;

#[derive(Default)]
pub struct Options {
    pub spec: Option<AgentSessionSpec>,
    pub open: Option<SessionOpen>,
    pub stdio: FakeAgyInit,
    pub server: Option<Rc<FakeServer>>,
    pub children: Vec<String>,
    pub session_params: Option<Value>,
    pub decide: Option<Decide>,
    pub blanks: Option<Rc<AgyBlanks>>,
    pub tool_results: Option<ToolResults>,
}

#[derive(Default)]
pub struct Heard {
    pub updates: RefCell<Vec<Value>>,
    pub permissions: RefCell<Vec<Value>>,
    pub tasks: RefCell<Vec<Value>>,
    decide: Option<Decide>,
}

impl AgentConnectionEvents for Heard {
    fn update(&self, update: SessionUpdate) {
        self.updates.borrow_mut().push(value(update));
    }

    fn permission(&self, request: PermissionRequest, _withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>> {
        self.permissions.borrow_mut().push(value(&request));
        rt::ready(Ok(self.decide.as_ref().map_or_else(|| deciding(&request.options[0].option_id, None), |decide| decide(&request))))
    }

    fn elicitation(&self, _request: ElicitationRequest, _withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        rt::ready(Ok(json!({ "action": "accept", "content": { "color": "blue" } })))
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        self.tasks.borrow_mut().push(value(update));
    }

    fn exited(&self, _code: i32, _stderr_tail: String) {}
}

pub struct Harness {
    pub fake: Rc<FakeAgy>,
    pub connection: Rc<AgyConnection>,
    pub heard: Rc<Heard>,
}

impl Harness {
    pub fn updates(&self) -> Value {
        Value::Array(self.heard.updates.borrow().clone())
    }

    pub fn update_count(&self) -> usize {
        self.heard.updates.borrow().len()
    }

    pub fn has_update(&self, update: &Value) -> bool {
        self.heard.updates.borrow().contains(update)
    }

    pub fn forget_updates(&self) {
        self.heard.updates.borrow_mut().clear();
    }

    pub fn tasks(&self) -> Value {
        Value::Array(self.heard.tasks.borrow().clone())
    }

    pub fn last_permission(&self) -> Value {
        self.heard.permissions.borrow().last().unwrap().clone()
    }
}

pub fn harness(options: Options) -> Harness {
    let fake = FakeAgy::new(options.stdio);
    let spec = options.spec.unwrap_or_else(base_spec);
    let command = AgentLaunchCommand { argv: vec!["/bin/agy".into(), "acp".into()], cwd: spec.cwd.clone(), ..AgentLaunchCommand::default() };
    let children = options.children;
    let mut init = AgyConnectionInit::new(spec, options.open.unwrap_or(SessionOpen::New), command);
    init.session_params = options.session_params.map(|params| params.as_object().unwrap().clone()).unwrap_or_default();
    init.subagent_sessions = Rc::new(move |_| children.clone());
    init.transport = Some(fake.clone());
    init.language_server = options.server.map(|server| server as Rc<dyn AgyServer>);
    init.blanks = options.blanks;
    init.tool_results = options.tool_results;
    let connection = AgyConnection::new(init);
    let heard = Rc::new(Heard { decide: options.decide, ..Heard::default() });
    connection.start(heard.clone()).unwrap();
    Harness { fake, connection, heard }
}

pub fn served(server: &Rc<FakeServer>) -> Options {
    Options { server: Some(server.clone()), ..Options::default() }
}

pub struct Temporary {
    _directory: TempDir,
    path: PathBuf,
}

impl Temporary {
    pub fn path(&self, parts: &[&str]) -> String {
        parts.iter().fold(self.path.clone(), |path, part| path.join(part)).to_string_lossy().into_owned()
    }
}

pub fn temporary() -> Temporary {
    korean();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    Temporary { _directory: directory, path }
}

pub fn write(path: &str, body: impl AsRef<[u8]>) {
    fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

pub fn names(directory: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

pub fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

pub fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap()
}

pub fn read_json(path: &str) -> Value {
    serde_json::from_str(&read(path)).unwrap()
}

#[derive(Clone, Copy, Default)]
pub struct PackOptions {
    pub hooks: bool,
    pub bin: bool,
}

pub fn pack_with(root: &Temporary, name: &str, options: PackOptions) -> String {
    let put = |parts: &[&str], body: &str| write(&root.path(&[&["packs", name], parts].concat()), body);
    let manifest = json!({ "name": name, "version": "0.1.0", "description": format!("{name} 팩"), "author": { "name": "acme" } });
    put(&[".claude-plugin", "plugin.json"], &manifest.to_string());
    for skill in ["cli", "vault"] {
        put(&["skills", skill, "SKILL.md"], &format!("---\nname: {skill}\ndescription: {name} {skill}\n---\n본문\n"));
    }
    put(
        &["agents", "writer.md"],
        "---\nname: writer\ndescription: >-\n  위키 쪽을 쓴다: 지시문대로\ntools: Read, Edit, Write, Bash, mcp__knowledge__search, Task\nmodel: opus\neffort: high\n---\n\n너는 쓰는 에이전트다.\n",
    );
    put(&["agents", "reviewer.md"], "---\nname: reviewer\ndescription: 읽고 대조한다\n---\n읽는다\n");
    if options.hooks {
        put(&["hooks", "hooks.json"], &json!({ "hooks": { "PostToolUse": [] } }).to_string());
        put(&["hooks", "agy-hooks.json"], &json!({ name: { "PostInvocation": [{ "type": "command", "command": "./hooks/report.sh" }] } }).to_string());
        put(&["hooks", "report.sh"], "#!/bin/sh\n");
    }
    if options.bin {
        put(&["bin", "acme"], "#!/bin/sh\n");
    }
    root.path(&["packs", name])
}

pub fn pack(root: &Temporary, name: &str) -> String {
    pack_with(root, name, PackOptions::default())
}
