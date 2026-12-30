mod agents;
pub mod coverage;

pub use agents::{AgentsOptions, create_agents};

pub use {httpkit, jskit, zodlite};

pub use agent_agy::{AgyAgentOptions, AgyExternalSession, agy_agent, agy_isolated_home, agy_workspace, live_agy_sessions, prepare_agy_workspace};
pub use agent_claude::{ClaudeAgentOptions, claude_agent};
pub use agent_local::{DEFAULT_LOCAL_MODEL_URL, LocalAgentOptions, LocalModelServers, LocalModelServersInit, local_agent, local_sessions_directory};

pub use agent_core::{
    AgentCliContext, AgentConnection, AgentConnectionEvents, AgentDefinition, AgentError, AgentErrorCode, AgentExtras, AgentFile, AgentGateDialect,
    AgentHistory, AgentHookDialect, AgentHookEdit, AgentHookItem, AgentHookNote, AgentHookReply, AgentInspectTopic, AgentLaunchCommand, AgentMcp,
    AgentMcpControl, AgentMcpServer, AgentOptions, AgentPlaces, AgentPluginAction, AgentPluginItem, AgentProcess, AgentReleaseNotes, AgentRoots,
    AgentSandboxState, AgentSessionSpec, AgentSkillItem, AgentSubagentItem, AgentSubagents, AgentTerminal, AgentTerminalPacks, AgentTransport,
    AgentTransportEvents, AgentTurnEvent, AgentUsage, AgentUserScope, AppTool, AppToolServer, BROWSER_GATE_TOOL, DoctorCommand, Env, FileRewind, ForkPoint,
    GATE_HOOK_TIMEOUT_SECONDS, GateCall, GateCommand, GateDecision, GateEntry, GateJudge, GateKind, HistoryLatest, HistorySearch, InspectRow, InspectSection,
    ListedSession, LocalFuture, McpHeader, McpSignIn, NO_SESSION_ABILITIES, OpenedModes, PromptFile, PromptInput, RecordPlace, ReleaseNoteLine, ReloadOutcome,
    SandboxChoice, SessionAbilities, SessionClose, SessionOpen, SessionOpened, SessionRecord, SessionRecordHead, SessionRecordTranscript, SessionRecordTurn,
    SessionRecords, SessionStore, SteerOutcome, SubagentDefinition, TaskOutput, TerminalPackRow, TerminalPackState, TerminalPackSync, ThinkingDisplay,
    TokenEvent, TokenFeed, TokenLedgerFile, TokenLedgers, ToolCall, ToolContent, ToolExtras, ToolResult, TurnResult, advertised_shape, agent_error_code,
    app_name, connection_error_text, create_tool_server, gate_hook_command, set_app_name, temp_cwd, tool, tool_error, tool_listing, tool_text, tool_with,
};

pub use agent_session::{
    AgentRunError, AgentRunErrorKind, AgentRunPlan, AgentRunRequest, AgentRunResult, AgentRunner, AgentSession, AgentSessionInit, AgentVersionStatus, Agents,
    AnnouncedCheck, AskTimeout, AutoAllow, BareConnect, BareInput, BareSpec, CatalogEntry, ElicitationPolicy, EndpointBase, ExecutableFinder, GateHooks,
    HeadlessRunner, HeadlessRunnerInit, IsLiveElsewhere, LiveSessionStartError, LiveSessionStartErrorKind, MCP_PATH, McpHttpEndpoints, ModelCatalog,
    ModelCatalogInit, ObservedAnswer, ObservedCompaction, ObservedNotice, ObservedQuestion, ObservedTool, ObservedTurn, OptionsProbe, PermissionPolicy,
    ProbeInput, PromptOutcome, PromptSettle, SessionClaims, SessionEvent, SessionHooks, SessionInteraction, SessionPolicy, SessionPreferences,
    SessionServerSwitch, SessionWiring, SessionWiringInput, TESTED_VERSIONS, ToolPolicy, TurnOrigin, VersionDrift, WiredSpec, ask_bare, bare_spec,
    compare_versions, mcp_server_of, observe_session, probe_agent_options, probe_plan_usage, tool_policy_decision, version_section, version_status,
    wire_session,
};

pub use agent_protocol as protocol;
pub use agent_protocol::*;
pub use agent_protocol::{t, tc};

#[cfg(feature = "testing")]
pub mod testing {
    pub use agent_agy::testing::*;
    pub use agent_session::testing::*;
}
