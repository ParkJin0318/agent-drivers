use serde::{Deserialize, Serialize};

use crate::{t, tc};

jskit::string_enum! {
    pub enum SessionPanelName {
        Help = "help", Memory = "memory", Permissions = "permissions", Mcp = "mcp", Export = "export", Plugins = "plugins", Skills = "skills",
        Hooks = "hooks", Agents = "agents", Sandbox = "sandbox", ReleaseNotes = "releaseNotes", Cd = "cd",
    }
    pub enum McpAction { Reconnect = "reconnect", Enable = "enable", Disable = "disable" }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPanelRow {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing: Option<String>,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPanel {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub rows: Vec<SessionPanelRow>,
    pub empty: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum SessionPanelResult {
    #[serde(rename = "done")]
    Done,
    #[serde(rename = "refresh")]
    Refresh,
    #[serde(rename = "sub")]
    Sub { row: String },
    #[serde(rename = "openPath")]
    OpenPath { path: String },
    #[serde(rename = "openURL")]
    OpenUrl { url: String },
    #[serde(rename = "copy")]
    Copy { text: String },
    #[serde(rename = "insert")]
    Insert { text: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerState {
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

pub fn mcp_warning(servers: &[McpServerState]) -> Option<String> {
    let broken: Vec<_> = servers.iter().filter(|server| server.status == "failed" || server.status == "needs-auth").collect();
    let first = broken.first()?;
    Some(if broken.len() > 1 {
        t!("{brokenCount, plural, one {# MCP server} other {# MCP servers}} need attention · /mcp", brokenCount = broken.len())
    } else if first.status == "needs-auth" {
        t!("MCP server {name} · Needs authentication · /mcp", name = &first.name)
    } else {
        t!("MCP server {name} · Couldn't connect · /mcp", name = &first.name)
    })
}

pub fn mcp_status_label(status: &str) -> String {
    match status {
        "connected" => t!("Connected"),
        "failed" => t!("Failed"),
        "needs-auth" => t!("Needs authentication"),
        "pending" => t!("Connecting"),
        "disabled" => t!("Off"),
        "enabled" => t!("On"),
        other => other.to_owned(),
    }
}

pub fn mcp_action_label(action: McpAction) -> String {
    match action {
        McpAction::Reconnect => t!("Reconnect"),
        McpAction::Enable => t!("Turn on"),
        McpAction::Disable => t!("Turn off"),
    }
}

pub fn mcp_sign_in_label() -> String {
    tc!("mcp", "Sign in")
}
