use agent_protocol::{ToolCallUpdate, ToolImage, jarr, jget, jstr, jstring};
use jskit::regex::RegexExt;
use jskit::{re, text};
use serde_json::Value;

pub fn is_session_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp_")
}

const WRAPPED_MCP_TOOL: &str = "call_mcp_tool";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnwrappedMcpCall {
    pub name: Option<String>,
    pub input: Option<Value>,
}

pub fn unwrapped_mcp_call(name: Option<&str>, raw_input: Option<&Value>) -> Option<UnwrappedMcpCall> {
    if name != Some(WRAPPED_MCP_TOOL) {
        return None;
    }
    let server = jstr(jget(raw_input, &["ServerName"])).or_else(|| jstr(jget(raw_input, &["serverName"])));
    let tool = jstr(jget(raw_input, &["ToolName"])).or_else(|| jstr(jget(raw_input, &["toolName"])));
    let (Some(server), Some(tool)) = (server.filter(|name| !name.is_empty()), tool.filter(|name| !name.is_empty())) else {
        return Some(UnwrappedMcpCall::default());
    };
    let given = |key: &str| jget(raw_input, &[key]).filter(|value| !value.is_null());
    Some(UnwrappedMcpCall { name: Some(format!("mcp__{server}__{tool}")), input: given("Arguments").or_else(|| given("arguments")).cloned() })
}

pub fn agy_result_text(raw: Option<&str>) -> Option<String> {
    let stamps = re!(r"^(?:Created At: [^\n]*\nCompleted At: [^\n]*(?:\n|$))+");
    let offloaded = re!(r"^\[Resource offloaded to file://[^\]\n]*\]$");
    let text = stamps.replace(raw?, "").split('\n').filter(|line| !offloaded.test(line)).collect::<Vec<_>>().join("\n");
    (!text::trim(&text).is_empty()).then_some(text)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgyToolResult {
    pub text: Option<String>,
    pub images: Option<Vec<ToolImage>>,
}

pub fn result_update(tool_call_id: &str, result: AgyToolResult, parent_tool_use_id: Option<&str>) -> ToolCallUpdate {
    ToolCallUpdate {
        tool_call_id: tool_call_id.to_owned(),
        raw_output: result.text.clone().map(Value::String),
        text: result.text,
        images: result.images.filter(|images| !images.is_empty()),
        parent_tool_use_id: parent_tool_use_id.map(str::to_owned),
        ..ToolCallUpdate::default()
    }
}

pub fn agy_step_result(step: Option<&Value>) -> Option<AgyToolResult> {
    let result = jget(step, &["generic", "result"]).filter(|result| !result.is_null())?;
    let text = agy_result_text(jstr(jget(result, &["result"])));
    let images: Vec<ToolImage> = jarr(jget(result, &["media"]))
        .into_iter()
        .flatten()
        .filter_map(|media| {
            let media_type = jstring(jget(media, &["mimeType"])).filter(|kind| kind.starts_with("image/"))?;
            let data = jstring(jget(media, &["inlineData"])).filter(|data| !data.is_empty())?;
            Some(ToolImage { media_type, data })
        })
        .collect();
    if text.is_none() && images.is_empty() {
        return None;
    }
    Some(AgyToolResult { text, images: (!images.is_empty()).then_some(images) })
}
