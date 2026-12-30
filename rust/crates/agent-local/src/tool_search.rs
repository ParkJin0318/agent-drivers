use std::cmp::Reverse;

use agent_protocol::{JsonObject, jnum, jstr};
use jskit::{json, text};
use serde_json::json as value;

use crate::endpoint::ChatTool;
use crate::mcp::McpTool;
use crate::tokens::estimate_tokens;
use crate::tools::object;

pub const TOOL_SEARCH: &str = "ToolSearch";
pub const CALL_TOOL: &str = "CallTool";
pub const DEFER_SHARE: f64 = 0.1;
const DEFAULT_RESULTS: usize = 5;
const MAX_RESULTS: usize = 20;
const DEFINITION_LENGTH: usize = 2_000;

pub fn chat_tool(tool: &McpTool) -> ChatTool {
    ChatTool::new(&tool.full_name, &tool.description, tool.input_schema.clone())
}

pub fn should_defer(tools: &[McpTool], context_size: i64) -> bool {
    if tools.iter().all(|tool| tool.always_load) {
        return false;
    }
    let listing: Vec<ChatTool> = tools.iter().map(chat_tool).collect();
    estimate_tokens(&json::stringify(&listing)) as f64 > context_size as f64 * DEFER_SHARE
}

pub fn tool_search_tool(deferred: &[McpTool]) -> ChatTool {
    let names: Vec<&str> = deferred.iter().map(|tool| tool.full_name.as_str()).collect();
    let description = [
        format!("이름만 보이는 도구의 정의(설명과 인자 스키마)를 읽는다. 읽은 도구는 {CALL_TOOL} 로 부른다."),
        "query 가 select:이름,이름 이면 그 도구들을, 아니면 낱말로 이름과 설명을 찾아 가장 맞는 것을 읽는다. +낱말 은 이름에 꼭 들어가야 한다.".to_owned(),
        format!("이름만 보이는 도구: {}", names.join(", ")),
    ];
    let parameters = object(value!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "description": "select:mcp__서버__도구,… 또는 찾을 낱말" },
            "max_results": { "type": "number", "description": format!("낱말로 찾을 때 읽을 최대 개수(기본 {DEFAULT_RESULTS})") },
        },
        "required": ["query"],
    }));
    ChatTool::new(TOOL_SEARCH, description.join("\n"), parameters)
}

pub fn search_tools(tools: &[McpTool], input: &JsonObject) -> Vec<McpTool> {
    let query = text::trim(jstr(input.get("query")).unwrap_or_default());
    if let Some(names) = query.strip_prefix("select:") {
        let names: Vec<&str> = names.split(',').map(text::trim).filter(|name| !name.is_empty()).collect();
        return tools.iter().filter(|tool| names.iter().any(|name| tool.full_name == *name || tool.name == *name)).cloned().collect();
    }
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split(text::is_space).filter(|term| !term.is_empty()).collect();
    let required: Vec<&str> = terms.iter().filter_map(|term| term.strip_prefix('+')).filter(|term| !term.is_empty()).collect();
    let words: Vec<&str> = terms.iter().map(|term| term.strip_prefix('+').unwrap_or(term)).filter(|term| !term.is_empty()).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let limit = jnum(input.get("max_results")).map_or(DEFAULT_RESULTS, |wanted| wanted.floor().clamp(1.0, MAX_RESULTS as f64) as usize);
    let mut scored: Vec<(usize, &McpTool)> = tools
        .iter()
        .filter_map(|tool| {
            let name = tool.full_name.to_lowercase();
            if !required.iter().all(|term| name.contains(term)) {
                return None;
            }
            let description = tool.description.to_lowercase();
            let score = words.iter().map(|word| usize::from(name.contains(word)) * 3 + usize::from(description.contains(word))).sum();
            (score > 0).then_some((score, tool))
        })
        .collect();
    scored.sort_by_key(|(score, _)| Reverse(*score));
    scored.into_iter().take(limit).map(|(_, tool)| tool.clone()).collect()
}

pub fn call_tool_tool() -> ChatTool {
    let parameters = object(value!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "부를 도구의 전체 이름(mcp__서버__도구)" },
            "arguments": { "type": "object", "description": "그 도구의 인자 스키마에 맞춘 오브젝트" },
        },
        "required": ["name", "arguments"],
    }));
    let description = format!("{TOOL_SEARCH} 로 정의를 읽은 도구를 부른다. name 에 도구 이름, arguments 에 그 도구의 인자를 그대로 넣는다.");
    ChatTool::new(CALL_TOOL, description, parameters)
}

fn definition(tool: &McpTool) -> String {
    let description = if text::len(&tool.description) > DEFINITION_LENGTH {
        format!("{}…", text::slice(&tool.description, 0, DEFINITION_LENGTH as i64))
    } else {
        tool.description.clone()
    };
    format!("## {}\n{description}\n인자 스키마: {}", tool.full_name, json::stringify(&tool.input_schema))
}

pub fn search_result_text(found: &[McpTool]) -> String {
    if found.is_empty() {
        return format!("맞는 도구가 없습니다. 이름 목록은 {TOOL_SEARCH} 설명에 있습니다. select:정확한이름 으로 다시 찾습니다.");
    }
    let head = format!("도구 {}개의 정의입니다. {CALL_TOOL} 의 name 에 도구 이름을, arguments 에 인자를 넣어 부릅니다.", found.len());
    std::iter::once(head).chain(found.iter().map(definition)).collect::<Vec<_>>().join("\n\n")
}
