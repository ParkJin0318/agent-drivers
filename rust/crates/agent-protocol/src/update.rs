use jskit::Num;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context_usage::ContextUsage;
use crate::t;

jskit::string_enum! {
    pub enum AgentKind { Claude = "claude", Agy = "agy", Local = "local" }
    pub enum ToolKind {
        Read = "read", Edit = "edit", Delete = "delete", Move = "move", Search = "search", Execute = "execute", Think = "think", Fetch = "fetch",
        SwitchMode = "switch_mode", Other = "other",
    }
    pub enum ToolStatus { Pending = "pending", InProgress = "in_progress", Completed = "completed", Failed = "failed" }
    pub enum PlanStatus { Pending = "pending", InProgress = "in_progress", Completed = "completed" }
    pub enum RateLimitStatus { Allowed = "allowed", AllowedWarning = "allowed_warning", Rejected = "rejected" }
    pub enum NoticeSeverity { Info = "info", Warning = "warning", Error = "error" }
    pub enum CompactionStatus { InProgress = "in_progress", Completed = "completed", Failed = "failed", Cancelled = "cancelled" }
    pub enum PermissionOptionKind { AllowOnce = "allow_once", AllowAlways = "allow_always", RejectOnce = "reject_once", RejectAlways = "reject_always" }
    pub enum ElicitationMode { Form = "form", Url = "url" }
    pub enum PeerKind { Peer = "peer" }
}

pub const LEGACY_AGENT_KIND: AgentKind = AgentKind::Claude;

pub fn agent_label(agent: AgentKind) -> String {
    match agent {
        AgentKind::Claude => "Claude".to_owned(),
        AgentKind::Agy => "Antigravity".to_owned(),
        AgentKind::Local => t!("Local model"),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    pub ultrathink_keyword: bool,
}

pub const NO_AGENT_CAPABILITIES: AgentCapabilities = AgentCapabilities { ultrathink_keyword: false };

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageAttachment {
    pub id: String,
    pub media_type: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerOrigin {
    pub kind: PeerKind,
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PromptOrigin {
    Human,
    AutoContinuation,
    Peer {
        from: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolLocation {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDiff {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolImage {
    pub media_type: String,
    pub data: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProgress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentLaunch {
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInputFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Fields left `None` keep what an earlier update of the same call said.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate {
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolStatus>,
    #[serde(default, deserialize_with = "jskit::json::present", skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<ToolInputFacts>,
    #[serde(default, deserialize_with = "jskit::json::present", skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ToolImage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diffs: Option<Vec<ToolDiff>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolLocation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<ToolProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentLaunch>,
    #[serde(default, rename = "parentToolUseID", skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
}

pub fn canonical_tool_name(name: &str) -> String {
    if name.starts_with("mcp__") {
        return name.to_owned();
    }
    match name.strip_prefix("mcp_").and_then(|rest| rest.split_once('_')) {
        Some((server, tool)) if !server.is_empty() => format!("mcp__{server}__{tool}"),
        _ => name.to_owned(),
    }
}

pub struct SessionModes {
    pub default: &'static str,
    pub accept_edits: &'static str,
    pub plan: &'static str,
    pub auto: &'static str,
    pub bypass: &'static str,
}

pub const SESSION_MODE: SessionModes =
    SessionModes { default: "default", accept_edits: "acceptEdits", plan: "plan", auto: "auto", bypass: "bypassPermissions" };

pub fn canonical_mode_id(id: &str) -> &str {
    if id == "accept-edits" { SESSION_MODE.accept_edits } else { id }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMode {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfigChoice {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub current_value: String,
    pub options: Vec<SessionConfigChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCommand {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: PlanStatus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionCost {
    pub amount: Num,
    pub currency: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimit {
    pub status: RateLimitStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Num>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization: Option<Num>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub using_overage: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SessionUpdate {
    UserText {
        text: String,
        #[serde(default, rename = "messageID", skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    UserImage {
        media_type: String,
        data: String,
    },
    UserRecorded {
        #[serde(rename = "messageID")]
        message_id: String,
    },
    UserFile {
        path: String,
        directory: bool,
    },
    Interrupted,
    AgentText {
        text: String,
        #[serde(default, rename = "messageID", skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(default, rename = "parentToolUseID", skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    Thought {
        text: String,
        #[serde(default, rename = "parentToolUseID", skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ToolCall {
        update: Box<ToolCallUpdate>,
        created: bool,
    },
    Commands {
        commands: Vec<SessionCommand>,
    },
    Mode {
        #[serde(rename = "modeID")]
        mode_id: String,
    },
    ConfigOptions {
        options: Vec<SessionConfigOption>,
    },
    SessionInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    ConversationReset {
        #[serde(rename = "sessionID")]
        session_id: String,
    },
    Usage {
        used: i64,
        size: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost: Option<SessionCost>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rate_limit: Option<RateLimit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        breakdown: Option<ContextUsage>,
    },
    Plan {
        entries: Vec<PlanEntry>,
    },
    Notice {
        severity: NoticeSeverity,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    Compaction {
        id: String,
        status: CompactionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Suggestions {
        prompts: Vec<String>,
    },
    Other,
}

pub fn config_by_category<'a>(options: Option<&'a [SessionConfigOption]>, category: &str) -> Option<&'a SessionConfigOption> {
    options?.iter().find(|option| option.category.as_deref().unwrap_or(&option.id) == category)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: PermissionOptionKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    #[serde(rename = "toolUseID")]
    pub tool_use_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<ToolInputFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diffs: Option<Vec<ToolDiff>>,
    pub options: Vec<PermissionOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_approve: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum PermissionDecision {
    Selected {
        option_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionWant {
    Allow,
    Reject,
}

pub fn option_of(options: &[PermissionOption], want: PermissionWant) -> Option<&PermissionOption> {
    let (once, prefix) = match want {
        PermissionWant::Allow => (PermissionOptionKind::AllowOnce, "allow"),
        PermissionWant::Reject => (PermissionOptionKind::RejectOnce, "reject"),
    };
    options.iter().find(|option| option.kind == once).or_else(|| options.iter().find(|option| option.kind.as_str().starts_with(prefix)))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationRequest {
    pub message: String,
    pub mode: ElicitationMode,
    #[serde(default, deserialize_with = "jskit::json::present", skip_serializing_if = "Option::is_none")]
    pub requested_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn updates_keep_their_wire_names() {
        let wire = json!({ "kind": "toolCall", "update": { "toolCallId": "a", "rawInput": null, "parentToolUseID": "b" }, "created": true });
        let update: SessionUpdate = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&update).unwrap(), wire);
        let usage = json!({ "kind": "usage", "used": 1, "size": 2, "rateLimit": { "status": "allowed_warning", "resetsAt": 5, "utilization": 0.5 } });
        assert_eq!(serde_json::to_value(serde_json::from_value::<SessionUpdate>(usage.clone()).unwrap()).unwrap(), usage);
        assert_eq!(serde_json::to_value(PromptOrigin::AutoContinuation).unwrap(), json!({ "kind": "auto-continuation" }));
    }

    #[test]
    fn tool_names_are_canonical() {
        assert_eq!(canonical_tool_name("mcp_a_b_c"), "mcp__a__b_c");
        assert_eq!(canonical_tool_name("mcp__a__b"), "mcp__a__b");
        assert_eq!(canonical_tool_name("mcp__"), "mcp__");
        assert_eq!(canonical_tool_name("mcp_x"), "mcp_x");
        assert_eq!(canonical_tool_name("Read"), "Read");
    }
}
