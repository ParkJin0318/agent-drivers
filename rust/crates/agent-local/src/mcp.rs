use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_core::{AgentMcpServer, app_name};
use agent_protocol::{JsonObject, ToolImage, jarr, jget, jobj, jstr, jstring, parse_json};
use futures::future::join_all;
use httpkit::{Fetch, FetchRequest, default_fetch};
use indexmap::IndexMap;
use jskit::rt::{self, AbortSignal, Deferred};
use jskit::{Error, Result, bail, json, text};
use serde_json::{Value, json as value};

use crate::tools::object;

#[derive(Clone, Debug, PartialEq)]
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub full_name: String,
    pub description: String,
    pub input_schema: JsonObject,
    pub always_load: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpCallResult {
    pub text: String,
    pub images: Vec<ToolImage>,
    pub failed: bool,
}

impl McpCallResult {
    fn failed(text: String) -> Self {
        McpCallResult { text, images: Vec::new(), failed: true }
    }
}

const PROTOCOL: &str = "2025-06-18";
const ALWAYS_LOAD_META: &str = "anthropic/alwaysLoad";
const LIST_TIMEOUT_MS: u64 = 10_000;
const CALL_TIMEOUT_MS: u64 = 10 * 60_000;

pub fn mcp_full_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

fn payload_of(content_type: Option<&str>, body: &str) -> Option<Value> {
    if content_type.is_some_and(|kind| kind.starts_with("text/event-stream")) {
        let lines = body.split('\n').rev().filter_map(|line| line.strip_prefix("data:"));
        return lines.filter_map(parse_json).find(|reply| jget(reply, &["result"]).is_some() || jget(reply, &["error"]).is_some());
    }
    parse_json(body)
}

struct McpServerClient {
    server: AgentMcpServer,
    fetcher: Fetch,
    session: RefCell<Option<String>>,
    counter: Cell<i64>,
    ready: RefCell<Option<Deferred<Result<()>>>>,
}

impl McpServerClient {
    async fn post(&self, body: Value, signal: &AbortSignal) -> Result<Option<Value>> {
        let mut request = FetchRequest::post(&self.server.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(json::stringify(&body))
            .signal(signal.clone());
        for header in &self.server.headers {
            request = request.header(header.name.as_str(), &header.value);
        }
        if let Some(session) = &*self.session.borrow() {
            request = request.header("mcp-session-id", session);
        }
        let response = (self.fetcher)(request).await?;
        if let Some(session) = response.header("mcp-session-id").filter(|session| !session.is_empty()) {
            self.session.replace(Some(session.to_owned()));
        }
        let reply = response.text().await?;
        if !response.ok() {
            bail!("MCP {}: HTTP {} {}", self.server.name, response.status, text::slice(&reply, 0, 200));
        }
        Ok(payload_of(response.header("content-type"), &reply))
    }

    async fn request(&self, method: &str, params: Value, signal: &AbortSignal) -> Result<Option<Value>> {
        self.counter.set(self.counter.get() + 1);
        let reply = self.post(value!({ "jsonrpc": "2.0", "id": self.counter.get(), "method": method, "params": params }), signal).await?;
        if let Some(error) = jget(&reply, &["error"]).filter(|error| !error.is_null()) {
            return Err(Error::msg(jstring(jget(error, &["message"])).unwrap_or_else(|| json::stringify(error))));
        }
        Ok(jget(&reply, &["result"]).cloned())
    }

    async fn introduce(&self, signal: &AbortSignal) -> Result<()> {
        let client = value!({ "name": format!("{}-local", app_name()), "version": "1.0.0" });
        self.request("initialize", value!({ "protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": client }), signal).await?;
        let _ = self.post(value!({ "jsonrpc": "2.0", "method": "notifications/initialized" }), signal).await;
        Ok(())
    }

    async fn initialize(self: &Rc<Self>, signal: &AbortSignal) -> Result<()> {
        let started = self.ready.borrow().clone();
        let ready = started.unwrap_or_else(|| {
            let (own, signal) = (self.clone(), signal.clone());
            let ready = rt::start(async move {
                let outcome = rt::caught(own.introduce(&signal)).await.flatten();
                if outcome.is_err() {
                    own.ready.take();
                }
                outcome
            });
            self.ready.replace(Some(ready.clone()));
            ready
        });
        ready.wait().await
    }

    async fn tools(self: &Rc<Self>) -> Result<Vec<McpTool>> {
        let signal = AbortSignal::timeout(LIST_TIMEOUT_MS);
        self.initialize(&signal).await?;
        let result = self.request("tools/list", value!({}), &signal).await?;
        let entries = jarr(jget(&result, &["tools"])).into_iter().flatten();
        Ok(entries.filter_map(|entry| self.tool_of(entry)).collect())
    }

    fn tool_of(&self, entry: &Value) -> Option<McpTool> {
        let name = jstring(jget(entry, &["name"])).filter(|name| !name.is_empty())?;
        Some(McpTool {
            server: self.server.name.clone(),
            full_name: mcp_full_name(&self.server.name, &name),
            name,
            description: jstring(jget(entry, &["description"])).unwrap_or_default(),
            input_schema: jobj(jget(entry, &["inputSchema"])).cloned().unwrap_or_else(|| object(value!({ "type": "object", "properties": {} }))),
            always_load: jget(entry, &["_meta", ALWAYS_LOAD_META]) == Some(&Value::Bool(true)),
        })
    }

    async fn call(self: &Rc<Self>, name: &str, arguments: JsonObject, signal: &AbortSignal) -> Result<McpCallResult> {
        let limited = AbortSignal::any([signal.clone(), AbortSignal::timeout(CALL_TIMEOUT_MS)]);
        self.initialize(&limited).await?;
        let result = self.request("tools/call", value!({ "name": name, "arguments": arguments }), &limited).await?;
        let mut texts: Vec<String> = Vec::new();
        let mut images = Vec::new();
        for part in jarr(jget(&result, &["content"])).into_iter().flatten() {
            match jstr(jget(part, &["type"])) {
                Some("text") => texts.push(jstring(jget(part, &["text"])).unwrap_or_default()),
                Some("image") => {
                    if let (Some(data), Some(media_type)) = (jstring(jget(part, &["data"])), jstring(jget(part, &["mimeType"]))) {
                        images.push(ToolImage { media_type, data });
                    }
                    texts.push("[이미지]".to_owned());
                }
                Some("resource") => texts.push(jstring(jget(part, &["resource", "text"])).unwrap_or_else(|| "[리소스]".to_owned())),
                _ => {}
            }
        }
        if let Some(structured) = jget(&result, &["structuredContent"]).filter(|_| texts.is_empty()) {
            texts.push(json::stringify(structured));
        }
        Ok(McpCallResult { text: texts.join("\n"), images, failed: jget(&result, &["isError"]) == Some(&Value::Bool(true)) })
    }
}

pub struct McpTools {
    clients: IndexMap<String, Rc<McpServerClient>>,
    listed: RefCell<Rc<Vec<McpTool>>>,
    loading: RefCell<Option<Deferred<Rc<Vec<McpTool>>>>>,
}

impl McpTools {
    pub fn new(servers: &[AgentMcpServer], fetcher: Option<Fetch>) -> Rc<Self> {
        let fetcher = fetcher.unwrap_or_else(default_fetch);
        let client = |server: &AgentMcpServer| McpServerClient {
            server: server.clone(),
            fetcher: fetcher.clone(),
            session: RefCell::default(),
            counter: Cell::default(),
            ready: RefCell::default(),
        };
        Rc::new(McpTools {
            clients: servers.iter().map(|server| (server.name.clone(), Rc::new(client(server)))).collect(),
            listed: RefCell::default(),
            loading: RefCell::default(),
        })
    }

    pub fn tools(&self) -> Rc<Vec<McpTool>> {
        self.listed.borrow().clone()
    }

    pub fn load(self: &Rc<Self>) -> Deferred<Rc<Vec<McpTool>>> {
        if let Some(loading) = &*self.loading.borrow() {
            return loading.clone();
        }
        let own = self.clone();
        let loading = rt::start(async move {
            let lists = join_all(own.clients.values().map(McpServerClient::tools)).await;
            let listed: Rc<Vec<McpTool>> = Rc::new(lists.into_iter().flatten().flatten().collect());
            own.listed.replace(listed.clone());
            listed
        });
        self.loading.replace(Some(loading.clone()));
        loading
    }

    pub fn find(&self, full_name: &str) -> Option<McpTool> {
        self.listed.borrow().iter().find(|tool| tool.full_name == full_name).cloned()
    }

    pub async fn call(&self, tool: &McpTool, arguments: JsonObject, signal: &AbortSignal) -> McpCallResult {
        let Some(client) = self.clients.get(&tool.server) else {
            return McpCallResult::failed(format!("MCP 서버 {} 가 이 세션에 없습니다.", tool.server));
        };
        client.call(&tool.name, arguments, signal).await.unwrap_or_else(|error| McpCallResult::failed(error.message()))
    }
}
