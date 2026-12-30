use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json_value::{jarr, jbool, jget, jint, jstr};
use crate::strings::format_fixed;
use crate::t;

jskit::string_enum! {
    pub enum ContextUsageKind { Used = "used", Deferred = "deferred", Buffer = "buffer", Free = "free" }
    pub enum ContextUsageRole {
        SystemPrompt = "systemPrompt", SystemTools = "systemTools", McpTools = "mcpTools", Memory = "memory", Skills = "skills", Agents = "agents",
        Messages = "messages", Other = "other", Buffer = "buffer", Free = "free",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsageCategory {
    pub name: String,
    pub tokens: i64,
    pub kind: ContextUsageKind,
}

pub fn category_role(category: &ContextUsageCategory) -> ContextUsageRole {
    match category.kind {
        ContextUsageKind::Buffer => return ContextUsageRole::Buffer,
        ContextUsageKind::Free => return ContextUsageRole::Free,
        _ => {}
    }
    match category.name.as_str() {
        "System prompt" => ContextUsageRole::SystemPrompt,
        name if name.starts_with("System tools") => ContextUsageRole::SystemTools,
        name if name.starts_with("MCP tools") => ContextUsageRole::McpTools,
        "Memory files" => ContextUsageRole::Memory,
        "Skills" => ContextUsageRole::Skills,
        "Custom agents" => ContextUsageRole::Agents,
        "Messages" => ContextUsageRole::Messages,
        _ => ContextUsageRole::Other,
    }
}

pub fn category_label(category: &ContextUsageCategory) -> String {
    match category.name.as_str() {
        "System prompt" => t!("System prompt"),
        "System tools" => t!("System tools"),
        "System tools (deferred)" => t!("Deferred tools"),
        "MCP tools" => t!("MCP tools"),
        "MCP tools (deferred)" => t!("Deferred MCP tools"),
        "Memory files" => t!("Memory files"),
        "Skills" => t!("Skills"),
        "Custom agents" => t!("Agents"),
        "Messages" => t!("Messages"),
        "Autocompact buffer" => t!("Autocompact buffer"),
        "Free space" => t!("Free space"),
        name => name.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub categories: Vec<ContextUsageCategory>,
    pub total_tokens: i64,
    pub max_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold: Option<i64>,
    pub is_auto_compact_enabled: bool,
}

pub fn context_usage_from_response(json: &Value) -> Option<ContextUsage> {
    let items = jarr(jget(json, &["categories"]))?;
    let max_tokens = jint(jget(json, &["maxTokens"])).filter(|max| *max > 0)?;
    let categories = items
        .iter()
        .filter_map(|item| {
            let kind = jstr(jget(item, &["kind"])).and_then(ContextUsageKind::parse).unwrap_or(if jbool(jget(item, &["isDeferred"])) == Some(true) {
                ContextUsageKind::Deferred
            } else {
                ContextUsageKind::Used
            });
            Some(ContextUsageCategory { name: jstr(jget(item, &["name"]))?.to_owned(), tokens: jint(jget(item, &["tokens"]))?, kind })
        })
        .collect();
    Some(ContextUsage {
        categories,
        total_tokens: jint(jget(json, &["totalTokens"])).unwrap_or(0),
        max_tokens,
        auto_compact_threshold: jint(jget(json, &["autoCompactThreshold"])),
        is_auto_compact_enabled: jbool(jget(json, &["isAutoCompactEnabled"])).unwrap_or(false),
    })
}

pub fn usage_fraction(usage: &ContextUsage) -> f64 {
    let fraction = usage.total_tokens as f64 / usage.max_tokens as f64;
    if fraction > 1.0 { 1.0 } else { fraction }
}

pub fn bar_segments(usage: &ContextUsage) -> Vec<&ContextUsageCategory> {
    let of = |kind| usage.categories.iter().filter(move |category| category.kind == kind && category.tokens > 0);
    of(ContextUsageKind::Used).chain(of(ContextUsageKind::Buffer)).collect()
}

pub fn listed_categories(usage: &ContextUsage) -> Vec<&ContextUsageCategory> {
    usage.categories.iter().filter(|category| category.tokens > 0).collect()
}

pub fn category_share(usage: &ContextUsage, category: &ContextUsageCategory) -> f64 {
    category.tokens as f64 / usage.max_tokens as f64
}

pub fn tokens_label(value: f64) -> String {
    let trimmed = |number: f64| {
        let text = format_fixed(number, 1);
        text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
    };
    if value >= 1_000_000.0 {
        format!("{}M", trimmed(value / 1_000_000.0))
    } else if value >= 10_000.0 {
        format!("{}k", jskit::num::to_string(jskit::num::round(value / 1000.0)))
    } else if value >= 1000.0 {
        format!("{}k", trimmed(value / 1000.0))
    } else {
        jskit::num::to_string(value)
    }
}
