use std::collections::HashSet;
use std::rc::Rc;

use agent_protocol::{AgentCapabilities, AgentKind, LocalTokenUsage, McpAction, McpServerState, SessionHistoryEntry, SessionSearchResult};
use indexmap::IndexMap;
use jskit::rt::LocalFuture;
use jskit::{Result, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AgentConnection, AgentExtras, AgentLaunchCommand, AgentTransport, Env, GateCall, GateDecision, GateJudge, SessionOpen, SessionRecords, SessionStore,
    TokenLedgers,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMcpServer {
    pub name: String,
    pub url: String,
    pub headers: Vec<McpHeader>,
}

pub type GateCommand = Rc<dyn Fn(AgentKind) -> String>;

string_enum! {
    pub enum ThinkingDisplay { Summarized = "summarized", Omitted = "omitted" }
    pub enum TerminalPackState { Linked = "linked", Missing = "missing", Stale = "stale", Blocked = "blocked" }
}

#[derive(Clone)]
pub struct AgentSessionSpec {
    pub agent: AgentKind,
    pub cwd: String,
    pub env: Env,
    pub executable: String,
    pub system_prompt_append: Option<String>,
    pub packs: Vec<String>,
    pub mcp_servers: Vec<AgentMcpServer>,
    pub additional_directories: Vec<String>,
    pub gate_command: Option<GateCommand>,
    pub gate: Option<GateJudge>,
    pub isolated: bool,
    pub no_builtin_tools: bool,
    pub thinking_off: bool,
    pub thinking_display: Option<ThinkingDisplay>,
    pub bare: bool,
    pub persona: Option<String>,
    pub subagents: Option<IndexMap<String, SubagentDefinition>>,
    pub allowed_tools: Option<Vec<String>>,
    pub denied_tools: Option<Vec<String>>,
    pub skip_permissions: bool,
}

impl AgentSessionSpec {
    pub fn new(agent: AgentKind, cwd: impl Into<String>, executable: impl Into<String>) -> Self {
        AgentSessionSpec {
            agent,
            cwd: cwd.into(),
            env: Env::new(),
            executable: executable.into(),
            system_prompt_append: None,
            packs: Vec::new(),
            mcp_servers: Vec::new(),
            additional_directories: Vec::new(),
            gate_command: None,
            gate: None,
            isolated: false,
            no_builtin_tools: false,
            thinking_off: false,
            thinking_display: None,
            bare: false,
            persona: None,
            subagents: None,
            allowed_tools: None,
            denied_tools: None,
            skip_permissions: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentDefinition {
    pub description: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

pub trait AgentGateDialect {
    fn tool_name(&self, name: &str) -> String;
    fn call(&self, payload: &Value) -> Option<GateCall>;
    fn command(&self, input: &Value) -> Option<String>;
    fn output(&self, decision: Option<&GateDecision>) -> Value;
    fn hook_command(&self, command: &str) -> String;
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookReply {
    pub code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookEdit {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookNote {
    pub text: String,
    pub blocking: bool,
}

pub trait AgentHookDialect {
    fn edit(&self, payload: &Value) -> Option<AgentHookEdit>;
    fn conversation(&self, payload: &Value) -> Option<String>;
    fn after_edit(&self, note: Option<&AgentHookNote>) -> AgentHookReply;
    fn inject(&self, text: Option<&str>) -> AgentHookReply;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPackRow {
    pub name: String,
    pub state: TerminalPackState,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPackSync {
    pub rows: Vec<TerminalPackRow>,
    pub created: Vec<String>,
    pub removed: Vec<String>,
}

pub trait AgentTerminalPacks {
    fn present(&self, home: &str) -> bool;
    fn directory(&self, home: &str) -> String;
    fn status(&self, home: &str, packs: &[String], known: &[String]) -> Result<Vec<TerminalPackRow>>;
    fn sync(&self, home: &str, packs: &[String], known: &[String]) -> Result<TerminalPackSync>;
}

pub trait AgentTerminal {
    fn has_mcp_server(&self, home: &str, name: &str) -> Option<bool>;
    fn add_mcp_server(&self, name: &str, command: &[String]) -> Vec<String>;
    fn remove_mcp_hint(&self, name: &str) -> String;
    fn packs(&self) -> Option<&dyn AgentTerminalPacks> {
        None
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRoots {
    pub home: String,
    pub cwd: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUserScope {
    pub id: String,
    pub title: String,
    pub root: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFile {
    pub path: String,
    pub label: String,
}

pub trait AgentPlaces {
    fn instruction_files(&self, roots: &AgentRoots) -> Vec<AgentFile>;
    fn user_scopes(&self, home: &str) -> Vec<AgentUserScope>;
    fn settings_files(&self, roots: &AgentRoots) -> Vec<AgentFile>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentCliContext {
    pub executable: String,
    pub env: Env,
    pub cwd: String,
}

pub trait AgentMcp {
    fn list(&self, _context: &AgentCliContext) -> Option<LocalFuture<Result<Vec<McpServerState>>>> {
        None
    }
    fn action(&self, action: McpAction, server: &str) -> Option<Vec<String>>;
}

#[derive(Clone, Debug, Default)]
pub struct HistorySearch {
    pub home: String,
    pub limit: usize,
    pub projects_root: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryLatest {
    pub home: String,
    pub excluding: HashSet<String>,
    pub projects_root: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct RecordPlace {
    pub home: String,
    pub root: Option<String>,
}

pub trait AgentHistory {
    fn search(&self, query: &str, options: HistorySearch) -> LocalFuture<Result<SessionSearchResult>>;
    fn latest_in(&self, cwd: &str, options: &HistoryLatest) -> Result<Option<SessionHistoryEntry>>;
    fn records(&self, _place: &RecordPlace) -> Option<Rc<dyn SessionRecords>> {
        None
    }
}

pub trait AgentUsage {
    fn plan(&self) -> bool {
        false
    }
    fn local_tokens(&self, _home: &str, _now: Option<i64>) -> Option<Result<LocalTokenUsage>> {
        None
    }
    fn ledgers(&self, _place: &RecordPlace) -> Option<Rc<dyn TokenLedgers>> {
        None
    }
}

pub trait AgentDefinition {
    fn kind(&self) -> AgentKind;
    fn label(&self) -> String;
    fn capabilities(&self) -> AgentCapabilities;
    fn gate(&self) -> &dyn AgentGateDialect;
    fn login_hint(&self) -> String;
    fn validate(&self, spec: &AgentSessionSpec) -> Result<()>;
    fn command(&self, spec: &AgentSessionSpec) -> Result<AgentLaunchCommand>;
    fn connect(&self, spec: AgentSessionSpec, open: SessionOpen, transport: Option<Rc<dyn AgentTransport>>) -> Result<Rc<dyn AgentConnection>>;
    fn places(&self) -> &dyn AgentPlaces;
    fn mcp(&self) -> &dyn AgentMcp;
    fn history(&self) -> Option<&dyn AgentHistory> {
        None
    }
    fn sessions(&self, home: &str) -> Rc<dyn SessionStore>;
    fn usage(&self) -> Option<&dyn AgentUsage> {
        None
    }
    fn extras(&self) -> Option<&dyn AgentExtras> {
        None
    }
    fn hooks(&self) -> Option<&dyn AgentHookDialect> {
        None
    }
    fn terminal(&self) -> Option<&dyn AgentTerminal> {
        None
    }
}

pub fn gate_hook_command(definition: &dyn AgentDefinition, spec: &AgentSessionSpec) -> Option<String> {
    let command = spec.gate_command.as_ref()?;
    Some(definition.gate().hook_command(&command(definition.kind())))
}

pub const GATE_HOOK_TIMEOUT_SECONDS: u64 = 60;
