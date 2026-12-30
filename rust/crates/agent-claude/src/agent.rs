use std::path::Path;
use std::rc::Rc;

use agent_core::paths::join;
use agent_core::{
    AgentConnection, AgentDefinition, AgentExtras, AgentFile, AgentGateDialect, AgentHistory, AgentHookDialect, AgentHookEdit, AgentHookNote, AgentHookReply,
    AgentLaunchCommand, AgentMcp, AgentPlaces, AgentRoots, AgentSessionSpec, AgentTerminal, AgentTransport, AgentUsage, AgentUserScope, Env, GateCall,
    GateDecision, HistoryLatest, HistorySearch, RecordPlace, SessionOpen, SessionRecords, SessionStore, TokenLedgers, app_name,
};
use agent_protocol::{AgentCapabilities, AgentKind, JsonObject, McpAction, SessionHistoryEntry, SessionSearchResult, jget, jobj, jstring, parse_json, t};
use jskit::rt::{self, LocalFuture};
use jskit::{Result, json};
use serde_json::{Value, json};

use crate::connection::{ClaudeConnection, ClaudeConnectionInit};
use crate::extras::ClaudeExtras;
use crate::history::{latest_claude_session_in, search_claude_sessions};
use crate::records::claude_session_records;
use crate::store::claude_session_store;
use crate::usage::claude_token_ledgers;

#[derive(Clone, Default)]
pub struct ClaudeAgentOptions {
    pub flag_settings: Option<Rc<dyn Fn() -> JsonObject>>,
}

pub const CLAUDE_FILE_CHECKPOINT_ENV: &str = "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING";

pub const CLAUDE_ARTIFACT_ENV: &str = "CLAUDE_CODE_ARTIFACT";

pub const CLAUDE_CLIENT_APP_ENV: &str = "CLAUDE_AGENT_SDK_CLIENT_APP";

fn person_session(spec: &AgentSessionSpec) -> bool {
    !spec.bare && !spec.isolated && !spec.no_builtin_tools
}

pub const CLAUDE_GATED_TOOLS: &str = "Bash|Monitor|Grep|Glob|mcp__.*";

pub struct ClaudeGate;

impl AgentGateDialect for ClaudeGate {
    fn tool_name(&self, name: &str) -> String {
        name.to_owned()
    }

    fn call(&self, payload: &Value) -> Option<GateCall> {
        Some(GateCall {
            tool_name: jstring(jget(payload, &["tool_name"]))?,
            input: jobj(jget(payload, &["tool_input"])).cloned().unwrap_or_default(),
            cwd: jstring(jget(payload, &["cwd"])),
            mode: jstring(jget(payload, &["permission_mode"])),
        })
    }

    fn command(&self, input: &Value) -> Option<String> {
        jstring(jget(input, &["command"]))
    }

    fn output(&self, decision: Option<&GateDecision>) -> Value {
        decision.map_or_else(
            || json!({}),
            |decision| {
                json!({ "hookSpecificOutput": {
                    "hookEventName": "PreToolUse", "permissionDecision": decision.kind, "permissionDecisionReason": decision.reason,
                } })
            },
        )
    }

    fn hook_command(&self, command: &str) -> String {
        command.to_owned()
    }
}

#[derive(Clone, Debug)]
pub struct ClaudeLaunchSession {
    pub session_id: String,
    pub open: SessionOpen,
}

fn flag_layer(spec: &AgentSessionSpec, options: &ClaudeAgentOptions) -> JsonObject {
    let mut settings = options.flag_settings.as_ref().map(|settings| settings()).unwrap_or_default();
    if spec.isolated {
        settings.insert("disableClaudeAiConnectors".to_owned(), Value::Bool(true));
    }
    settings
}

pub(crate) fn is_root() -> bool {
    unsafe { libc::getuid() == 0 }
}

pub fn claude_arguments(spec: &AgentSessionSpec, options: &ClaudeAgentOptions, session: Option<&ClaudeLaunchSession>) -> Vec<String> {
    let mut argv: Vec<String> = Vec::new();
    let mut push = |parts: &[&str]| argv.extend(parts.iter().map(|part| (*part).to_owned()));
    push(&["--output-format", "stream-json", "--verbose", "--input-format", "stream-json"]);
    push(&["--include-partial-messages", "--replay-user-messages", "--permission-prompt-tool=stdio"]);
    if spec.bare {
        push(&["--no-session-persistence"]);
        return argv;
    }
    push(&["--forward-subagent-text"]);
    if spec.thinking_off {
        push(&["--thinking=disabled"]);
    } else {
        push(&["--thinking=adaptive", "--thinking-display", spec.thinking_display.map_or("summarized", |display| display.as_str())]);
    }
    if spec.isolated {
        push(&["--setting-sources", "", "--strict-mcp-config"]);
    }
    let settings = flag_layer(spec, options);
    if !settings.is_empty() {
        push(&["--settings", &json::stringify(&settings)]);
    }
    if spec.no_builtin_tools {
        push(&["--tools", ""]);
    }
    if let Some(tools) = spec.allowed_tools.as_ref().filter(|tools| !tools.is_empty()) {
        push(&["--allowedTools", &tools.join(",")]);
    }
    if let Some(tools) = spec.denied_tools.as_ref().filter(|tools| !tools.is_empty()) {
        push(&["--disallowedTools", &tools.join(",")]);
    }
    if let Some(persona) = spec.persona.as_ref().filter(|persona| !persona.is_empty()) {
        push(&["--agent", persona]);
    }
    if let Some(subagents) = spec.subagents.as_ref().filter(|subagents| !subagents.is_empty()) {
        push(&["--agents", &json::stringify(subagents)]);
    }
    if spec.skip_permissions && !is_root() {
        push(&["--permission-mode", "bypassPermissions"]);
    }
    if !is_root() {
        push(&["--allow-dangerously-skip-permissions"]);
    }
    for pack in &spec.packs {
        push(&["--plugin-dir", pack]);
    }
    for directory in &spec.additional_directories {
        push(&["--add-dir", directory]);
    }
    if !spec.mcp_servers.is_empty() {
        let mut servers = JsonObject::new();
        for server in &spec.mcp_servers {
            let headers: JsonObject = server.headers.iter().map(|header| (header.name.clone(), json!(header.value))).collect();
            servers.insert(server.name.clone(), json!({ "type": "http", "url": server.url, "headers": headers }));
        }
        push(&["--mcp-config", &json::stringify(&json!({ "mcpServers": servers }))]);
    }
    if let Some(ClaudeLaunchSession { session_id, open }) = session {
        match open {
            SessionOpen::New => push(&["--session-id", session_id]),
            SessionOpen::Resume { session_id, .. } => push(&["--resume", session_id]),
            SessionOpen::Fork { session_id: from, at, .. } => {
                push(&["--resume", from, "--fork-session", "--session-id", session_id]);
                if let Some(at) = at {
                    push(&["--resume-session-at", at]);
                }
            }
        }
    }
    argv
}

pub fn claude_command(spec: &AgentSessionSpec, options: &ClaudeAgentOptions, session: Option<&ClaudeLaunchSession>) -> AgentLaunchCommand {
    let mut env: Env = spec.env.clone();
    env.shift_remove("NODE_OPTIONS");
    let own = |env: &Env, key: &str| env.get(key).filter(|value| !value.is_empty()).cloned();
    let entrypoint = own(&env, "CLAUDE_CODE_ENTRYPOINT").unwrap_or_else(|| "sdk-cli".to_owned());
    env.insert("CLAUDE_CODE_ENTRYPOINT".to_owned(), entrypoint);
    let client = own(&env, CLAUDE_CLIENT_APP_ENV).unwrap_or_else(app_name);
    env.insert(CLAUDE_CLIENT_APP_ENV.to_owned(), client);
    env.insert("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS".to_owned(), "1".to_owned());
    if !spec.bare {
        env.insert(CLAUDE_FILE_CHECKPOINT_ENV.to_owned(), "true".to_owned());
    }
    if person_session(spec) {
        let artifact = own(&env, CLAUDE_ARTIFACT_ENV).unwrap_or_else(|| "1".to_owned());
        env.insert(CLAUDE_ARTIFACT_ENV.to_owned(), artifact);
    }
    let argv = std::iter::once(spec.executable.clone()).chain(claude_arguments(spec, options, session)).collect();
    AgentLaunchCommand { argv, cwd: spec.cwd.clone(), env }
}

pub struct ClaudeHooks;

impl AgentHookDialect for ClaudeHooks {
    fn edit(&self, payload: &Value) -> Option<AgentHookEdit> {
        Some(AgentHookEdit {
            path: jstring(jget(payload, &["tool_input", "file_path"])).filter(|path| !path.is_empty())?,
            conversation: jstring(jget(payload, &["session_id"])),
            subagent: jstring(jget(payload, &["agent_id"])),
        })
    }

    fn conversation(&self, payload: &Value) -> Option<String> {
        jstring(jget(payload, &["session_id"]))
    }

    fn after_edit(&self, note: Option<&AgentHookNote>) -> AgentHookReply {
        match note {
            None => AgentHookReply::default(),
            Some(note) if note.blocking => AgentHookReply { code: 2, stderr: Some(format!("{}\n", note.text)), ..Default::default() },
            Some(note) => {
                let output = json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": note.text } });
                AgentHookReply { stdout: Some(format!("{}\n", json::stringify(&output))), ..Default::default() }
            }
        }
    }

    fn inject(&self, _text: Option<&str>) -> AgentHookReply {
        AgentHookReply::default()
    }
}

pub struct ClaudeTerminal;

impl AgentTerminal for ClaudeTerminal {
    fn has_mcp_server(&self, home: &str, name: &str) -> Option<bool> {
        let source = match std::fs::read(Path::new(home).join(".claude.json")) {
            Ok(source) => source,
            Err(error) => return (error.kind() == std::io::ErrorKind::NotFound).then_some(false),
        };
        let parsed = parse_json(&String::from_utf8_lossy(&source)).filter(|parsed| !parsed.is_null())?;
        Some(jobj(jget(&parsed, &["mcpServers"])).is_some_and(|servers| servers.contains_key(name)))
    }

    fn add_mcp_server(&self, name: &str, command: &[String]) -> Vec<String> {
        ["mcp", "add", "--scope", "user", name, "--"].map(str::to_owned).into_iter().chain(command.iter().cloned()).collect()
    }

    fn remove_mcp_hint(&self, name: &str) -> String {
        format!("claude mcp remove {name}")
    }
}

struct ClaudePlaces;

impl AgentPlaces for ClaudePlaces {
    fn instruction_files(&self, AgentRoots { home, cwd }: &AgentRoots) -> Vec<AgentFile> {
        vec![
            AgentFile { path: join(home, &[".claude", "CLAUDE.md"]), label: t!("User") },
            AgentFile { path: join(cwd, &["CLAUDE.md"]), label: t!("Project") },
            AgentFile { path: join(cwd, &[".claude", "CLAUDE.md"]), label: t!("Project · .claude") },
            AgentFile { path: join(cwd, &["CLAUDE.local.md"]), label: t!("Local") },
        ]
    }

    fn user_scopes(&self, home: &str) -> Vec<AgentUserScope> {
        vec![AgentUserScope { id: "~/.claude".to_owned(), title: t!("Global"), root: join(home, &[".claude"]) }]
    }

    fn settings_files(&self, AgentRoots { home, cwd }: &AgentRoots) -> Vec<AgentFile> {
        vec![
            AgentFile { path: join(home, &[".claude", "settings.json"]), label: t!("User") },
            AgentFile { path: join(cwd, &[".claude", "settings.json"]), label: t!("Project") },
            AgentFile { path: join(cwd, &[".claude", "settings.local.json"]), label: t!("Local") },
        ]
    }
}

struct ClaudeMcp;

impl AgentMcp for ClaudeMcp {
    fn action(&self, _action: McpAction, _server: &str) -> Option<Vec<String>> {
        None
    }
}

struct ClaudeHistory;

impl AgentHistory for ClaudeHistory {
    fn search(&self, query: &str, options: HistorySearch) -> LocalFuture<Result<SessionSearchResult>> {
        let query = query.to_owned();
        rt::boxed(async move { Ok(search_claude_sessions(&query, &options).await) })
    }

    fn latest_in(&self, cwd: &str, options: &HistoryLatest) -> Result<Option<SessionHistoryEntry>> {
        Ok(latest_claude_session_in(cwd, options))
    }

    fn records(&self, place: &RecordPlace) -> Option<Rc<dyn SessionRecords>> {
        Some(claude_session_records(place))
    }
}

struct ClaudeUsage;

impl AgentUsage for ClaudeUsage {
    fn plan(&self) -> bool {
        true
    }

    fn ledgers(&self, place: &RecordPlace) -> Option<Rc<dyn TokenLedgers>> {
        Some(claude_token_ledgers(place))
    }
}

struct ClaudeAgent {
    options: ClaudeAgentOptions,
}

pub fn claude_agent(options: ClaudeAgentOptions) -> Rc<dyn AgentDefinition> {
    Rc::new(ClaudeAgent { options })
}

impl AgentDefinition for ClaudeAgent {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn label(&self) -> String {
        "Claude".to_owned()
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities { ultrathink_keyword: true }
    }

    fn gate(&self) -> &dyn AgentGateDialect {
        &ClaudeGate
    }

    fn login_hint(&self) -> String {
        t!("You need to sign in to Claude. Sign in from Terminal, then open it again.")
    }

    fn validate(&self, _spec: &AgentSessionSpec) -> Result<()> {
        Ok(())
    }

    fn command(&self, spec: &AgentSessionSpec) -> Result<AgentLaunchCommand> {
        Ok(claude_command(spec, &self.options, None))
    }

    fn connect(&self, spec: AgentSessionSpec, open: SessionOpen, transport: Option<Rc<dyn AgentTransport>>) -> Result<Rc<dyn AgentConnection>> {
        let (own, options) = (spec.clone(), self.options.clone());
        let command = Box::new(move |session: &ClaudeLaunchSession| claude_command(&own, &options, Some(session)));
        Ok(ClaudeConnection::new(ClaudeConnectionInit { spec, open, command, transport }))
    }

    fn places(&self) -> &dyn AgentPlaces {
        &ClaudePlaces
    }

    fn mcp(&self) -> &dyn AgentMcp {
        &ClaudeMcp
    }

    fn history(&self) -> Option<&dyn AgentHistory> {
        Some(&ClaudeHistory)
    }

    fn sessions(&self, home: &str) -> Rc<dyn SessionStore> {
        claude_session_store(home)
    }

    fn usage(&self) -> Option<&dyn AgentUsage> {
        Some(&ClaudeUsage)
    }

    fn extras(&self) -> Option<&dyn AgentExtras> {
        Some(&ClaudeExtras)
    }

    fn hooks(&self) -> Option<&dyn AgentHookDialect> {
        Some(&ClaudeHooks)
    }

    fn terminal(&self) -> Option<&dyn AgentTerminal> {
        Some(&ClaudeTerminal)
    }
}
