use agent_protocol::{JsonObject, jarr, jget, jstr};
use jskit::re;
use jskit::regex::{Regex, RegexExt};
use jskit::text::trim;
use serde_json::Value;

pub fn command_name() -> &'static Regex {
    re!(r"<command-name>([\s\S]*?)</command-name>")
}

pub fn command_args() -> &'static Regex {
    re!(r"<command-args>([\s\S]*?)</command-args>")
}

pub const INTERRUPTED_PREFIX: &str = "[Request interrupted by user";
pub const MACHINE_PREFIXES: [&str; 8] = [
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
    "<task-notification>",
    "<bash-stdout>",
    "<bash-stderr>",
    "Caveat:",
    "This session is being continued from a previous conversation",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudeUserLine {
    Human,
    Command { text: String },
    Interrupted,
    Hidden,
}

pub fn claude_command_text(text: &str) -> Option<String> {
    if !text.starts_with("<command-name>") && !text.starts_with("<command-message>") {
        return None;
    }
    let name = command_name().group(text, 1)?;
    let name = trim(&name);
    if name.is_empty() {
        return None;
    }
    let args = command_args().group(text, 1).unwrap_or_default();
    let args = trim(&args);
    Some(if args.is_empty() { name.to_owned() } else { format!("{name} {args}") })
}

pub(crate) fn block_type(block: &Value) -> Option<&str> {
    jstr(jget(block, &["type"]))
}

pub fn claude_user_text(content: Option<&Value>) -> String {
    if let Some(text) = jstr(content) {
        return text.to_owned();
    }
    let texts: Vec<&str> =
        jarr(content).into_iter().flatten().filter(|block| block_type(block) == Some("text")).map(|block| jstr(jget(block, &["text"])).unwrap_or("")).collect();
    texts.join("\n")
}

pub fn claude_user_line(entry: &JsonObject) -> ClaudeUserLine {
    if ["isMeta", "isCompactSummary", "isVisibleInTranscriptOnly"].iter().any(|key| entry.get(*key) == Some(&Value::Bool(true))) {
        return ClaudeUserLine::Hidden;
    }
    if jstr(jget(entry.get("origin"), &["kind"])).is_some_and(|origin| origin != "human") {
        return ClaudeUserLine::Hidden;
    }
    let content = jget(entry.get("message"), &["content"]);
    let has = |kind: &str| jarr(content).into_iter().flatten().any(|block| block_type(block) == Some(kind));
    if has("tool_result") {
        return ClaudeUserLine::Hidden;
    }
    let text = claude_user_text(content);
    let text = trim(&text);
    if text.is_empty() {
        return if has("image") { ClaudeUserLine::Human } else { ClaudeUserLine::Hidden };
    }
    if text.starts_with(INTERRUPTED_PREFIX) {
        return ClaudeUserLine::Interrupted;
    }
    if MACHINE_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
        return ClaudeUserLine::Hidden;
    }
    claude_command_text(text).map_or(ClaudeUserLine::Human, |text| ClaudeUserLine::Command { text })
}

pub fn is_claude_human_turn(entry: &JsonObject) -> bool {
    matches!(claude_user_line(entry), ClaudeUserLine::Human | ClaudeUserLine::Command { .. })
}
