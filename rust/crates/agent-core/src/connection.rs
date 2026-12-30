use std::rc::Rc;

use agent_protocol::{
    BackgroundTaskUpdate, ElicitationRequest, ImageAttachment, McpAction, McpServerState, PermissionDecision, PermissionRequest, PlanUsage, PromptOrigin,
    SessionConfigOption, SessionMode, SessionUpdate, TurnUsage,
};
use jskit::rt::{AbortSignal, LocalFuture};
use jskit::{Result, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptFile {
    pub path: String,
    pub directory: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptInput {
    pub text: String,
    pub images: Vec<ImageAttachment>,
    pub files: Vec<PromptFile>,
    pub origin: Option<PromptOrigin>,
}

impl PromptInput {
    pub fn text(text: impl Into<String>) -> Self {
        PromptInput { text: text.into(), ..Default::default() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SessionOpen {
    New,
    Resume {
        #[serde(rename = "sessionID")]
        session_id: String,
        replay: bool,
    },
    Fork {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAbilities {
    pub fork: bool,
    pub steering: bool,
    pub deny_feedback: bool,
    pub side_question: bool,
    pub stop_task: bool,
    pub mcp_control: bool,
    pub task_output: bool,
    pub file_rewind: bool,
    pub reload: bool,
    pub inspect: bool,
    pub background: bool,
    pub rename: bool,
}

pub const NO_SESSION_ABILITIES: SessionAbilities = SessionAbilities {
    fork: false,
    steering: false,
    deny_feedback: false,
    side_question: false,
    stop_task: false,
    mcp_control: false,
    task_output: false,
    file_rewind: false,
    reload: false,
    inspect: false,
    background: false,
    rename: false,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedModes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    pub modes: Vec<SessionMode>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOpened {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<OpenedModes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Vec<SessionConfigOption>>,
    pub abilities: SessionAbilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnResult {
    pub stop_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
}

impl TurnResult {
    pub fn stopped(reason: impl Into<String>) -> Self {
        TurnResult { stop_reason: reason.into(), usage: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForkPoint {
    Cursor(String),
    Message(String),
    Turn(i64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedSession {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionClose {
    pub discard: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOptions {
    pub modes: Vec<SessionMode>,
    pub config_options: Vec<SessionConfigOption>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOutput {
    pub text: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRewind {
    pub can_rewind: bool,
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insertions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

string_enum! {
    pub enum AgentInspectTopic { Status = "status", Permissions = "permissions", Hooks = "hooks" }
    pub enum SteerOutcome { Injected = "injected", Idle = "idle" }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectRow {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectSection {
    pub title: String,
    pub rows: Vec<InspectRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadOutcome {
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AgentTurnEvent {
    Began,
    Ended {
        result: TurnResult,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<String>,
    },
}

pub trait AgentConnectionEvents {
    fn update(&self, update: SessionUpdate);
    fn permission(&self, request: PermissionRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>>;
    fn elicitation(&self, request: ElicitationRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>>;
    fn background_task(&self, _update: BackgroundTaskUpdate) {}
    fn mcp_servers(&self, _servers: Vec<McpServerState>) {}
    fn agent_turn(&self, _event: AgentTurnEvent) {}
    fn exited(&self, code: i32, stderr_tail: String);
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSignIn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub reconnects: bool,
}

pub trait AgentMcpControl {
    fn status(&self) -> LocalFuture<Result<Vec<McpServerState>>>;
    fn act(&self, action: McpAction, server: &str) -> LocalFuture<Result<()>>;
    fn sign_in(&self, _server: &str) -> Option<LocalFuture<Result<McpSignIn>>> {
        None
    }
    fn can_sign_in(&self) -> bool {
        false
    }
}

pub trait AgentSubagents {
    fn tool(&self) -> &str;
    fn transcripts(&self) -> LocalFuture<Result<Vec<Vec<SessionUpdate>>>>;
}

pub trait AgentConnection {
    fn is_running(&self) -> bool;
    fn start(&self, events: Rc<dyn AgentConnectionEvents>) -> Result<Option<u32>>;
    fn open(&self) -> LocalFuture<Result<SessionOpened>>;
    fn prompt(&self, input: PromptInput) -> LocalFuture<Result<TurnResult>>;
    fn steer(&self, input: PromptInput) -> LocalFuture<Result<SteerOutcome>>;
    fn cancel(&self);
    fn set_config(&self, config_id: &str, value: &str) -> LocalFuture<Result<Option<Vec<SessionConfigOption>>>>;
    fn list_sessions(&self, cwd: &str) -> LocalFuture<Result<Vec<ListedSession>>>;
    fn fork(&self, point: Option<ForkPoint>) -> LocalFuture<Result<SessionOpen>>;
    fn options(&self) -> LocalFuture<Result<AgentOptions>>;
    fn subagents(&self) -> Option<Rc<dyn AgentSubagents>> {
        None
    }
    fn side_question(&self, _question: &str) -> Option<LocalFuture<Result<Option<String>>>> {
        None
    }
    fn stop_task(&self, _task_id: &str) -> Option<LocalFuture<Result<()>>> {
        None
    }
    fn task_output(&self, _task_id: &str) -> Option<LocalFuture<Result<Option<TaskOutput>>>> {
        None
    }
    fn rewind_files(&self, _point: ForkPoint, _dry_run: bool) -> Option<LocalFuture<Result<FileRewind>>> {
        None
    }
    fn reload(&self) -> Option<LocalFuture<Result<ReloadOutcome>>> {
        None
    }
    fn inspect(&self, _topic: AgentInspectTopic) -> Option<LocalFuture<Result<Vec<InspectSection>>>> {
        None
    }
    fn send_to_background(&self, _tool_use_id: Option<&str>) -> Option<LocalFuture<Result<()>>> {
        None
    }
    fn rename(&self, _title: &str) -> Option<LocalFuture<Result<()>>> {
        None
    }
    fn plan_usage(&self) -> Option<LocalFuture<Result<PlanUsage>>> {
        None
    }
    fn mcp(&self) -> Option<Rc<dyn AgentMcpControl>> {
        None
    }
    fn close(&self, options: SessionClose) -> LocalFuture<Result<()>>;
    fn close_input(&self);
    fn signal(&self, signal: i32);
}
