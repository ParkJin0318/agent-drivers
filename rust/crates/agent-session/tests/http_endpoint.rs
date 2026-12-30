mod support;

use std::rc::Rc;

use agent_core::{AgentMcpServer, ToolExtras, create_tool_server, tool, tool_text, tool_with};
use agent_session::testing::{CalledTool, McpAnswer, McpRequestOptions, call_http_tool, mcp_request};
use agent_session::{AnnouncedCheck, McpHttpEndpoints};
use httpkit::{HeaderMap, HeaderName, HeaderValue, Method};
use httpkit::{Request, Response};
use jskit::rt::{self, ready};
use jskit::{bail, value};
use serde_json::Value;
use support::{Seen, run};
use zodlite::Shape;

const BASE: &str = "http://agent-drivers-test.invalid";

struct Made {
    endpoints: Rc<McpHttpEndpoints>,
    registered: AgentMcpServer,
}

fn text_of(args: &Value) -> String {
    args["text"].as_str().unwrap().to_string()
}

fn with_text() -> Shape {
    Shape::from([("text".to_string(), zodlite::string())])
}

fn make(announced: Option<AnnouncedCheck>) -> Made {
    let endpoints = McpHttpEndpoints::new(|| Some(BASE.into()));
    let mut server = create_tool_server(
        "turn",
        vec![
            tool("echo", "글을 돌려준다", with_text(), |args: Value| async move { Ok(tool_text(text_of(&args))) }),
            tool("boom", "던진다", Shape::new(), |_: Value| async { bail!("터졌습니다") }),
            tool_with("slow", "오래 걸린다", with_text(), ToolExtras { long_running: true, ..Default::default() }, |args: Value| async move {
                rt::sleep(15).await;
                Ok(tool_text(format!("천천히 {}", text_of(&args))))
            }),
        ],
    );
    server.version = "3".into();
    server.instructions = Some("쓰는 법".into());
    let registered = endpoints.register("session-1", &[server], announced).remove(0);
    Made { endpoints, registered }
}

fn rpc(id: i64, method: &str, params: Value) -> Value {
    value!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

impl Made {
    async fn send(&self, method: Method, body: String) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        for header in &self.registered.headers {
            headers.insert(HeaderName::try_from(header.name.as_str()).unwrap(), HeaderValue::try_from(header.value.as_str()).unwrap());
        }
        self.endpoints.handle(Request::new(method, &self.registered.url, headers, body).unwrap()).await
    }

    async fn post(&self, body: Value) -> Response {
        self.send(Method::POST, body.to_string()).await
    }

    async fn rpc_at(&self, server: &AgentMcpServer, body: Value, token: Option<&str>) -> McpAnswer {
        mcp_request(server, &body, McpRequestOptions { token: token.map(String::from), endpoints: Some(self.endpoints.clone()) }).await.unwrap()
    }

    async fn rpc(&self, body: Value) -> McpAnswer {
        self.rpc_at(&self.registered, body, None).await
    }

    async fn call(&self, name: &str, args: Value) -> CalledTool {
        call_http_tool(Some(&self.registered), name, args, Some(self.endpoints.clone())).await.unwrap()
    }
}

fn answered(text: &str, is_error: bool) -> CalledTool {
    CalledTool { text: text.into(), is_error }
}

#[test]
fn 오래_걸릴_수_있다고_밝힌_도구의_호출은_sse_흐름으로_답한다_응답이_곧바로_열리고_답은_사건_하나로_간다() {
    run(async {
        let made = make(None);
        let response = made.post(rpc(7, "tools/call", value!({ "name": "slow", "arguments": { "text": "답" } }))).await;
        assert_eq!(response.header("content-type"), Some("text/event-stream"));
        let text = response.read_text().await.unwrap();
        assert!(text.starts_with(": open\n\n"));
        let answer = value!({ "jsonrpc": "2.0", "id": 7, "result": { "content": [{ "type": "text", "text": "천천히 답" }], "isError": false } });
        assert!(text.ends_with(&format!("event: message\ndata: {answer}\n\n")), "{text}");
        assert!(made.call("slow", value!({})).await.is_error);
        let echo = made.post(rpc(8, "tools/call", value!({ "name": "echo", "arguments": { "text": "안녕" } }))).await;
        assert!(echo.header("content-type").unwrap().contains("application/json"));
        let batch = made.post(value!([rpc(9, "tools/call", value!({ "name": "slow", "arguments": { "text": "묶음" } }))])).await;
        assert!(batch.header("content-type").unwrap().contains("application/json"));
    });
}

#[test]
fn 도구가_패닉하면_실패로_답하고_흐름을_닫는다() {
    run(async {
        let endpoints = McpHttpEndpoints::new(|| Some(BASE.into()));
        let crash = tool_with("crash", "패닉한다", Shape::new(), ToolExtras { long_running: true, ..Default::default() }, |_: Value| async {
            rt::sleep(1).await;
            panic!("무너졌습니다")
        });
        let registered = endpoints.register("session-1", &[create_tool_server("turn", vec![crash])], None).remove(0);
        for _ in 0..2 {
            let called = rt::within(1_000, call_http_tool(Some(&registered), "crash", value!({}), Some(endpoints.clone()))).await;
            assert_eq!(called.expect("답이 와야 한다").unwrap(), answered("무너졌습니다", true));
        }
    });
}

#[test]
fn 주소를_모르거나_서버가_없으면_싣지_않는다() {
    run(async {
        assert_eq!(McpHttpEndpoints::new(|| None).register("k", &[create_tool_server("turn", Vec::new())], None), []);
        assert_eq!(McpHttpEndpoints::new(|| Some(BASE.into())).register("k", &[], None), []);
    });
}

#[test]
fn 세션마다_그_세션의_길과_토큰_머리를_낸다() {
    run(async {
        let registered = make(None).registered;
        assert_eq!(registered.name, "turn");
        assert_eq!(registered.url, format!("{BASE}/mcp/session-1/turn"));
        assert_eq!(registered.headers.len(), 1);
        assert_eq!(registered.headers[0].name, "Authorization");
        let token = registered.headers[0].value.strip_prefix("Bearer ").unwrap();
        assert!(token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)), "{token}");
    });
}

#[test]
fn initialize_ping_tools_list_tools_call_알림은_답하지_않는다() {
    run(async {
        let made = make(None);
        assert!(!made.endpoints.reached("session-1", "turn"));
        let init = made.rpc(rpc(1, "initialize", value!({ "protocolVersion": "2025-03-26" }))).await;
        assert!(made.endpoints.reached("session-1", "turn"));
        assert!(!made.endpoints.reached("session-1", "linear"));
        assert!(!made.endpoints.reached("없는 세션", "turn"));
        assert_eq!(init.status, 200);
        assert_eq!(
            init.body,
            Some(value!({
                "jsonrpc": "2.0", "id": 1,
                "result": {
                    "protocolVersion": "2025-03-26", "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "turn", "version": "3" }, "instructions": "쓰는 법",
                },
            }))
        );
        assert_eq!(made.rpc(rpc(2, "ping", value!({}))).await.body, Some(value!({ "jsonrpc": "2.0", "id": 2, "result": {} })));
        let note = made.rpc(value!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        assert_eq!((note.status, note.body), (202, None));
        let listed = made.rpc(rpc(3, "tools/list", value!({}))).await.body.unwrap();
        let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["echo", "boom", "slow"]);
        assert_eq!(made.call("echo", value!({ "text": "안녕" })).await, answered("안녕", false));
        let batch = made.rpc(value!([rpc(4, "ping", value!({})), rpc(5, "ping", value!({}))])).await;
        assert_eq!(batch.body, Some(value!([{ "jsonrpc": "2.0", "id": 4, "result": {} }, { "jsonrpc": "2.0", "id": 5, "result": {} }])));
    });
}

#[test]
fn 도구의_실패는_오류_결과로_없는_도구_모르는_메서드는_json_rpc_오류로_답한다() {
    run(async {
        let made = make(None);
        assert_eq!(made.call("boom", value!({})).await, answered("터졌습니다", true));
        assert!(made.call("echo", value!({ "text": 3 })).await.is_error);
        assert_eq!(
            made.rpc(rpc(6, "tools/call", value!({ "name": "nope" }))).await.body,
            Some(value!({ "jsonrpc": "2.0", "id": 6, "error": { "code": -32602, "message": "없는 도구입니다: nope" } }))
        );
        assert_eq!(
            made.rpc(rpc(7, "resources/list", value!({}))).await.body,
            Some(value!({ "jsonrpc": "2.0", "id": 7, "error": { "code": -32601, "message": "지원하지 않는 메서드입니다: resources/list" } }))
        );
    });
}

#[test]
fn 다른_토큰은_401_없는_세션_서버는_404_json_이_아니면_파싱_오류() {
    run(async {
        let made = make(None);
        let ping = || rpc(1, "ping", value!({}));
        assert_eq!(made.rpc_at(&made.registered, ping(), Some("wrong")).await.status, 401);
        for path in ["session-2/turn", "session-1/other"] {
            let moved = AgentMcpServer { url: format!("{BASE}/mcp/{path}"), ..made.registered.clone() };
            assert_eq!(made.rpc_at(&moved, ping(), None).await.status, 404);
        }
        let broken: Value = serde_json::from_str(&made.send(Method::POST, "{".into()).await.read_text().await.unwrap()).unwrap();
        assert_eq!(broken, value!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "JSON 이 아닙니다." } }));
        assert_eq!(made.send(Method::GET, String::new()).await.status, 405);
        assert_eq!(made.send(Method::DELETE, String::new()).await.status, 200);
        made.endpoints.unregister("session-1");
        assert_eq!(made.rpc(ping()).await.status, 404);
    });
}

#[test]
fn 흐름에_나오지_않은_호출은_도구를_돌리지_않고_오류_결과로_답한다_흐름_검사는_나중에_이을_수_있다() {
    run(async {
        let seen = Seen::new();
        let names = seen.clone();
        let made = make(Some(Rc::new(move |name| {
            names.push(name.to_string());
            ready(false)
        })));
        assert_eq!(made.call("echo", value!({ "text": "x" })).await, answered("이 도구는 세션의 도구 호출로만 부를 수 있습니다.", true));
        assert_eq!(seen.all(), ["mcp__turn__echo"]);
        made.endpoints.bind_announced("session-1", Rc::new(|_| ready(true)));
        assert_eq!(made.call("echo", value!({ "text": "x" })).await, answered("x", false));
    });
}
