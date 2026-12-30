use std::rc::Rc;

use agent_core::AgentMcpServer;
use agent_protocol::{jarr, jbool, jget, jstr};
use httpkit::{HeaderMap, HeaderName, HeaderValue, Method, Request};
use jskit::{Result, Value, bail, err, json, value};

use super::CalledTool;
use crate::McpHttpEndpoints;

pub const TEST_MCP_BASE: &str = "http://agent-drivers-test.invalid";

#[derive(Clone, Default)]
pub struct McpRequestOptions {
    pub token: Option<String>,
    pub endpoints: Option<Rc<McpHttpEndpoints>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpAnswer {
    pub status: u16,
    pub body: Option<Value>,
}

pub async fn mcp_request(server: &AgentMcpServer, body: &Value, options: McpRequestOptions) -> Result<McpAnswer> {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    for header in &server.headers {
        headers.insert(HeaderName::try_from(header.name.as_str())?, HeaderValue::try_from(header.value.as_str())?);
    }
    if let Some(token) = options.token {
        headers.insert("authorization", HeaderValue::try_from(format!("Bearer {token}"))?);
    }
    let endpoints = options.endpoints.unwrap_or_else(McpHttpEndpoints::shared);
    let response = endpoints.handle(Request::new(Method::POST, &server.url, headers, json::stringify(body))?).await;
    let status = response.status;
    let streamed = response.header("content-type").is_some_and(|kind| kind.starts_with("text/event-stream"));
    let text = response.read_text().await?;
    let payload = if streamed { text.split('\n').filter_map(|line| line.strip_prefix("data: ")).next_back().unwrap_or_default().to_string() } else { text };
    let body = if payload.is_empty() { None } else { Some(json::parse(&payload).unwrap_or(Value::String(payload))) };
    Ok(McpAnswer { status, body })
}

pub async fn call_http_tool(server: Option<&AgentMcpServer>, name: &str, args: Value, endpoints: Option<Rc<McpHttpEndpoints>>) -> Result<CalledTool> {
    let server = server.ok_or_else(|| err!("세션에 MCP 서버가 실리지 않았습니다"))?;
    let call = value!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
    let body = mcp_request(server, &call, McpRequestOptions { token: None, endpoints }).await?.body;
    let Some(result) = jget(body.as_ref(), &["result"]) else {
        bail!("도구 호출이 오류로 끝났습니다: {}", body.as_ref().map_or_else(|| "undefined".into(), json::stringify));
    };
    let first = jarr(jget(Some(result), &["content"])).and_then(|content| content.first());
    Ok(CalledTool { text: jstr(jget(first, &["text"])).unwrap_or_default().to_string(), is_error: jbool(jget(Some(result), &["isError"])) == Some(true) })
}
