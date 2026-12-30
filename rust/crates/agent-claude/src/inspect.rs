use std::collections::HashSet;

use agent_core::{InspectRow, InspectSection};
use agent_protocol::{jarr, jget, jstr, jstring, t};
use jskit::text::{self, trim};
use serde_json::Value;

const STATUS_SHOWN: [&str; 8] = ["Session name", "Session ID", "cwd", "Model", "MCP servers", "Session kind", "Peer address", "Version"];

fn status_label(label: &str) -> String {
    match label {
        "Login method" => t!("Login"),
        "Organization" => t!("Organization"),
        "Email" => t!("Account"),
        "Setting sources" => t!("Setting sources"),
        "Auto mode server" => t!("Auto mode server"),
        "API provider" => t!("API provider"),
        "Base URL" => t!("API URL"),
        "Proxy" => t!("Proxy"),
        "Memory" => t!("Memory"),
        _ => label.to_owned(),
    }
}

fn row(title: String, trailing: String) -> InspectRow {
    InspectRow { title, detail: None, trailing: Some(trailing) }
}

fn section(title: String, rows: Vec<InspectRow>) -> Option<InspectSection> {
    (!rows.is_empty()).then_some(InspectSection { title, rows })
}

pub fn status_sections(status: Option<&Value>, version: Option<&Value>) -> Vec<InspectSection> {
    let mut rows = Vec::new();
    if let Some(cli) = jstring(jget(version, &["version"])) {
        let trailing = match jstr(jget(version, &["buildTime"])) {
            None => cli,
            Some(built) => format!("{cli} · {}", text::slice(built, 0, 10)),
        };
        rows.push(row(t!("CLI version"), trailing));
    }
    for section in jarr(jget(status, &["sections"])).into_iter().flatten() {
        for entry in jarr(jget(section, &["rows"])).into_iter().flatten() {
            let (Some(label), Some(value)) = (jstr(jget(entry, &["label"])), jstr(jget(entry, &["value"])).map(trim)) else { continue };
            if !value.is_empty() && !STATUS_SHOWN.contains(&label) {
                rows.push(row(status_label(label), value.to_owned()));
            }
        }
    }
    section(t!("Reported by the agent"), rows).into_iter().collect()
}

const FILE_SOURCES: [&str; 3] = ["userSettings", "projectSettings", "localSettings"];

fn rule_source(source: &str) -> String {
    match source {
        "session" => t!("This session"),
        "cliArg" => t!("Launch arguments"),
        "flagSettings" => t!("Settings added by the app"),
        "policySettings" => t!("Managed settings"),
        "command" => t!("Command"),
        _ => source.to_owned(),
    }
}

fn behavior_label(behavior: &str) -> String {
    match behavior {
        "allow" => t!("Allow"),
        "ask" => t!("Ask"),
        "deny" => t!("Deny"),
        _ => behavior.to_owned(),
    }
}

pub fn permission_sections(rules: Option<&Value>, cwd: &str) -> Vec<InspectSection> {
    let state = jget(rules, &["state"]);
    let mut session = Vec::new();
    for entry in jarr(jget(state, &["rules"])).into_iter().flatten() {
        let source = jstr(jget(entry, &["source"])).unwrap_or("");
        let Some(rule) = jstr(jget(entry, &["rule"])).filter(|_| !FILE_SOURCES.contains(&source)) else { continue };
        let behavior = jstr(jget(entry, &["behavior"])).unwrap_or("");
        session.push(row(format!("{} · {rule}", behavior_label(behavior)), rule_source(source)));
    }
    let mut own = HashSet::from([cwd.to_owned()]);
    if let Ok(real) = std::fs::canonicalize(cwd) {
        own.insert(real.to_string_lossy().into_owned());
    }
    let mut directories = Vec::new();
    for entry in jarr(jget(state, &["workspaceDirectories"])).into_iter().flatten() {
        let Some(path) = jstr(jget(entry, &["path"])).filter(|path| !own.contains(*path)) else { continue };
        let source = jstr(jget(entry, &["source"])).unwrap_or("");
        directories.push(row(t!("Working folder · {path}", path = path), rule_source(source)));
    }
    [section(t!("Rules outside settings files"), session), section(t!("Added working folders"), directories)].into_iter().flatten().collect()
}

pub fn hook_sections(listing: Option<&Value>) -> Vec<InspectSection> {
    let mut rows = Vec::new();
    for hook in jarr(jget(listing, &["hooks"])).into_iter().flatten() {
        let field = |key: &str| jstr(jget(hook, &[key]));
        let source = field("source").unwrap_or("");
        let Some(event) = field("event").filter(|_| !FILE_SOURCES.contains(&source)) else { continue };
        let matcher = field("matcher").filter(|matcher| !matcher.is_empty()).map(|matcher| format!(" ({matcher})")).unwrap_or_default();
        let shown = field("displayText").or_else(|| field("commandText")).unwrap_or("");
        let origin = field("pluginName").or_else(|| field("sourceLabel")).unwrap_or(source);
        let off = jget(hook, &["disabled"]) == Some(&Value::Bool(true));
        rows.push(InspectRow {
            title: format!("{event}{matcher}"),
            detail: (!shown.is_empty()).then(|| text::slice(shown, 0, 300).to_owned()),
            trailing: Some(if off { t!("{origin} · Off", origin = origin) } else { origin.to_owned() }),
        });
    }
    let policy = |key: &str| jget(listing, &["policy", key]) == Some(&Value::Bool(true));
    let blocked = if policy("disabledByPolicy") || policy("allDisabled") {
        Some(t!("All hooks are turned off"))
    } else if policy("managedOnly") {
        Some(t!("Only hooks from managed settings run"))
    } else {
        None
    };
    let blocked = blocked.map(|title| InspectSection { title: t!("Policy"), rows: vec![InspectRow { title, detail: None, trailing: None }] });
    blocked.into_iter().chain(section(t!("Plugin and session hooks"), rows)).collect()
}
