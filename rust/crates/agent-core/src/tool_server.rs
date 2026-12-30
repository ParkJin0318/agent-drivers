use std::rc::Rc;

use agent_protocol::JsonObject;
use jskit::rt::{LocalFuture, boxed, ready};
use jskit::{Result, json};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json as value};
use zodlite::{Schema, Shape};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ToolContent {
    Text { text: String },
    Image { data: String, mime_type: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub content: Vec<ToolContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl ToolResult {
    pub fn failed(&self) -> bool {
        self.is_error == Some(true)
    }
}

pub fn tool_text(value: impl Into<String>) -> ToolResult {
    ToolResult { content: vec![ToolContent::Text { text: value.into() }], is_error: Some(false) }
}

pub fn tool_error(value: impl Into<String>) -> ToolResult {
    ToolResult { content: vec![ToolContent::Text { text: value.into() }], is_error: Some(true) }
}

pub type ToolCall = Rc<dyn Fn(Value) -> LocalFuture<Result<ToolResult>>>;

#[derive(Clone)]
pub struct AppTool {
    pub name: String,
    pub description: String,
    pub input_schema: JsonObject,
    pub always_load: bool,
    pub long_running: bool,
    pub annotations: Option<JsonObject>,
    pub call: ToolCall,
}

impl AppTool {
    pub fn call(&self, args: Value) -> LocalFuture<Result<ToolResult>> {
        (self.call)(args)
    }
}

#[derive(Clone)]
pub struct AppToolServer {
    pub name: String,
    pub version: String,
    pub instructions: Option<String>,
    pub tools: Vec<AppTool>,
}

#[derive(Clone, Debug, Default)]
pub struct ToolExtras {
    pub always_load: bool,
    pub long_running: bool,
    pub annotations: Option<JsonObject>,
}

pub fn tool_with<Args, Done>(
    name: impl Into<String>,
    description: impl Into<String>,
    shape: Shape,
    extras: ToolExtras,
    handler: impl Fn(Args) -> Done + 'static,
) -> AppTool
where
    Args: DeserializeOwned + 'static,
    Done: Future<Output = Result<ToolResult>> + 'static,
{
    let schema = zodlite::object(shape);
    let input_schema = schema.json_schema();
    let call = move |args: Value| -> LocalFuture<Result<ToolResult>> {
        let args = if args.is_null() { Value::Object(JsonObject::new()) } else { args };
        match schema.decode::<Args>(&args) {
            Ok(args) => boxed(handler(args)),
            Err(error) => {
                let issues: Vec<String> = error
                    .issues
                    .iter()
                    .map(|issue| {
                        let at = issue.at();
                        format!("{}: {}", if at.is_empty() { "(인자)" } else { &at }, issue.message)
                    })
                    .collect();
                ready(Ok(tool_error(format!("입력이 스키마와 맞지 않습니다 — {}", issues.join("; ")))))
            }
        }
    };
    AppTool {
        name: name.into(),
        description: description.into(),
        input_schema,
        always_load: extras.always_load,
        long_running: extras.long_running,
        annotations: extras.annotations,
        call: Rc::new(call),
    }
}

pub fn tool<Args, Done>(name: impl Into<String>, description: impl Into<String>, shape: Shape, handler: impl Fn(Args) -> Done + 'static) -> AppTool
where
    Args: DeserializeOwned + 'static,
    Done: Future<Output = Result<ToolResult>> + 'static,
{
    tool_with(name, description, shape, ToolExtras::default(), handler)
}

pub fn create_tool_server(name: impl Into<String>, tools: Vec<AppTool>) -> AppToolServer {
    AppToolServer { name: name.into(), version: "1.0.0".to_owned(), instructions: None, tools }
}

pub fn tool_listing(tool: &AppTool) -> Value {
    let mut listing = value!({ "name": tool.name, "description": tool.description, "inputSchema": tool.input_schema });
    if let Some(annotations) = &tool.annotations {
        listing["annotations"] = Value::Object(annotations.clone());
    }
    if tool.always_load {
        listing["_meta"] = value!({ "anthropic/alwaysLoad": true });
    }
    listing
}

pub fn advertised_shape(input_schema: &str) -> Option<Shape> {
    let schema = json::parse(input_schema)?;
    let properties = schema.get("properties")?.as_object()?;
    let required: Vec<&str> = schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    let mut shape = Shape::new();
    for (key, property) in properties {
        let meta = property.as_object().cloned().unwrap_or_default();
        let any: Schema = if required.contains(&key.as_str()) { zodlite::preprocess(|value| value, zodlite::any()) } else { zodlite::any().optional() };
        shape.insert(key.clone(), any.meta(meta));
    }
    Some(shape)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jskit::rt;
    use zodlite::shape;

    #[derive(Deserialize)]
    struct Args {
        name: String,
    }

    #[test]
    fn 도구는_입력을_검사한_뒤에_부른다() {
        rt::run(async {
            let hello = tool("hello", "인사", shape! { "name": zodlite::string().describe("이름") }, |args: Args| async move { Ok(tool_text(args.name)) });
            assert_eq!(
                json::stringify(&tool_listing(&hello)),
                r#"{"name":"hello","description":"인사","inputSchema":{"type":"object","properties":{"name":{"type":"string","description":"이름"}},"required":["name"]}}"#
            );
            assert_eq!(hello.call(value!({ "name": "가" })).await.unwrap(), tool_text("가"));
            let refused = hello.call(Value::Null).await.unwrap();
            assert_eq!(refused, tool_error("입력이 스키마와 맞지 않습니다 — name: Invalid input: expected string, received undefined"));
        });
    }

    #[test]
    fn 알린_스키마를_그대로_다시_싣는다() {
        let source = r#"{"type":"object","properties":{"a":{"type":"string"},"b":{"type":"number","description":"수"}},"required":["a"]}"#;
        let schema = zodlite::object(advertised_shape(source).unwrap()).json_schema();
        assert_eq!(json::stringify(&schema), source);
        assert!(advertised_shape("{").is_none());
    }
}
