use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_core::{AgentError, AgentErrorCode, AgentTransport, AgentTransportEvents};
use agent_protocol::{JsonObject, jget, jobj, jstr, parse_json, t};
use indexmap::IndexMap;
use jskit::re;
use jskit::regex::RegexExt;
use jskit::rt::{self, AbortController, AbortSignal, Deferred, LocalFuture, Timer};
use jskit::text::{self, trim};
use jskit::{Result, json};
use serde::de::IgnoredAny;
use serde_json::{Value, json};

pub trait ClaudeWireHandlers {
    fn message(&self, message: &JsonObject);
    fn request(&self, request: JsonObject, signal: AbortSignal) -> LocalFuture<Result<Value>>;
    fn exited(&self, code: i32, stderr_tail: String);
}

struct Waiting {
    answer: Deferred<Result<Value>>,
    timer: Option<Timer>,
}

pub const REQUEST_TIMEOUT_MS: u64 = 60_000;

pub struct ClaudeWire {
    transport: Rc<dyn AgentTransport>,
    handlers: RefCell<Option<Rc<dyn ClaudeWireHandlers>>>,
    waiting: RefCell<IndexMap<String, Waiting>>,
    incoming: RefCell<IndexMap<String, AbortController>>,
    counter: Cell<u64>,
    closed: RefCell<Option<String>>,
}

struct WireEvents {
    wire: Rc<ClaudeWire>,
    handlers: Rc<dyn ClaudeWireHandlers>,
}

impl AgentTransportEvents for WireEvents {
    fn line(&self, line: &str) {
        self.wire.receive(line, &self.handlers);
    }

    fn exited(&self, code: i32, stderr_tail: String) {
        let tail = trim(&stderr_tail);
        self.wire.close((!tail.is_empty()).then(|| t!("Claude ended: {tail}", tail = text::slice_from(tail, -300))));
        self.handlers.exited(code, stderr_tail);
    }
}

fn unreadable_request(line: &str) -> Option<Value> {
    serde_json::from_str::<IgnoredAny>(line).ok()?;
    let head =
        re!(r#"^\s*\{"type":"control_request","request_id":"([^"\\]+)","request":\{"subtype":"([a-z_]+)"(?:,"callback_id":"([^"\\]+)")?"#).groups(line)?;
    let [_, id, subtype, callback_id] = head.as_slice() else { return None };
    let subtype = subtype.as_deref()?;
    let request = if subtype == "hook_callback" {
        json!({ "subtype": subtype, "callback_id": callback_id })
    } else {
        json!({ "subtype": format!("unreadable {subtype}") })
    };
    Some(json!({ "type": "control_request", "request_id": id, "request": request }))
}

impl ClaudeWire {
    pub fn new(transport: Rc<dyn AgentTransport>, handlers: Rc<dyn ClaudeWireHandlers>) -> Rc<Self> {
        Rc::new(ClaudeWire {
            transport,
            handlers: RefCell::new(Some(handlers)),
            waiting: RefCell::default(),
            incoming: RefCell::default(),
            counter: Cell::new(0),
            closed: RefCell::default(),
        })
    }

    pub fn is_running(&self) -> bool {
        self.transport.is_running()
    }

    pub fn start(self: &Rc<Self>) -> Result<Option<u32>> {
        let Some(handlers) = self.handlers.borrow_mut().take() else { jskit::bail!("The Claude wire is already started.") };
        self.transport.start(Rc::new(WireEvents { wire: self.clone(), handlers }))
    }

    pub fn send(&self, message: &Value) {
        self.transport.write(&json::stringify(message));
    }

    pub fn request(self: &Rc<Self>, request: Value, timeout_ms: u64) -> LocalFuture<Result<Value>> {
        let closed = self.closed.borrow().clone();
        if let Some(reason) = closed {
            return rt::ready(Err(AgentError::closed(reason)));
        }
        self.counter.set(self.counter.get() + 1);
        let id = format!("drivers_{}", self.counter.get());
        let answer = Deferred::new();
        let timer = (timeout_ms > 0).then(|| {
            let (wire, id, answer) = (Rc::downgrade(self), id.clone(), answer.clone());
            let subtype = request.get("subtype").map(json::display).unwrap_or_else(|| "undefined".to_owned());
            rt::set_timeout(timeout_ms, move || {
                if let Some(wire) = wire.upgrade() {
                    wire.waiting.borrow_mut().shift_remove(&id);
                }
                answer.resolve(Err(AgentError::new(AgentErrorCode::Timeout, t!("Claude didn't answer the {subtype} request.", subtype = subtype))));
            })
        });
        self.waiting.borrow_mut().insert(id.clone(), Waiting { answer: answer.clone(), timer });
        self.send(&json!({ "type": "control_request", "request_id": id, "request": request }));
        rt::boxed(async move { answer.wait().await })
    }

    pub fn close_input(&self) {
        self.transport.close_input();
    }

    pub fn signal(&self, signal: i32) {
        self.transport.signal(signal);
    }

    fn close(&self, reason: Option<String>) {
        if self.closed.borrow().is_some() {
            return;
        }
        let reason = reason.unwrap_or_else(|| t!("The Claude process ended."));
        *self.closed.borrow_mut() = Some(reason.clone());
        let waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        for Waiting { answer, timer } in waiting.into_values() {
            if let Some(timer) = timer {
                timer.clear();
            }
            answer.resolve(Err(AgentError::closed(reason.clone())));
        }
        let incoming = std::mem::take(&mut *self.incoming.borrow_mut());
        for controller in incoming.into_values() {
            controller.abort();
        }
    }

    fn receive(self: &Rc<Self>, line: &str, handlers: &Rc<dyn ClaudeWireHandlers>) {
        let Some(Value::Object(message)) = parse_json(line).or_else(|| unreadable_request(line)) else { return };
        match jstr(message.get("type")) {
            Some("control_response") => {
                let response = message.get("response");
                let Some(id) = jstr(jget(response, &["request_id"])) else { return };
                let Some(Waiting { answer, timer }) = self.waiting.borrow_mut().shift_remove(id) else { return };
                if let Some(timer) = timer {
                    timer.clear();
                }
                answer.resolve(if jstr(jget(response, &["subtype"])) == Some("error") {
                    let text = jstr(jget(response, &["error"])).map_or_else(|| t!("Claude rejected the request."), str::to_owned);
                    Err(AgentError::new(AgentErrorCode::Rejected, text))
                } else {
                    Ok(jget(response, &["response"]).filter(|value| !value.is_null()).cloned().unwrap_or_else(|| json!({})))
                });
            }
            Some("control_request") => {
                let (Some(id), Some(request)) = (jstr(message.get("request_id")), jobj(message.get("request"))) else { return };
                let id = id.to_owned();
                let controller = AbortController::new();
                let signal = controller.signal.clone();
                self.incoming.borrow_mut().insert(id.clone(), controller);
                let answer = rt::attempt(|| handlers.request(request.clone(), signal.clone())).unwrap_or_else(|panic| rt::ready(Err(panic)));
                let wire = self.clone();
                rt::spawn(async move {
                    let response = match rt::caught(answer).await.flatten() {
                        Ok(response) => json!({ "subtype": "success", "request_id": id, "response": response }),
                        Err(error) => json!({ "subtype": "error", "request_id": id, "error": error.message() }),
                    };
                    wire.incoming.borrow_mut().shift_remove(&id);
                    let closed = wire.closed.borrow().is_some();
                    if !signal.aborted() && !closed {
                        wire.send(&json!({ "type": "control_response", "response": response }));
                    }
                });
            }
            Some("control_cancel_request") => {
                let controller = jstr(message.get("request_id")).and_then(|id| self.incoming.borrow().get(id).cloned());
                if let Some(controller) = controller {
                    controller.abort();
                }
            }
            Some("keep_alive") => {}
            _ => handlers.message(&message),
        }
    }
}
