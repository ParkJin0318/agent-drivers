use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use agent_core::promise::run_now;
use agent_protocol::{jget, jint, jobj, jstr, jstring, parse_json, t};
use indexmap::IndexMap;
use jskit::json::stringify;
use jskit::rt::{self, Deferred, LocalFuture, Timer};
use jskit::{Result, num, text};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        JsonRpcError { code, message: message.into(), data: None }
    }
}

impl fmt::Display for JsonRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JsonRpcError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonRpcClosed {
    pub message: String,
}

impl JsonRpcClosed {
    pub fn new(message: Option<&str>) -> Self {
        JsonRpcClosed { message: message.map_or_else(|| t!("Lost the connection to the agent."), str::to_owned) }
    }
}

impl fmt::Display for JsonRpcClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JsonRpcClosed {}

pub type RequestHandler = Rc<dyn Fn(&str, Option<&Value>) -> LocalFuture<Result<Value>>>;
pub type NotificationHandler = Rc<dyn Fn(&str, Option<&Value>)>;

struct Waiter {
    settled: Deferred<Result<Value>>,
    timer: Option<Timer>,
}

pub struct JsonRpcConnection {
    write: Box<dyn Fn(&str)>,
    next_id: Cell<i64>,
    waiters: Rc<RefCell<IndexMap<i64, Waiter>>>,
    closed: Cell<bool>,
    request_handler: RefCell<Option<RequestHandler>>,
    notification_handler: RefCell<Option<NotificationHandler>>,
}

impl JsonRpcConnection {
    pub fn new(write: impl Fn(&str) + 'static) -> Rc<Self> {
        Rc::new(JsonRpcConnection {
            write: Box::new(write),
            next_id: Cell::new(1),
            waiters: Rc::default(),
            closed: Cell::new(false),
            request_handler: RefCell::new(None),
            notification_handler: RefCell::new(None),
        })
    }

    pub fn on_request(&self, handler: RequestHandler) {
        *self.request_handler.borrow_mut() = Some(handler);
    }

    pub fn on_notification(&self, handler: NotificationHandler) {
        *self.notification_handler.borrow_mut() = Some(handler);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    pub fn request(&self, method: &str, params: Value, timeout_ms: Option<u64>) -> LocalFuture<Result<Value>> {
        if self.closed.get() {
            return rt::ready(Err(JsonRpcClosed::new(None).into()));
        }
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let settled = Deferred::new();
        let timer = timeout_ms.map(|ms| {
            let (waiters, method) = (self.waiters.clone(), method.to_owned());
            rt::set_timeout(ms, move || {
                let late = waiters.borrow_mut().shift_remove(&id);
                if let Some(waiter) = late {
                    let seconds = num::round(ms as f64 / 1000.0);
                    let message = t!(
                        "The agent didn't answer {method} within {timeoutMs, plural, one {# second} other {# seconds}}.",
                        method = method,
                        timeoutMs = seconds
                    );
                    waiter.settled.resolve(Err(JsonRpcClosed::new(Some(&message)).into()));
                }
            })
        });
        self.waiters.borrow_mut().insert(id, Waiter { settled: settled.clone(), timer });
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        rt::boxed(settled.wait())
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    pub fn receive(self: &Rc<Self>, line: &str) {
        let Some(message) = parse_json(text::trim(line)).filter(Value::is_object) else { return };
        let method = jstr(jget(&message, &["method"]));
        let id = jget(&message, &["id"]).filter(|id| !id.is_null());
        let params = jget(&message, &["params"]);
        if let Some(method) = method {
            match id {
                Some(id) => self.answer(id.clone(), method, params),
                None => {
                    let handler = self.notification_handler.borrow().clone();
                    if let Some(handler) = handler {
                        handler(method, params);
                    }
                }
            }
            return;
        }
        let Some(waiter) = jint(id).and_then(|id| self.waiters.borrow_mut().shift_remove(&id)) else { return };
        if let Some(timer) = &waiter.timer {
            timer.clear();
        }
        let error = jget(&message, &["error"]);
        waiter.settled.resolve(if jobj(error).is_some() {
            Err(JsonRpcError {
                code: jint(jget(error, &["code"])).unwrap_or(-32603),
                message: jstring(jget(error, &["message"])).unwrap_or_else(|| t!("The request failed.")),
                data: jget(error, &["data"]).cloned(),
            }
            .into())
        } else {
            Ok(jget(&message, &["result"]).cloned().unwrap_or(Value::Null))
        });
    }

    pub fn close(&self, reason: Option<&str>) {
        if self.closed.replace(true) {
            return;
        }
        let waiters = std::mem::take(&mut *self.waiters.borrow_mut());
        for waiter in waiters.into_values() {
            if let Some(timer) = &waiter.timer {
                timer.clear();
            }
            waiter.settled.resolve(Err(JsonRpcClosed::new(reason).into()));
        }
    }

    fn answer(self: &Rc<Self>, id: Value, method: &str, params: Option<&Value>) {
        let handler = self.request_handler.borrow().clone();
        let Some(handler) = handler else {
            self.send(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("지원하지 않는 요청입니다: {method}") } }));
            return;
        };
        let answered = rt::attempt(|| handler(method, params)).unwrap_or_else(|panic| rt::ready(Err(panic)));
        let connection = self.clone();
        run_now(async move {
            connection.send(&match rt::caught(answered).await.flatten() {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(error) => {
                    let code = error.downcast_ref::<JsonRpcError>().map_or(-32603, |error| error.code);
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": error.message() } })
                }
            });
        });
    }

    fn send(&self, message: &Value) {
        if !self.closed.get() {
            (self.write)(&stringify(message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 받는_쪽이_패닉해도_요청에_오류로_답한다() {
        rt::run(async {
            let sent = Rc::new(RefCell::new(Vec::new()));
            let written = sent.clone();
            let connection = JsonRpcConnection::new(move |line| written.borrow_mut().push(line.to_owned()));
            connection.on_request(Rc::new(|method, _| {
                assert_ne!(method, "now", "곧바로 실패");
                rt::boxed(async {
                    rt::sleep(1).await;
                    panic!("나중에 실패")
                })
            }));
            for (id, method) in [(1, "now"), (2, "later")] {
                connection.receive(&stringify(&json!({ "jsonrpc": "2.0", "id": id, "method": method })));
                rt::sleep(10).await;
                let answer = parse_json(&sent.borrow_mut().pop().expect("답이 가야 한다")).unwrap();
                assert_eq!(jint(jget(&answer, &["id"])), Some(id));
                assert_eq!(jint(jget(&answer, &["error", "code"])), Some(-32603));
            }
        });
    }
}
