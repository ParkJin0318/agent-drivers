mod support;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};

use agent_agy::*;
use agent_protocol::{BackgroundTaskUpdate, PermissionDecision, SessionUpdate};
use futures::StreamExt;
use futures::stream::{self, LocalBoxStream};
use jskit::rt::{self, AbortSignal, Deferred, LocalFuture};
use jskit::{Error, Num, Result, json};
use serde_json::{Value, json};
use support::{korean, run, seoul};
use uuid::Uuid;

macro_rules! golden {
    ($name:literal) => {{
        seoul();
        serde_json::from_str::<Value>(include_str!(concat!("golden/", $name, ".json"))).unwrap()
    }};
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn number(value: &Value) -> i64 {
    value.as_i64().unwrap()
}

fn check(cases: usize, wrong: Vec<String>) {
    assert!(cases > 0);
    assert!(wrong.is_empty(), "{cases}개 가운데 {}개가 다르다\n{}", wrong.len(), wrong.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
}

fn differs(name: impl std::fmt::Display, got: Value, wanted: &Value) -> Option<String> {
    (got != *wanted || given(&got) != given(wanted)).then(|| format!("[{name}]\n  받음 {got}\n  바람 {wanted}"))
}

fn given(value: &Value) -> Vec<Option<String>> {
    let call = value.get("update").unwrap_or(value);
    ["rawInput", "rawOutput", "input", "requestedSchema"].iter().map(|key| call.get(key).map(Value::to_string)).collect()
}

fn exact(value: f64) -> String {
    format!("{value:.0}")
}

fn shown(fields: &[ProtoField]) -> Value {
    fields.iter().map(|field| json!([exact(field.number as f64), field.value.map(|value| value.to_string()), field.bytes.map(hex)])).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect()
}

#[test]
fn proto_wire_가_ts_와_같이_읽는다() {
    let golden = golden!("proto-wire");
    let wrong = rows(&golden)
        .iter()
        .flat_map(|case| {
            let bytes = unhex(text(&case["hex"]));
            let fields = proto_fields(&bytes);
            let read: Value = (1..=3)
                .map(|number| {
                    json!({
                        "text": proto_text(&fields, number),
                        "texts": proto_texts(&fields, number),
                        "number": proto_number(&fields, number).map(exact),
                        "message": shown(&proto_message(&fields, number)),
                        "messages": proto_messages(&fields, number).iter().map(|message| shown(message)).collect::<Value>(),
                        "map": proto_string_map(&fields, number),
                        "timestamp": proto_timestamp(&fields, number).map(exact),
                    })
                })
                .collect();
            [differs(&case["name"], shown(&fields), &case["fields"]), differs(&case["name"], read, &case["read"])]
        })
        .flatten()
        .collect();
    check(rows(&golden).len(), wrong);
}

fn decoded(name: &str, input: Option<&Value>) -> Value {
    match name {
        "modeFromAgy" => json!(mode_from_agy(text(input.unwrap()))),
        "modeToAgy" => json!(mode_to_agy(text(input.unwrap()))),
        "decodeSessionUpdate" => json!(decode_session_update(input)),
        "agyInputFacts" => json!(agy_input_facts(input)),
        "decodeCommands" => json!(decode_commands(input)),
        "decodeConfigOptions" => json!(decode_config_options(input)),
        "decodeModes" => {
            let decoded = decode_modes(input);
            let mut out = json!({ "modes": decoded.modes });
            if let Some(current) = decoded.current {
                out["current"] = json!(current);
            }
            out
        }
        "decodeElicitation" => json!(decode_elicitation(input)),
        "decodeTurnUsage" => json!(decode_turn_usage(input)),
        "permissionOutcome" => permission_outcome(&serde_json::from_value::<PermissionDecision>(input.unwrap().clone()).unwrap()),
        "decodeToolCall" => json!(decode_tool_call(input)),
        "decodePermissionRequest" => json!(decode_permission_request(input)),
        _ => panic!("모르는 함수다: {name}"),
    }
}

fn check_decoded(golden: &Value) {
    korean();
    let wrong = rows(golden)
        .iter()
        .filter_map(|case| {
            let (name, input) = (text(&case["fn"]), case.get("in"));
            differs(format!("{name} {}", input.unwrap_or(&Value::Null)), decoded(name, input), &case["out"])
        })
        .collect();
    check(rows(golden).len(), wrong);
}

#[test]
fn stdio_decode_가_ts_와_같이_읽는다() {
    check_decoded(&golden!("stdio-decode"));
}

#[test]
fn 도구_호출과_허가_요청을_ts_와_같이_읽는다() {
    check_decoded(&golden!("tool-call"));
}

fn events_json(events: &FlowEvents) -> Value {
    let children: Value = events
        .children
        .iter()
        .map(|child| {
            let mut out = json!({ "conversationID": child.conversation_id, "stepIndex": child.step_index });
            if let Some(id) = &child.tool_call_id {
                out["toolCallID"] = json!(id);
            }
            out
        })
        .collect();
    json!({
        "children": children, "tasks": events.tasks, "updates": events.updates,
        "running": events.running, "idle": events.idle, "first": events.first,
    })
}

#[test]
fn flow_reader_가_ts_와_같이_틀을_잇는다() {
    korean();
    let golden = golden!("flow");
    let mut wrong = Vec::new();
    for case in rows(&golden) {
        for wanted in rows(&case["reads"]) {
            let (main, past) = (wanted["main"] == true, wanted["past"] == true);
            let name = format!("{} main={main} past={past}", case["name"]);
            let mut reader = FlowReader::new(main, past);
            for (at, (op, wanted)) in rows(&case["ops"]).iter().zip(rows(&wanted["events"])).enumerate() {
                if let Some(learned) = op.get("learn") {
                    reader.learn(number(&learned[0]), text(&learned[1]));
                } else {
                    wrong.extend(differs(format!("{name} {at}"), events_json(&reader.read(&op["frame"])), wanted));
                }
            }
            let ids = ["a", "b", "c", "late", "t0", "t1", "t2", "t3", "t4"];
            wrong.extend(differs(&name, ids.iter().map(|id| reader.step_index(id)).collect::<Vec<_>>().into(), &wanted["stepIndex"]));
            wrong.extend(differs(&name, json!([0, 1, 2, 3, 4, 9].map(|index| reader.tool_call_at(index))), &wanted["toolCallAt"]));
        }
    }
    check(rows(&golden).len(), wrong);
}

#[test]
fn 꼴이_어긋난_틀과_문맥_쓰임을_ts_와_같이_읽는다() {
    korean();
    let golden = golden!("flow-frame");
    let usage = rows(&golden["usage"])
        .iter()
        .filter_map(|case| differs(case.get("in").unwrap_or(&Value::Null), json!(context_usage_from_flow(case.get("in"))), &case["out"]));
    let odd = rows(&golden["odd"]).iter().filter_map(|case| {
        let mut reader = FlowReader::new(true, true);
        reader.read(&json!({}));
        reader.read(&golden["tracked"]);
        differs(&case["in"], events_json(&reader.read(&case["in"])), &case["out"])
    });
    check(rows(&golden["usage"]).len() + rows(&golden["odd"]).len(), usage.chain(odd).collect());
}

#[test]
fn 파일에서_읽은_글을_ts_와_같이_읽는다() {
    let golden = golden!("files");
    let mut wrong = Vec::new();
    for case in rows(&golden["workspaces"]) {
        wrong.extend(differs(&case["in"], json!(agy_workspace_paths(text(&case["in"]))), &case["out"]));
    }
    for case in rows(&golden["events"]) {
        let event = agy_token_event(text(&case["in"]), "대화", 77.0).map(|event| {
            let mut out = json!({ "at": event.at, "model": event.model });
            for (key, count) in [("input", event.input), ("cacheRead", event.cache_read), ("cacheWrite", event.cache_write), ("output", event.output)] {
                out[key] = serde_json::from_str(&json::stringify(&Num(count))).unwrap();
            }
            if let Some(key) = event.key {
                out["key"] = json!(key);
            }
            out
        });
        wrong.extend(differs(&case["in"], json!(event), &case["out"]));
    }
    for case in rows(&golden["texts"]) {
        wrong.extend(differs(&case["in"], json!(agy_result_text(case["in"].as_str())), &case["out"]));
    }
    for case in rows(&golden["steps"]) {
        let result = agy_step_result(case.get("in")).map(|result| {
            let mut out = json!({});
            if let Some(text) = result.text {
                out["text"] = json!(text);
            }
            if let Some(images) = result.images {
                out["images"] = json!(images);
            }
            out
        });
        wrong.extend(differs(&case["in"], json!(result), &case["out"]));
    }
    check(rows(&golden["events"]).len(), wrong);
}

type Log = Rc<RefCell<Vec<Value>>>;

struct Played {
    script: Value,
    log: Log,
    opened: RefCell<HashMap<String, usize>>,
    calls: RefCell<VecDeque<Value>>,
    flow: RefCell<Weak<AgyFlow>>,
}

struct Open {
    id: String,
    signal: AbortSignal,
    log: Log,
    actions: VecDeque<Value>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.log.borrow_mut().push(json!(["close", self.id, self.signal.aborted()]));
    }
}

async fn until(signal: &AbortSignal, ms: Option<u64>) {
    let woken = Deferred::new();
    let wake = woken.clone();
    let listening = signal.on_abort(move || {
        wake.resolve(());
    });
    match ms {
        Some(ms) => {
            rt::within(ms, woken.wait()).await;
        }
        None => woken.wait().await,
    }
    listening();
}

async fn next_frame(open: Option<Open>) -> Option<(Result<Value>, Option<Open>)> {
    let mut open = open?;
    while let Some(action) = open.actions.pop_front() {
        if let Some(frame) = action.get("frame") {
            return Some((Ok(frame.clone()), Some(open)));
        }
        if open.signal.aborted() {
            return None;
        }
        if let Some(ms) = action["deaf"].as_u64() {
            rt::sleep(ms).await;
        } else if action["fail"] == true {
            return Some((Err(Error::msg("끊겼다")), None));
        } else {
            until(&open.signal, action["wait"].as_u64()).await;
        }
    }
    None
}

impl FlowServer for Played {
    fn call(&self, method: &str, body: Value, timeout_ms: Option<u64>) -> LocalFuture<Result<Value>> {
        self.log.borrow_mut().push(json!(["call", method, body, timeout_ms]));
        let next = self.calls.borrow_mut().pop_front().unwrap();
        rt::boxed(async move {
            if let Some(ms) = next["wait"].as_u64() {
                rt::sleep(ms).await;
            }
            if next["fail"] == true { Err(Error::msg("답이 없다")) } else { Ok(next["reply"].clone()) }
        })
    }

    fn stream(&self, method: &str, body: Value, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>> {
        let id = text(&body["conversationId"]).to_owned();
        let turn = {
            let mut opened = self.opened.borrow_mut();
            let count = opened.entry(id.clone()).or_default();
            *count += 1;
            *count - 1
        };
        let actions = match self.script["streams"].get(&id).map(rows) {
            Some(turns) => rows(turns.get(turn).or(turns.last()).unwrap()).iter().cloned().collect(),
            None => VecDeque::from([json!({ "hold": true })]),
        };
        let mut asked = body;
        asked["subscriberId"] = json!(Uuid::parse_str(text(&asked["subscriberId"])).unwrap().get_version_num() == 4);
        self.log.borrow_mut().push(json!(["open", method, asked]));
        stream::unfold(Some(Open { id, signal, log: self.log.clone(), actions }), next_frame).boxed_local()
    }
}

impl AgyFlowSink for Played {
    fn child(&self, conversation_id: &str, parent_tool_call_id: &str, historical: bool) {
        self.log.borrow_mut().push(json!(["child", conversation_id, parent_tool_call_id, historical]));
        self.flow.borrow().upgrade().unwrap().watch_child(conversation_id, historical);
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        self.log.borrow_mut().push(json!(["task", update]));
    }

    fn update(&self, update: SessionUpdate) {
        self.log.borrow_mut().push(json!(["update", update]));
    }

    fn down(&self) {
        self.log.borrow_mut().push(json!(["down", self.flow.borrow().upgrade().unwrap().live()]));
    }
}

fn later(ms: Option<u64>, work: impl FnOnce() + 'static) {
    if let Some(ms) = ms {
        rt::spawn(async move {
            rt::sleep(ms).await;
            work();
        });
    }
}

async fn play(script: &Value) -> Value {
    let log = Log::default();
    let played = Rc::new(Played {
        script: script.clone(),
        log: log.clone(),
        opened: RefCell::default(),
        calls: RefCell::new(script.get("calls").map(rows).unwrap_or_default().iter().cloned().collect()),
        flow: RefCell::default(),
    });
    let options = AgyFlowOptions { past: script["past"] == true, retry_delay_ms: script["retry"].as_u64(), child_idle_grace_ms: script["grace"].as_u64() };
    let flow = AgyFlow::new(played.clone(), played.clone(), options);
    *played.flow.borrow_mut() = Rc::downgrade(&flow);
    let started = flow.start("main", script["timeout"].as_u64().unwrap_or(1000));
    rt::spawn({
        let (log, flow) = (log.clone(), flow.clone());
        async move {
            let attached = started.await;
            log.borrow_mut().push(json!(["started", attached, flow.live()]));
        }
    });
    later(script["stopAfter"].as_u64(), {
        let (log, flow) = (log.clone(), flow.clone());
        move || {
            log.borrow_mut().push(json!(["stop"]));
            flow.stop();
        }
    });
    for watch in script.get("watch").map(rows).unwrap_or_default() {
        let (flow, id, historical) = (flow.clone(), text(&watch["id"]).to_owned(), watch["historical"] == true);
        later(watch["after"].as_u64(), move || flow.watch_child(&id, historical));
    }
    rt::sleep(script["settle"].as_u64().unwrap()).await;
    let mut shown = log.borrow().clone();
    shown.push(json!(["live", flow.live()]));
    for probe in script.get("probes").map(rows).unwrap_or_default() {
        shown.push(json!(["at", probe[0], probe[1], flow.step_index(text(&probe[0]), text(&probe[1]))]));
    }
    flow.stop();
    shown.into()
}

#[test]
fn agy_flow_가_ts_와_같은_차례로_듣고_알리고_놓는다() {
    let golden = golden!("flow-watch");
    let wrong = rows(&golden)
        .iter()
        .filter_map(|case| {
            let log = run(async {
                tokio::time::pause();
                play(&case["script"]).await
            });
            differs(&case["name"], log, &case["log"])
        })
        .collect();
    check(rows(&golden).len(), wrong);
}
