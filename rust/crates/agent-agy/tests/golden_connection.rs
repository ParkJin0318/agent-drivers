use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Once};

use agent_agy::{AgyConnection, AgyConnectionInit, AgyServer, AgyToolResult, FlowServer};
use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentLaunchCommand, AgentSessionSpec, AgentTransport, AgentTransportEvents, ForkPoint, PromptFile, PromptInput,
    SessionClose, agent_error_code,
};
use agent_protocol::i18n::{CatalogTranslator, KO_CATALOG};
use agent_protocol::{
    AgentKind, BackgroundTaskUpdate, ElicitationRequest, ImageAttachment, McpAction, PermissionDecision, PermissionRequest, SessionUpdate, set_translator,
};
use futures::stream::{self, LocalBoxStream, StreamExt};
use indexmap::{IndexMap, IndexSet};
use jskit::rt::{self, AbortSignal, Deferred, LocalFuture};
use jskit::{Result, err, json as js, re};
use serde::Serialize;
use serde_json::{Value, json};

fn plain(value: impl Serialize) -> Value {
    js::parse(&js::stringify(&serde_json::to_value(value).unwrap())).unwrap()
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_else(|| panic!("{key} 가 글이 아니다: {value}"))
}

#[derive(Default)]
struct Log {
    entries: RefCell<Vec<Value>>,
    ids: RefCell<IndexSet<String>>,
}

impl Log {
    fn note(&self, entry: impl Serialize) {
        let text = js::stringify(&plain(entry));
        let ids = &mut *self.ids.borrow_mut();
        let masked = re!("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").replace_all(&text, |found: &jskit::regex::Captures| {
            let (index, _) = ids.insert_full(found[0].to_owned());
            format!("<uuid-{}>", index + 1)
        });
        self.entries.borrow_mut().push(js::parse(&masked).unwrap());
    }
}

struct Tap {
    log: Rc<Log>,
    events: RefCell<Option<Rc<dyn AgentTransportEvents>>>,
    pending: RefCell<Vec<(Value, String)>>,
    running: Cell<bool>,
}

impl Tap {
    fn events(&self) -> Rc<dyn AgentTransportEvents> {
        self.events.borrow().clone().unwrap()
    }

    fn answer(&self, method: &str, key: &str, answer: Option<&Value>) {
        let at = self.pending.borrow().iter().position(|(_, pending)| pending == method);
        let Some(at) = at else { return };
        let (id, _) = self.pending.borrow_mut().remove(at);
        let mut message = json!({ "jsonrpc": "2.0", "id": id });
        if let Some(answer) = answer {
            message[key] = answer.clone();
        }
        self.events().line(&js::stringify(&message));
    }
}

impl AgentTransport for Tap {
    fn start(&self, events: Rc<dyn AgentTransportEvents>) -> Result<Option<u32>> {
        *self.events.borrow_mut() = Some(events);
        self.running.set(true);
        Ok(Some(4321))
    }

    fn write(&self, line: &str) {
        let message = js::parse(line).unwrap();
        if let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) {
            self.pending.borrow_mut().push((id.clone(), method.to_owned()));
        }
        self.log.note(("write", message));
    }

    fn close_input(&self) {
        self.log.note(["closeInput"]);
    }

    fn signal(&self, signal: i32) {
        self.log.note(("signal", signal));
    }

    fn is_running(&self) -> bool {
        self.running.get()
    }
}

#[derive(Default)]
struct Pipe {
    items: RefCell<VecDeque<Value>>,
    wake: RefCell<Option<Deferred<()>>>,
}

impl Pipe {
    fn wake(&self) {
        if let Some(wake) = self.wake.take() {
            wake.resolve(());
        }
    }

    async fn next(&self, signal: &AbortSignal) -> Option<Result<Value>> {
        loop {
            if let Some(item) = self.items.borrow_mut().pop_front() {
                let failed = item.get("fail").map(|message| Err(err!("{}", message.as_str().unwrap())));
                return item.get("frame").cloned().map(Ok).or(failed);
            }
            if signal.aborted() {
                return None;
            }
            let wake = Deferred::new();
            *self.wake.borrow_mut() = Some(wake.clone());
            wake.wait().await;
        }
    }
}

struct Server {
    log: Rc<Log>,
    asked: RefCell<Vec<(String, Deferred<Result<Value>>)>>,
    pipes: RefCell<HashMap<String, Rc<Pipe>>>,
    available: bool,
    streams: bool,
}

impl Server {
    fn settle(&self, method: &str, answer: Result<Value>) {
        let at = self.asked.borrow().iter().position(|(asked, _)| asked == method);
        if let Some(at) = at {
            let (_, asked) = self.asked.borrow_mut().remove(at);
            asked.resolve(answer);
        }
    }
}

struct Following {
    log: Rc<Log>,
    id: String,
    pipe: Rc<Pipe>,
    signal: AbortSignal,
    failed: bool,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.log.note(("unfollow", &self.id));
    }
}

impl FlowServer for Server {
    fn call(&self, method: &str, body: Value, timeout_ms: Option<u64>) -> LocalFuture<Result<Value>> {
        let answer = Deferred::new();
        self.asked.borrow_mut().push((method.to_owned(), answer.clone()));
        self.log.note(("ask", method, body, timeout_ms));
        rt::boxed(answer.wait())
    }

    fn stream(&self, _method: &str, body: Value, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>> {
        let (log, id, pipe) = (self.log.clone(), string(&body, "conversationId").to_owned(), Rc::new(Pipe::default()));
        self.pipes.borrow_mut().insert(id.clone(), pipe.clone());
        let start = async move {
            log.note(("follow", body));
            let aborted = pipe.clone();
            signal.on_abort(move || aborted.wake());
            Following { log, id, pipe, signal, failed: false }
        };
        stream::once(start)
            .flat_map(|following| {
                stream::unfold(following, |mut following| async move {
                    if following.failed {
                        return None;
                    }
                    let item = following.pipe.next(&following.signal).await?;
                    following.failed = item.is_err();
                    Some((item, following))
                })
            })
            .boxed_local()
    }
}

impl AgyServer for Server {
    fn available(&self, timeout_ms: Option<u64>) -> LocalFuture<bool> {
        self.log.note(("available", timeout_ms));
        rt::ready(self.available)
    }

    fn streams(&self) -> bool {
        self.streams
    }
}

struct Events {
    log: Rc<Log>,
    waiting: RefCell<Vec<Deferred<Result<Value>>>>,
}

impl Events {
    fn wait(&self) -> LocalFuture<Result<Value>> {
        let answer = Deferred::new();
        self.waiting.borrow_mut().push(answer.clone());
        rt::boxed(answer.wait())
    }

    fn settle(&self, index: &Value, answer: Result<Value>) {
        let waiting = self.waiting.borrow().get(index.as_u64().unwrap() as usize).cloned();
        if let Some(waiting) = waiting {
            waiting.resolve(answer);
        }
    }
}

impl AgentConnectionEvents for Events {
    fn update(&self, update: SessionUpdate) {
        self.log.note(("update", update));
    }

    fn permission(&self, request: PermissionRequest, _withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>> {
        self.log.note(("permission", request));
        let answer = self.wait();
        rt::boxed(async move { Ok(serde_json::from_value(answer.await?).unwrap()) })
    }

    fn elicitation(&self, request: ElicitationRequest, _withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        self.log.note(("elicitation", request));
        self.wait()
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        self.log.note(("task", update));
    }

    fn exited(&self, code: i32, stderr_tail: String) {
        self.log.note(("exited", code, stderr_tail));
    }
}

fn input(value: &Value) -> PromptInput {
    let image = |image: &Value| ImageAttachment {
        id: String::new(),
        media_type: string(image, "mediaType").to_owned(),
        data: image["data"].as_array().unwrap().iter().map(|byte| byte.as_u64().unwrap() as u8).collect(),
    };
    PromptInput {
        images: value["images"].as_array().into_iter().flatten().map(image).collect(),
        files: value.get("files").map(|files| serde_json::from_value::<Vec<PromptFile>>(files.clone()).unwrap()).unwrap_or_default(),
        ..PromptInput::text(value["text"].as_str().unwrap_or_default())
    }
}

fn point(value: &Value) -> ForkPoint {
    match (value["turn"].as_i64(), value["cursor"].as_str()) {
        (Some(turn), _) => ForkPoint::Turn(turn),
        (_, Some(cursor)) => ForkPoint::Cursor(cursor.to_owned()),
        _ => ForkPoint::Message(string(value, "message").to_owned()),
    }
}

fn plainly<T: Serialize + 'static>(answer: LocalFuture<Result<T>>) -> LocalFuture<Result<Value>> {
    rt::boxed(async move { answer.await.map(|value| serde_json::to_value(value).unwrap()) })
}

fn call(connection: &AgyConnection, name: &str, args: &[Value]) -> Option<LocalFuture<Result<Value>>> {
    let word = |index: usize| args[index].as_str().unwrap();
    Some(match name {
        "open" => plainly(connection.open()),
        "options" => plainly(connection.options()),
        "prompt" => plainly(connection.prompt(input(&args[0]))),
        "steer" => plainly(connection.steer(input(&args[0]))),
        "cancel" => {
            connection.cancel();
            return None;
        }
        "closeInput" => {
            connection.close_input();
            return None;
        }
        "signal" => {
            connection.signal(args[0].as_i64().unwrap() as i32);
            return None;
        }
        "close" => plainly(connection.close(SessionClose { discard: args.first().is_some_and(|options| options["discard"] == true) })),
        "setConfig" => plainly(connection.set_config(word(0), word(1))),
        "listSessions" => plainly(connection.list_sessions(word(0))),
        "fork" => plainly(connection.fork(args.first().map(point))),
        "sideQuestion" => plainly(connection.side_question(word(0)).unwrap()),
        "planUsage" => {
            let usage = plainly(connection.plan_usage().unwrap());
            rt::boxed(async move {
                let mut usage = usage.await?;
                usage["fetchedAt"] = json!(0);
                Ok(usage)
            })
        }
        "stopTask" => plainly(connection.stop_task(word(0)).unwrap()),
        "rewindFiles" => plainly(connection.rewind_files(point(&args[0]), args[1] == true).unwrap()),
        "rename" => plainly(connection.rename(word(0)).unwrap()),
        "transcripts" => connection.subagents().map_or_else(|| rt::ready(Ok(json!("흐름이 산다"))), |subagents| plainly(subagents.transcripts())),
        "mcpStatus" => connection.mcp().map_or_else(|| rt::ready(Ok(json!("없다"))), |mcp| plainly(mcp.status())),
        "mcpAct" => {
            let action: McpAction = serde_json::from_value(args[0].clone()).unwrap();
            connection.mcp().map_or_else(|| rt::ready(Ok(json!("없다"))), |mcp| plainly(mcp.act(action, word(1))))
        }
        "forget" => plainly(connection.forget(word(0))),
        other => panic!("모르는 부름 {other}"),
    })
}

fn tool_results(given: &Value) -> IndexMap<String, AgyToolResult> {
    let result = |result: &Value| AgyToolResult { text: result["text"].as_str().map(str::to_owned), images: None };
    given.as_object().into_iter().flatten().map(|(id, given)| (id.clone(), result(given))).collect()
}

async fn settle() {
    for _ in 0..40 {
        rt::tick().await;
    }
}

async fn play(case: &Value, prelude: &[Value]) -> Vec<Value> {
    let log = Rc::new(Log::default());
    let tap = Rc::new(Tap { log: log.clone(), events: RefCell::default(), pending: RefCell::default(), running: Cell::new(false) });
    let server = case.get("server").map(|server| {
        let (available, streams) = (server["available"] != false, server["stream"] == true);
        Rc::new(Server { log: log.clone(), asked: RefCell::default(), pipes: RefCell::default(), available, streams })
    });
    let given = &case["spec"];
    let mut spec = AgentSessionSpec::new(AgentKind::Agy, "/tmp/저장소", "/bin/agy");
    spec.env.insert("HOME".to_owned(), "/tmp/no-home".to_owned());
    spec.bare = given["bare"] == true;
    spec.skip_permissions = given["skipPermissions"] == true;
    spec.mcp_servers = given.get("mcpServers").map(|servers| serde_json::from_value(servers.clone()).unwrap()).unwrap_or_default();
    let command = AgentLaunchCommand { argv: vec!["/bin/agy".into(), "acp".into()], cwd: spec.cwd.clone(), ..AgentLaunchCommand::default() };
    let open = case.get("open").cloned().unwrap_or_else(|| json!({ "kind": "new" }));
    let mut init = AgyConnectionInit::new(spec, serde_json::from_value(open).unwrap(), command);
    init.session_params = case["params"].as_object().cloned().unwrap_or_default();
    let children: Vec<String> = case["children"].as_array().into_iter().flatten().map(|child| child.as_str().unwrap().to_owned()).collect();
    init.subagent_sessions = Rc::new(move |_| children.clone());
    if let Some(results) = case.get("results").cloned() {
        init.tool_results = Some(Rc::new(move |id| tool_results(&results[id])));
    }
    init.transport = Some(tap.clone());
    init.language_server = server.clone().map(|server| server as Rc<dyn AgyServer>);
    let connection = AgyConnection::new(init);
    let events = Rc::new(Events { log: log.clone(), waiting: RefCell::default() });
    log.note(("start", connection.start(events.clone()).unwrap()));
    let mut calls = 0;
    for step in prelude.iter().chain(case["steps"].as_array().unwrap()) {
        let step = step.as_array().unwrap();
        let (kind, args) = (step[0].as_str().unwrap(), &step[1..]);
        match kind {
            "line" | "lines" => args.iter().for_each(|raw| tap.events().line(raw.as_str().unwrap())),
            "call" => {
                let index = calls;
                calls += 1;
                if let Some(answer) = call(&connection, args[0].as_str().unwrap(), &args[1..]) {
                    let log = log.clone();
                    rt::spawn(async move {
                        match answer.await {
                            Ok(value) => log.note(("done", index, value)),
                            Err(error) => log.note(("failed", index, error.message(), agent_error_code(&error))),
                        }
                    });
                }
            }
            "reply" => tap.answer(args[0].as_str().unwrap(), "result", args.get(1)),
            "refuse" => tap.answer(args[0].as_str().unwrap(), "error", args.get(1)),
            "serve" | "fail" => {
                if let Some(server) = &server {
                    let answer = if kind == "serve" { Ok(args[1].clone()) } else { Err(err!("{}", args[1].as_str().unwrap())) };
                    server.settle(args[0].as_str().unwrap(), answer);
                }
            }
            "pipe" => {
                let pipe = server.as_ref().and_then(|server| server.pipes.borrow().get(args[0].as_str().unwrap()).cloned());
                if let Some(pipe) = pipe {
                    pipe.items.borrow_mut().extend(args[1..].iter().cloned());
                    pipe.wake();
                }
            }
            "decide" => events.settle(&args[0], Ok(args[1].clone())),
            "break" => events.settle(&args[0], Err(err!("받지 못했다"))),
            "pass" => rt::sleep(args[0].as_u64().unwrap()).await,
            "exit" => {
                tap.running.set(false);
                tap.events().exited(args[0].as_i64().unwrap() as i32, args[1].as_str().unwrap().to_owned());
            }
            "mark" => log.entries.borrow_mut().clear(),
            other => panic!("모르는 걸음 {other}"),
        }
        settle().await;
    }
    log.note(("running", connection.is_running(), connection.subagents().is_none(), connection.mcp().is_none()));
    log.entries.take()
}

fn settled(entry: &Value) -> bool {
    entry[0] == "done" || entry[0] == "failed"
}

fn in_call_order(mut log: Vec<Value>) -> Vec<Value> {
    for run in log.chunk_by_mut(|before, after| settled(before) && settled(after)) {
        run.sort_by_key(|entry| entry[1].as_u64());
    }
    log
}

fn shown(entry: Option<&Value>) -> String {
    let Some(entry) = entry else { return "없다".to_owned() };
    if entry[0] == "write" || entry[0] == "ask" { js::stringify(entry) } else { js::stringify(&sorted(entry)) }
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().map(|(key, value)| (key.clone(), sorted(value))).collect();
            fields.sort_by(|left, right| left.0.cmp(&right.0));
            Value::Object(fields.into_iter().collect())
        }
        Value::Array(items) => items.iter().map(sorted).collect(),
        _ => value.clone(),
    }
}

fn compare(name: &str) {
    static ZONE: Once = Once::new();
    ZONE.call_once(|| unsafe { std::env::set_var("TZ", "Asia/Seoul") });
    set_translator(Arc::new(CatalogTranslator::new("ko-KR", serde_json::from_str(KO_CATALOG).unwrap())));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(format!("{name}.json"));
    let cases = js::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let (preludes, cases) = cases.as_array().unwrap().split_first().unwrap();
    let mut wrong = Vec::new();
    for case in cases {
        let prelude = case.get("after").map(|after| preludes["preludes"][after.as_str().unwrap()].as_array().unwrap().clone()).unwrap_or_default();
        let got = in_call_order(rt::run(async {
            tokio::time::pause();
            play(case, &prelude).await
        }));
        let wanted = in_call_order(case["log"].as_array().unwrap().clone());
        let differs =
            (0..got.len().max(wanted.len())).map(|index| (index, shown(got.get(index)), shown(wanted.get(index)))).find(|(_, got, wanted)| got != wanted);
        if let Some((index, got, wanted)) = differs {
            wrong.push(format!("[{} {index}]\n  받음 {got}\n  바람 {wanted}", string(case, "name")));
        }
    }
    assert!(wrong.is_empty(), "{}개가 다르다\n{}", wrong.len(), wrong[..wrong.len().min(12)].join("\n"));
}

#[test]
fn 연결이_주고받는_것은_ts_와_같다() {
    compare("connection");
}

#[test]
fn 어긋난_흐름에서도_연결은_ts_와_같다() {
    compare("connection-mixed");
}
