use std::cell::RefCell;
use std::rc::Rc;

use agent_core::{AgentMcpServer, AppTool, AppToolServer, McpHeader, tool_listing};
use agent_protocol::{jget, jobj, jstr};
use httpkit::{BodySender, Method, Request, Response, body_channel};
use indexmap::{IndexMap, IndexSet};
use jskit::rt::{self, LocalFuture};
use jskit::{Value, json, value};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

pub const MCP_PATH: &str = "/mcp/";

const LATEST_PROTOCOL: &str = "2025-06-18";
const SSE_BEAT_MS: u64 = 5_000;
const COMPONENT: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');

pub type AnnouncedCheck = Rc<dyn Fn(&str) -> LocalFuture<bool>>;
pub type EndpointBase = Rc<dyn Fn() -> Option<String>>;

struct Registration {
    token: String,
    servers: IndexMap<String, AppToolServer>,
    reached: RefCell<IndexSet<String>>,
    announced: RefCell<Option<AnnouncedCheck>>,
}

pub struct McpHttpEndpoints {
    base: RefCell<EndpointBase>,
    sessions: RefCell<IndexMap<String, Rc<Registration>>>,
}

thread_local! {
    static SHARED: Rc<McpHttpEndpoints> = McpHttpEndpoints::new(|| None);
}

fn encoded(component: &str) -> String {
    utf8_percent_encode(component, COMPONENT).to_string()
}

fn decoded(component: &str) -> Option<String> {
    percent_decode_str(component).decode_utf8().ok().map(String::from)
}

fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

impl McpHttpEndpoints {
    pub fn new(base: impl Fn() -> Option<String> + 'static) -> Rc<Self> {
        Rc::new(McpHttpEndpoints { base: RefCell::new(Rc::new(base)), sessions: RefCell::default() })
    }

    pub fn shared() -> Rc<Self> {
        SHARED.with(Rc::clone)
    }

    pub fn configure(&self, base: impl Fn() -> Option<String> + 'static) {
        self.base.replace(Rc::new(base));
    }

    pub fn register(&self, key: &str, servers: &[AppToolServer], announced: Option<AnnouncedCheck>) -> Vec<AgentMcpServer> {
        let base = self.base.borrow().clone();
        let Some(base) = base().filter(|_| !servers.is_empty()) else { return Vec::new() };
        let token = new_token();
        let registration = Registration {
            token: token.clone(),
            servers: servers.iter().map(|server| (server.name.clone(), server.clone())).collect(),
            reached: RefCell::default(),
            announced: RefCell::new(announced),
        };
        self.sessions.borrow_mut().insert(key.to_owned(), Rc::new(registration));
        let named = servers.iter().map(|server| AgentMcpServer {
            name: server.name.clone(),
            url: format!("{base}{MCP_PATH}{}/{}", encoded(key), encoded(&server.name)),
            headers: vec![McpHeader { name: "Authorization".to_owned(), value: format!("Bearer {token}") }],
        });
        named.collect()
    }

    fn registration(&self, key: &str) -> Option<Rc<Registration>> {
        self.sessions.borrow().get(key).cloned()
    }

    pub fn bind_announced(&self, key: &str, announced: AnnouncedCheck) {
        if let Some(registration) = self.registration(key) {
            registration.announced.replace(Some(announced));
        }
    }

    pub fn unregister(&self, key: &str) {
        self.sessions.borrow_mut().shift_remove(key);
    }

    pub fn reached(&self, key: &str, server_name: &str) -> bool {
        self.registration(key).is_some_and(|registration| registration.reached.borrow().contains(server_name))
    }

    fn target(&self, path: &str) -> Option<(AppToolServer, Rc<Registration>)> {
        let mut parts = path.get(MCP_PATH.len()..)?.split('/').map(decoded);
        let registration = self.registration(&parts.next()??)?;
        let server = registration.servers.get(&parts.next()??)?.clone();
        Some((server, registration))
    }

    pub async fn handle(&self, request: Request) -> Response {
        let Some((server, registration)) = self.target(request.path()) else { return Response::text(404, "no such server") };
        if request.header("authorization") != Some(format!("Bearer {}", registration.token).as_str()) {
            return Response::text(401, "unauthorized");
        }
        if request.method == Method::DELETE {
            return Response::empty(200);
        }
        if request.method != Method::POST {
            return Response::text(405, "method not allowed").with("allow", "POST, DELETE");
        }
        let Ok(body) = request.json().await else {
            return json_response(&value!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "JSON 이 아닙니다." } }));
        };
        let Value::Array(messages) = body else {
            if is_long_call(&server, &body) {
                return stream(server, registration, body);
            }
            return match answer(&server, &registration, &body).await {
                Some(reply) => json_response(&reply),
                None => Response::empty(202),
            };
        };
        let mut replies = Vec::new();
        for message in &messages {
            replies.extend(answer(&server, &registration, message).await);
        }
        if replies.is_empty() { Response::empty(202) } else { json_response(&Value::Array(replies)) }
    }
}

fn json_response(value: &Value) -> Response {
    Response::json(200, value).with("content-type", "application/json")
}

fn called_tool<'a>(server: &'a AppToolServer, message: &Value) -> Option<&'a AppTool> {
    let name = jstr(jget(message, &["params", "name"]))?;
    server.tools.iter().find(|tool| tool.name == name)
}

fn is_long_call(server: &AppToolServer, message: &Value) -> bool {
    jstr(jget(message, &["method"])) == Some("tools/call")
        && jget(message, &["id"]).is_some()
        && called_tool(server, message).is_some_and(|tool| tool.long_running)
}

fn stream(server: AppToolServer, registration: Rc<Registration>, message: Value) -> Response {
    let (sender, body) = body_channel();
    sender.send(": open\n\n");
    let beat = {
        let sender = sender.clone();
        rt::set_interval(SSE_BEAT_MS, move || {
            sender.send(": keep-alive\n\n");
        })
    };
    let quiet = beat.clone();
    sender.cancelled().on_abort(move || quiet.clear());
    rt::spawn(async move {
        let reply = answer(&server, &registration, &message).await;
        beat.clear();
        finish_stream(&sender, reply);
    });
    Response::stream(200, body).with("content-type", "text/event-stream").with("cache-control", "no-cache")
}

fn finish_stream(sender: &BodySender, reply: Option<Value>) {
    if let Some(reply) = reply {
        sender.send(format!("event: message\ndata: {}\n\n", json::stringify(&reply)));
    }
    sender.close();
}

fn tool_failure(text: &str) -> Value {
    value!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

async fn answer(server: &AppToolServer, registration: &Registration, message: &Value) -> Option<Value> {
    let method = jstr(jget(message, &["method"]))?;
    let id = jget(message, &["id"]).filter(|id| !id.is_null())?;
    let reply = |result: Value| Some(value!({ "jsonrpc": "2.0", "id": id, "result": result }));
    let fail = |code: i64, text: String| Some(value!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": text } }));
    match method {
        "initialize" => {
            registration.reached.borrow_mut().insert(server.name.clone());
            let mut result = value!({
                "protocolVersion": jstr(jget(message, &["params", "protocolVersion"])).unwrap_or(LATEST_PROTOCOL),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": server.name, "version": server.version },
            });
            if let Some(instructions) = &server.instructions {
                result["instructions"] = value!(instructions);
            }
            reply(result)
        }
        "ping" => reply(value!({})),
        "tools/list" => reply(value!({ "tools": server.tools.iter().map(tool_listing).collect::<Vec<_>>() })),
        "tools/call" => {
            let Some(tool) = called_tool(server, message) else {
                return fail(-32602, format!("없는 도구입니다: {}", jstr(jget(message, &["params", "name"])).unwrap_or_default()));
            };
            let announced = registration.announced.borrow().clone();
            if let Some(announced) = announced
                && !announced(&format!("mcp__{}__{}", server.name, tool.name)).await
            {
                return reply(tool_failure("이 도구는 세션의 도구 호출로만 부를 수 있습니다."));
            }
            let args = jobj(jget(message, &["params", "arguments"])).cloned().unwrap_or_default();
            match rt::caught(async { tool.call(Value::Object(args)).await }).await.flatten() {
                Ok(result) => reply(json::to_value(result)),
                Err(error) => reply(tool_failure(&error.message())),
            }
        }
        _ => fail(-32601, format!("지원하지 않는 메서드입니다: {method}")),
    }
}
