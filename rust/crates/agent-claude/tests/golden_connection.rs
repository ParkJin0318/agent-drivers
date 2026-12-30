#[path = "support/golden.rs"]
mod kit;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use agent_claude::{ClaudeAgentOptions, claude_agent};
use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentInspectTopic, AgentSessionSpec, AgentTransport, AgentTransportEvents, AgentTurnEvent, GateDecision, GateJudge,
    PromptFile, PromptInput, SessionClose, agent_error_code,
};
use agent_protocol::i18n::{CatalogTranslator, KO_CATALOG};
use agent_protocol::{
    AgentKind, BackgroundTaskUpdate, ElicitationRequest, ImageAttachment, McpAction, McpServerState, PermissionDecision, PermissionRequest, SessionUpdate,
    set_translator,
};
use indexmap::IndexSet;
use jskit::rt::{self, AbortSignal, Deferred, LocalFuture};
use jskit::{Result, err, json as js, re};
use kit::{Folder, Wrong, golden, plain, point, string};
use serde::Serialize;
use serde_json::{Value, json};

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

    fn real(&self, text: &str) -> String {
        let ids = self.ids.borrow();
        ids.iter().enumerate().fold(text.to_owned(), |text, (index, id)| text.replace(&format!("<uuid-{}>", index + 1), id))
    }
}

struct Tap {
    log: Rc<Log>,
    events: RefCell<Option<Rc<dyn AgentTransportEvents>>>,
    pending: RefCell<Vec<(String, String)>>,
    running: Cell<bool>,
}

impl Tap {
    fn events(&self) -> Rc<dyn AgentTransportEvents> {
        self.events.borrow().clone().unwrap()
    }

    fn line(&self, line: &str) {
        self.events().line(line);
    }

    fn answer(&self, subtype: &str, answer: impl FnOnce(&str) -> Value) {
        let at = self.pending.borrow().iter().position(|(_, pending)| pending == subtype);
        let Some(at) = at else { return };
        let (id, _) = self.pending.borrow_mut().remove(at);
        self.line(&js::stringify(&json!({ "type": "control_response", "response": answer(&id) })));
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
        if message["type"] == "control_request" {
            self.pending.borrow_mut().push((string(&message, "request_id").to_owned(), string(&message["request"], "subtype").to_owned()));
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

struct Events {
    log: Rc<Log>,
    waiting: RefCell<Vec<Deferred<Result<Value>>>>,
}

impl Events {
    fn wait(&self, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        let answer = Deferred::new();
        self.waiting.borrow_mut().push(answer.clone());
        let (index, log) = (self.waiting.borrow().len() - 1, self.log.clone());
        let withdrawn = withdrawn.unwrap();
        if !withdrawn.aborted() {
            withdrawn.on_abort(move || log.note(("withdrawn", index)));
        }
        rt::boxed(async move { answer.wait().await })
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

    fn permission(&self, request: PermissionRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>> {
        self.log.note(("permission", request));
        let answer = self.wait(withdrawn);
        rt::boxed(async move { Ok(serde_json::from_value(answer.await?).unwrap()) })
    }

    fn elicitation(&self, request: ElicitationRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        self.log.note(("elicitation", request));
        self.wait(withdrawn)
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        self.log.note(("task", update));
    }

    fn mcp_servers(&self, servers: Vec<McpServerState>) {
        self.log.note(("mcp", servers));
    }

    fn agent_turn(&self, event: AgentTurnEvent) {
        self.log.note(("turn", event));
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
        text: value["text"].as_str().unwrap_or_default().to_owned(),
        images: value["images"].as_array().into_iter().flatten().map(image).collect(),
        files: value.get("files").map(|files| serde_json::from_value::<Vec<PromptFile>>(files.clone()).unwrap()).unwrap_or_default(),
        origin: value.get("origin").map(|origin| serde_json::from_value(origin.clone()).unwrap()),
    }
}

fn plainly<T: Serialize + 'static>(answer: LocalFuture<Result<T>>) -> LocalFuture<Result<Value>> {
    rt::boxed(async move { answer.await.map(|value| serde_json::to_value(value).unwrap()) })
}

fn call(connection: &dyn AgentConnection, name: &str, args: &[Value]) -> Option<LocalFuture<Result<Value>>> {
    let word = |index: usize| args[index].as_str().unwrap();
    let given = |index: usize| args.get(index).filter(|value| !value.is_null());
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
        "close" => plainly(connection.close(SessionClose::default())),
        "setConfig" => plainly(connection.set_config(word(0), word(1))),
        "listSessions" => plainly(connection.list_sessions(word(0))),
        "fork" => plainly(connection.fork(given(0).map(point))),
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
        "taskOutput" => plainly(connection.task_output(word(0)).unwrap()),
        "rewindFiles" => plainly(connection.rewind_files(point(&args[0]), args[1] == true).unwrap()),
        "reload" => plainly(connection.reload().unwrap()),
        "inspect" => plainly(connection.inspect(serde_json::from_value::<AgentInspectTopic>(args[0].clone()).unwrap()).unwrap()),
        "sendToBackground" => plainly(connection.send_to_background(given(0).and_then(Value::as_str)).unwrap()),
        "rename" => plainly(connection.rename(word(0)).unwrap()),
        "mcpStatus" => plainly(connection.mcp().unwrap().status()),
        "mcpAct" => plainly(connection.mcp().unwrap().act(serde_json::from_value::<McpAction>(args[0].clone()).unwrap(), word(1))),
        "mcpSignIn" => plainly(connection.mcp().unwrap().sign_in(word(0)).unwrap()),
        other => panic!("모르는 부름 {other}"),
    })
}

fn gate(kind: &str, log: &Rc<Log>) -> GateJudge {
    let (kind, log) = (kind.to_owned(), log.clone());
    Rc::new(move |judged| {
        log.note(("gate", judged));
        match kind.as_str() {
            "deny" => Some(GateDecision::deny("막았다")),
            "ask" => Some(GateDecision::ask("물어본다")),
            "throw" => panic!("판단하지 못했다"),
            _ => None,
        }
    })
}

async fn settle() {
    for _ in 0..40 {
        rt::tick().await;
    }
}

async fn play(folder: &Folder, case: &Value, prelude: &[Value]) -> Vec<Value> {
    let log = Rc::new(Log::default());
    let tap = Rc::new(Tap { log: log.clone(), events: RefCell::default(), pending: RefCell::default(), running: Cell::new(false) });
    let home = folder.place("ROOT/home");
    let given = case.get("spec").cloned().unwrap_or_else(|| json!({}));
    let spec = AgentSessionSpec {
        env: [("HOME".to_owned(), home)].into_iter().collect(),
        bare: given["bare"] == true,
        system_prompt_append: given["systemPromptAppend"].as_str().map(str::to_owned),
        gate: given["gate"].as_str().map(|kind| gate(kind, &log)),
        ..AgentSessionSpec::new(AgentKind::Claude, folder.place("ROOT/repo"), "/bin/claude")
    };
    let open = case.get("open").cloned().unwrap_or_else(|| json!({ "kind": "new" }));
    let connection = claude_agent(ClaudeAgentOptions::default()).connect(spec, serde_json::from_value(open).unwrap(), Some(tap.clone())).unwrap();
    let events = Rc::new(Events { log: log.clone(), waiting: RefCell::default() });
    log.note(("start", connection.start(events.clone()).unwrap()));
    let mut calls = 0;
    for step in prelude.iter().chain(case["steps"].as_array().unwrap()) {
        let step = step.as_array().unwrap();
        let (kind, args) = (step[0].as_str().unwrap(), &step[1..]);
        let real = |text: &str| log.real(&folder.place(text));
        match kind {
            "line" | "lines" => args.iter().for_each(|raw| tap.line(&real(raw.as_str().unwrap()))),
            "call" => {
                let index = calls;
                calls += 1;
                let values = js::parse(&real(&js::stringify(&json!(args[1..])))).unwrap();
                if let Some(answer) = call(&*connection, args[0].as_str().unwrap(), values.as_array().unwrap()) {
                    let log = log.clone();
                    rt::spawn(async move {
                        match answer.await {
                            Ok(value) => log.note(("done", index, value)),
                            Err(error) => log.note(("failed", index, error.message(), agent_error_code(&error))),
                        }
                    });
                }
            }
            "reply" => {
                let mut response = json!({ "subtype": "success", "request_id": null });
                if let Some(answer) = args.get(1) {
                    response["response"] = answer.clone();
                }
                tap.answer(args[0].as_str().unwrap(), |id| {
                    response["request_id"] = json!(id);
                    js::parse(&folder.place(&js::stringify(&response))).unwrap()
                });
            }
            "refuse" => tap.answer(args[0].as_str().unwrap(), |id| json!({ "subtype": "error", "request_id": id, "error": args[1] })),
            "decide" => events.settle(&args[0], Ok(args[1].clone())),
            "break" => events.settle(&args[0], Err(err!("받지 못했다"))),
            "exit" => {
                tap.running.set(false);
                tap.events().exited(args[0].as_i64().unwrap() as i32, args[1].as_str().unwrap().to_owned());
            }
            "mark" => log.entries.borrow_mut().clear(),
            other => panic!("모르는 걸음 {other}"),
        }
        settle().await;
    }
    log.note(("running", connection.is_running()));
    log.entries.take()
}

fn settled(entry: &Value) -> bool {
    entry[0] == "done" || entry[0] == "failed"
}

fn in_call_order(log: &Value) -> Vec<Value> {
    let mut log = log.as_array().unwrap().clone();
    for run in log.chunk_by_mut(|before, after| settled(before) && settled(after)) {
        run.sort_by_key(|entry| entry[1].as_u64());
    }
    log
}

fn compare(name: &str) {
    set_translator(Arc::new(CatalogTranslator::new("ko-KR", serde_json::from_str(KO_CATALOG).unwrap())));
    let mut wrong = Wrong::default();
    let cases = golden(name);
    let (preludes, cases) = cases.split_first().unwrap();
    for case in cases {
        let folder = Folder::new(case.get("files").unwrap_or(&Value::Null));
        let prelude = case.get("after").map(|after| preludes["preludes"][after.as_str().unwrap()].as_array().unwrap().clone()).unwrap_or_default();
        let got = folder.hide(rt::run(play(&folder, case, &prelude)));
        let (got, wanted) = (in_call_order(&got), in_call_order(&case["log"]));
        for index in 0..got.len().max(wanted.len()) {
            let label = format!("{} {index}", string(case, "name"));
            let before = wrong.count;
            if wanted.get(index).is_some_and(|entry| entry[0] == "write") {
                wrong.exact(label, got.get(index), wanted.get(index));
            } else {
                wrong.check(label, got.get(index), wanted.get(index));
            }
            if wrong.count > before {
                break;
            }
        }
    }
    wrong.done();
}

#[test]
fn 연결이_주고받는_것은_ts_와_같다() {
    compare("connection");
}

#[test]
fn 어긋난_흐름에서도_연결은_ts_와_같다() {
    compare("connection-mixed");
}
