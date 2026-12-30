use std::cell::RefCell;
use std::rc::Rc;

use agent_core::{AppTool, AppToolServer, ToolContent, ToolExtras, create_tool_server, tool_listing, tool_text, tool_with};
use jskit::rt;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Echo {
    text: String,
    count: Option<usize>,
}

fn echo() -> (AppTool, Rc<RefCell<Vec<Echo>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let kept = calls.clone();
    let shape = zodlite::shape! { "text": zodlite::string(), "count": zodlite::number().int().min(1.0).optional() };
    let extras = ToolExtras { always_load: true, ..Default::default() };
    let echo = tool_with("echo", "글을 돌려준다", shape, extras, move |args: Echo| {
        kept.borrow_mut().push(args.clone());
        async move { Ok(tool_text(args.text.repeat(args.count.unwrap_or(1)))) }
    });
    (echo, calls)
}

fn first_text(content: &[ToolContent]) -> &str {
    match &content[0] {
        ToolContent::Text { text } => text,
        ToolContent::Image { .. } => panic!("글이 아니다"),
    }
}

#[test]
fn 광고_스키마는_모양의_json_schema_다_schema_는_싣지_않는다() {
    let (echo, _) = echo();
    let schema = Value::Object(echo.input_schema.clone());
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["text"]["type"], "string");
    assert_eq!(schema["properties"]["count"]["type"], "integer");
    assert_eq!(schema["properties"]["count"]["minimum"], 1);
    assert_eq!(schema["required"], json!(["text"]));
    assert!(schema.get("$schema").is_none());
    assert_eq!(
        tool_listing(&echo),
        json!({ "name": "echo", "description": "글을 돌려준다", "inputSchema": schema, "_meta": { "anthropic/alwaysLoad": true } })
    );
}

#[test]
fn 맞는_입력은_핸들러가_받는다() {
    rt::run(async {
        let (echo, calls) = echo();
        let answer = echo.call(json!({ "text": "가", "count": 2 })).await.unwrap();
        assert_eq!(serde_json::to_value(answer).unwrap(), json!({ "content": [{ "type": "text", "text": "가가" }], "isError": false }));
        assert_eq!(calls.borrow().last(), Some(&Echo { text: "가".to_owned(), count: Some(2) }));
    });
}

#[test]
fn 틀린_입력은_칸마다_고칠_말을_오류_글로_돌려주고_핸들러에_닿지_않는다() {
    rt::run(async {
        let (echo, calls) = echo();
        let wrong = echo.call(json!({ "count": 0 })).await.unwrap();
        assert_eq!(wrong.is_error, Some(true));
        let text = first_text(&wrong.content);
        assert!(text.starts_with("입력이 스키마와 맞지 않습니다 — "), "{text}");
        assert!(text.contains("text: ") && text.contains("count: "), "{text}");
        assert_eq!(echo.call(Value::Null).await.unwrap().is_error, Some(true));
        let not_object = echo.call(json!("글")).await.unwrap();
        assert!(first_text(&not_object.content).contains("(인자)"));
        assert!(calls.borrow().is_empty());
    });
}

#[test]
fn 이름_판_안내_도구를_싣는다_판이_없으면_1_0_0() {
    let server = AppToolServer { instructions: Some("쓰는 법".to_owned()), ..create_tool_server("turn", Vec::new()) };
    assert_eq!((server.name.as_str(), server.version.as_str(), server.instructions.as_deref(), server.tools.len()), ("turn", "1.0.0", Some("쓰는 법"), 0));
    let server = AppToolServer { version: "2".to_owned(), ..create_tool_server("x", Vec::new()) };
    assert_eq!((server.name.as_str(), server.version.as_str(), server.instructions.as_deref(), server.tools.len()), ("x", "2", None, 0));
}
