use std::cell::Cell;
use std::rc::Rc;

use agent_core::{AgentTransport, AgentTransportEvents, ListedSession, app_name};
use agent_protocol::{jarr, jbool, jget, jobj, jstr, jstring, t};
use jskit::regex::RegexExt;
use jskit::rt::{self, LocalFuture};
use jskit::{Error, Result, re, text};
use serde_json::{Value, json};

use crate::json_rpc::{JsonRpcConnection, JsonRpcError};

pub const STDIO_PROTOCOL_VERSION: i64 = 1;

pub fn client_capabilities() -> Value {
    json!({ "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false, "elicitation": { "form": {} } })
}

pub trait AgyStdioHandlers {
    fn update(&self, update: Option<&Value>, session_id: Option<&str>);
    fn permission(&self, params: Option<&Value>) -> LocalFuture<Result<Value>>;
    fn elicitation(&self, params: Option<&Value>) -> LocalFuture<Result<Value>>;
    fn exited(&self, code: i32, stderr_tail: &str);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgyStdioInitialize {
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub load_session: bool,
    pub resume: bool,
    pub images: bool,
    pub auth_methods: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgyStdioPromptResult {
    pub stop_reason: String,
    pub usage: Option<Value>,
}

pub const AUTH_REQUIRED: i64 = -32000;

struct TransportEvents {
    connection: Rc<JsonRpcConnection>,
    handlers: Rc<dyn AgyStdioHandlers>,
}

impl AgentTransportEvents for TransportEvents {
    fn line(&self, line: &str) {
        self.connection.receive(line);
    }

    fn exited(&self, code: i32, stderr_tail: String) {
        let tail = text::trim(&stderr_tail);
        let reason = (!tail.is_empty()).then(|| t!("The agent ended: {stderrTail}", stderrTail = text::slice_from(tail, -300)));
        self.connection.close(reason.as_deref());
        self.handlers.exited(code, &stderr_tail);
    }
}

pub struct AgyStdioClient {
    transport: Rc<dyn AgentTransport>,
    handlers: Rc<dyn AgyStdioHandlers>,
    capabilities: Value,
    connection: Rc<JsonRpcConnection>,
    pid: Cell<Option<u32>>,
}

impl AgyStdioClient {
    pub fn new(transport: Rc<dyn AgentTransport>, handlers: Rc<dyn AgyStdioHandlers>, capabilities: Option<Value>) -> Rc<Self> {
        let connection = {
            let transport = transport.clone();
            JsonRpcConnection::new(move |line| transport.write(line))
        };
        let own = handlers.clone();
        connection.on_notification(Rc::new(move |method, params| {
            if method == "session/update" {
                own.update(jget(params, &["update"]), jstr(jget(params, &["sessionId"])));
            }
        }));
        let own = handlers.clone();
        connection.on_request(Rc::new(move |method, params| match method {
            "session/request_permission" => own.permission(params),
            "elicitation/create" => own.elicitation(params),
            _ => rt::ready(Err(JsonRpcError::new(-32601, format!("이 앱은 {method} 를 받지 않습니다.")).into())),
        }));
        Rc::new(AgyStdioClient { transport, handlers, capabilities: capabilities.unwrap_or_else(client_capabilities), connection, pid: Cell::new(None) })
    }

    pub fn process_id(&self) -> Option<u32> {
        self.pid.get()
    }

    pub fn is_running(&self) -> bool {
        self.transport.is_running()
    }

    pub fn start(&self) -> Result<Option<u32>> {
        let events = TransportEvents { connection: self.connection.clone(), handlers: self.handlers.clone() };
        self.pid.set(self.transport.start(Rc::new(events))?);
        Ok(self.pid.get())
    }

    pub fn initialize(&self) -> LocalFuture<Result<AgyStdioInitialize>> {
        let params = json!({
            "protocolVersion": STDIO_PROTOCOL_VERSION,
            "clientCapabilities": self.capabilities,
            "clientInfo": { "name": app_name(), "version": "1" },
        });
        let answered = self.connection.request("initialize", params, Some(60_000));
        rt::boxed(async move {
            let result = answered.await?;
            let capabilities = jget(&result, &["agentCapabilities"]);
            Ok(AgyStdioInitialize {
                agent_name: jstring(jget(&result, &["agentInfo", "name"])),
                agent_version: jstring(jget(&result, &["agentInfo", "version"])),
                load_session: jbool(jget(capabilities, &["loadSession"])) == Some(true),
                resume: jobj(jget(capabilities, &["sessionCapabilities", "resume"])).is_some(),
                images: jbool(jget(capabilities, &["promptCapabilities", "image"])) == Some(true),
                auth_methods: jarr(jget(&result, &["authMethods"])).into_iter().flatten().filter_map(|method| jstring(jget(method, &["id"]))).collect(),
            })
        })
    }

    pub fn new_session(&self, params: Value) -> LocalFuture<Result<Value>> {
        self.connection.request("session/new", params, Some(120_000))
    }

    pub fn load_session(&self, params: Value, timeout_ms: Option<u64>) -> LocalFuture<Result<Value>> {
        self.connection.request("session/load", params, Some(timeout_ms.unwrap_or(180_000)))
    }

    pub fn resume_session(&self, params: Value) -> LocalFuture<Result<Value>> {
        self.connection.request("session/resume", params, Some(120_000))
    }

    pub fn prompt(&self, session_id: &str, prompt: Vec<Value>) -> LocalFuture<Result<AgyStdioPromptResult>> {
        let answered = self.connection.request("session/prompt", json!({ "sessionId": session_id, "prompt": prompt }), None);
        rt::boxed(async move {
            let result = answered.await?;
            Ok(AgyStdioPromptResult {
                stop_reason: jstring(jget(&result, &["stopReason"])).unwrap_or_else(|| "end_turn".to_owned()),
                usage: jget(&result, &["usage"]).cloned(),
            })
        })
    }

    pub fn cancel(&self, session_id: &str) {
        self.connection.notify("session/cancel", json!({ "sessionId": session_id }));
    }

    pub fn set_mode(&self, session_id: &str, mode_id: &str) -> LocalFuture<Result<Value>> {
        self.connection.request("session/set_mode", json!({ "sessionId": session_id, "modeId": mode_id }), Some(30_000))
    }

    pub fn set_config_option(&self, session_id: &str, config_id: &str, value: &str) -> LocalFuture<Result<Value>> {
        self.connection.request("session/set_config_option", json!({ "sessionId": session_id, "configId": config_id, "value": value }), Some(30_000))
    }

    pub fn list_sessions(&self, cwd: &str) -> LocalFuture<Result<Vec<ListedSession>>> {
        let answered = self.connection.request("session/list", json!({ "cwd": cwd }), Some(30_000));
        rt::boxed(async move {
            let result = answered.await?;
            Ok(jarr(jget(&result, &["sessions"]))
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    Some(ListedSession {
                        session_id: jstring(jget(entry, &["sessionId"]))?,
                        title: jstring(jget(entry, &["title"])),
                        updated_at: jstring(jget(entry, &["updatedAt"])),
                        cwd: jstring(jget(entry, &["cwd"])),
                    })
                })
                .collect())
        })
    }

    pub fn close_session(&self, session_id: &str) -> LocalFuture<()> {
        let answered = self.connection.request("session/close", json!({ "sessionId": session_id }), Some(10_000));
        rt::boxed(async move {
            let _ = answered.await;
        })
    }

    pub fn close_input(&self) {
        self.transport.close_input();
    }

    pub fn signal(&self, signal: i32) {
        self.transport.signal(signal);
    }
}

pub fn stdio_error_text(error: &Error) -> String {
    let message = error.message();
    let data = error.downcast_ref::<JsonRpcError>().and_then(|error| error.data.as_ref());
    match jstr(jget(data, &["details"])).or_else(|| jstr(data)) {
        Some(detail) if !detail.is_empty() && !message.contains(detail) => format!("{message} ({detail})"),
        _ => message,
    }
}

pub fn is_auth_required(error: &Error) -> bool {
    error.downcast_ref::<JsonRpcError>().is_some_and(|error| error.code == AUTH_REQUIRED || re!("(?i)auth").test(&error.message))
}
