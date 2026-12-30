use agent_core::{AppToolServer, ToolContent, ToolResult, tool_listing};
use jskit::{Result, Value, bail, err};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalledTool {
    pub text: String,
    pub is_error: bool,
}

fn required(server: Option<&AppToolServer>) -> Result<&AppToolServer> {
    server.ok_or_else(|| err!("MCP 서버가 없습니다"))
}

fn called(result: &ToolResult) -> CalledTool {
    let text = match result.content.first() {
        Some(ToolContent::Text { text }) => text.clone(),
        _ => String::new(),
    };
    CalledTool { text, is_error: result.failed() }
}

pub fn list_tools(server: Option<&AppToolServer>) -> Result<Vec<Value>> {
    Ok(required(server)?.tools.iter().map(tool_listing).collect())
}

pub async fn call_tool(server: Option<&AppToolServer>, name: &str, args: Value) -> Result<CalledTool> {
    let Some(tool) = required(server)?.tools.iter().find(|candidate| candidate.name == name) else { bail!("도구가 없습니다: {name}") };
    Ok(called(&tool.call(args).await?))
}
