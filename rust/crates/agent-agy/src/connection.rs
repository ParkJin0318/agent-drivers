use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use agent_core::promise::{promise, run_now};
use agent_core::uri::{decode_uri, encode_uri};
use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentError, AgentErrorCode, AgentLaunchCommand, AgentMcpControl, AgentMcpServer, AgentOptions, AgentProcess,
    AgentSessionSpec, AgentSubagents, AgentTransport, FileRewind, ForkPoint, ListedSession, NO_SESSION_ABILITIES, OpenedModes, PromptInput, SessionAbilities,
    SessionClose, SessionOpen, SessionOpened, SteerOutcome, TurnResult,
};
use agent_protocol::{
    BackgroundTaskUpdate, JsonObject, McpAction, McpServerState, NoticeSeverity, PermissionDecision, PermissionOptionKind, PermissionRequest, PlanUsage,
    SESSION_MODE, SessionConfigChoice, SessionConfigOption, SessionMode, SessionUpdate, ToolStatus, jarr, jbool, jget, jint, jobj, jstr, jstring, t,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use indexmap::{IndexMap, IndexSet};
use jskit::rt::{self, Deferred, LocalFuture};
use jskit::{Error, Result, text, time};
use serde_json::{Value, json};

use crate::blanks::{AgyBlanks, BlankPeer};
use crate::flow::{AgyFlow, AgyFlowOptions, AgyFlowSink, FlowServer};
use crate::language_server::{AGY_CSRF_ENV, AgyLanguageServer, AgyLanguageServerInit};
use crate::paths::home_dir;
use crate::quota::agy_plan_usage;
use crate::stdio_client::{AgyStdioClient, AgyStdioHandlers, AgyStdioInitialize, is_auth_required, stdio_error_text};
use crate::stdio_decode::{
    AGY_SUBAGENT_TOOL, DecodedModes, decode_config_options, decode_elicitation, decode_modes, decode_permission_request, decode_session_update,
    decode_turn_usage, mode_to_agy, permission_outcome,
};
use crate::store::under_parent;
use crate::tool_result::{AgyToolResult, agy_step_result, is_session_mcp_tool, result_update};

pub trait AgyServer: FlowServer {
    fn available(&self, timeout_ms: Option<u64>) -> LocalFuture<bool>;
    fn streams(&self) -> bool {
        true
    }
}

type SubagentSessions = Rc<dyn Fn(&str) -> Vec<String>>;
type ToolResults = Rc<dyn Fn(&str) -> IndexMap<String, AgyToolResult>>;

pub struct AgyConnectionInit {
    pub spec: AgentSessionSpec,
    pub open: SessionOpen,
    pub command: AgentLaunchCommand,
    pub session_params: JsonObject,
    pub data_root: Option<String>,
    pub subagent_sessions: SubagentSessions,
    pub tool_results: Option<ToolResults>,
    pub transport: Option<Rc<dyn AgentTransport>>,
    pub language_server: Option<Rc<dyn AgyServer>>,
    pub blanks: Option<Rc<AgyBlanks>>,
}

impl AgyConnectionInit {
    pub fn new(spec: AgentSessionSpec, open: SessionOpen, command: AgentLaunchCommand) -> Self {
        AgyConnectionInit {
            spec,
            open,
            command,
            session_params: JsonObject::new(),
            data_root: None,
            subagent_sessions: Rc::new(|_| Vec::new()),
            tool_results: None,
            transport: None,
            language_server: None,
            blanks: None,
        }
    }
}

const USER_STEP: &str = "CORTEX_STEP_TYPE_USER_INPUT";
const PLANNER_STEP: &str = "CORTEX_STEP_TYPE_PLANNER_RESPONSE";
const ERROR_STEP: &str = "CORTEX_STEP_TYPE_ERROR_MESSAGE";
const STEP_DONE: &str = "CORTEX_STEP_STATUS_DONE";
const STEP_WAITING: &str = "CORTEX_STEP_STATUS_WAITING";

const SIDE_QUESTION_TIMEOUT_MS: i64 = 170_000;
const SIDE_QUESTION_POLL_MS: u64 = 400;
const BLANK_ATTACH_TIMEOUT_MS: u64 = 1_000;
const BLANK_DELETE_TIMEOUT_MS: u64 = 10_000;
const SIDE_QUESTION_DENIAL: &str = "Tools are not available in this side question. Answer from the conversation so far.";
const FLOW_ATTACH_TIMEOUT_MS: u64 = 5_000;
const PAST_CHILDREN_BUDGET_MS: u64 = 15_000;
const PROBE_DELETE_TIMEOUT_MS: u64 = 10_000;
const RESULT_READ_ATTEMPTS: usize = 5;
const RESULT_READ_RETRY_MS: u64 = 200;

fn file_uri_path(uri: Option<&str>) -> Option<String> {
    decode_uri(uri?.strip_prefix("file://")?).ok()
}

pub fn revert_preview(reply: &Value) -> FileRewind {
    let (mut files, mut removed, mut restored) = (Vec::new(), Vec::new(), Vec::new());
    let (mut insertions, mut deletions) = (0, 0);
    for preview in jarr(jget(reply, &["codeEditPreviews"])).into_iter().flatten() {
        let Some(path) = file_uri_path(jstr(jget(preview, &["fileUri"]))) else { continue };
        files.push(path.clone());
        match jstr(jget(preview, &["actionType"])) {
            Some("CODE_REVERT_ACTION_TYPE_DELETE") => removed.push(path),
            Some("CODE_REVERT_ACTION_TYPE_CREATE") => restored.push(path),
            _ => {}
        }
        for line in jarr(jget(preview, &["diff", "lines"])).into_iter().flatten() {
            match jstr(jget(line, &["type"])) {
                Some("UNIFIED_DIFF_LINE_TYPE_INSERT") => insertions += 1,
                Some("UNIFIED_DIFF_LINE_TYPE_DELETE") => deletions += 1,
                _ => {}
            }
        }
    }
    FileRewind {
        can_rewind: true,
        files,
        removed: (!removed.is_empty()).then_some(removed),
        restored: (!restored.is_empty()).then_some(restored),
        insertions: Some(insertions),
        deletions: Some(deletions),
        error: None,
    }
}

fn stdio_mcp_servers(servers: &[AgentMcpServer]) -> Vec<Value> {
    servers.iter().map(|server| json!({ "type": "http", "name": server.name, "url": server.url, "headers": server.headers })).collect()
}

pub fn stdio_prompt_blocks(input: &PromptInput) -> Vec<Value> {
    let mut blocks: Vec<Value> =
        input.images.iter().map(|image| json!({ "type": "image", "mimeType": image.media_type, "data": STANDARD.encode(&image.data) })).collect();
    if !text::trim(&input.text).is_empty() {
        blocks.push(json!({ "type": "text", "text": input.text }));
    }
    for file in &input.files {
        let name = file.path.split('/').rfind(|part| !part.is_empty()).unwrap_or(&file.path);
        let name = if file.directory { format!("{name}/") } else { name.to_owned() };
        blocks.push(json!({ "type": "resource_link", "uri": format!("file://{}", encode_uri(&file.path)), "name": name }));
    }
    if blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": "" }));
    }
    blocks
}

fn mcp_state(state: &Value) -> Option<McpServerState> {
    let name = jstring(jget(state, &["spec", "serverName"]))?;
    let raw = jstr(jget(state, &["status"])).unwrap_or("");
    let status = if jbool(jget(state, &["spec", "disabled"])) == Some(true) {
        "disabled".to_owned()
    } else {
        match raw {
            "MCP_SERVER_STATUS_READY" => "connected".to_owned(),
            "MCP_SERVER_STATUS_PENDING" => "pending".to_owned(),
            "MCP_SERVER_STATUS_ERROR" if jstr(jget(state, &["authUrl"])).is_some_and(|url| !url.is_empty()) => "needs-auth".to_owned(),
            "MCP_SERVER_STATUS_ERROR" => "failed".to_owned(),
            "MCP_SERVER_STATUS_DISABLED_BY_ADMIN" => "disabled".to_owned(),
            _ => raw.strip_prefix("MCP_SERVER_STATUS_").unwrap_or(raw).to_lowercase(),
        }
    };
    let place = match jstr(jget(state, &["spec", "command"])) {
        Some(command) => {
            let args = jarr(jget(state, &["spec", "args"])).into_iter().flatten().filter_map(Value::as_str);
            Some(std::iter::once(command).chain(args).collect::<Vec<_>>().join(" "))
        }
        None => jstring(jget(state, &["spec", "serverUrl"])).or_else(|| jstring(jget(state, &["spec", "url"]))),
    };
    let detail: Vec<String> = [place, jstring(jget(state, &["error"]))].into_iter().flatten().filter(|part| !part.is_empty()).collect();
    Some(McpServerState { name, status, detail: (!detail.is_empty()).then(|| detail.join(" · ")) })
}

const BYPASS_NAME: &str = "Bypass permissions";
const BYPASS_DESCRIPTION: &str = "Approve every tool call without asking.";

fn is_mode_option(option: &SessionConfigOption) -> bool {
    match option.category.as_deref() {
        Some(category) => category == "mode",
        None => option.id == "mode",
    }
}

fn listed_options(result: &Value) -> Option<Vec<SessionConfigOption>> {
    jget(result, &["configOptions"]).filter(|options| !options.is_null()).map(|options| decode_config_options(Some(options)))
}

fn tool_call_id(step: &Value) -> Option<&str> {
    jstr(jget(step, &["metadata", "toolCall", "id"]))
}

fn step_types(steps: &[Value]) -> Vec<&str> {
    steps.iter().map(|step| jstr(jget(step, &["type"])).unwrap_or("")).collect()
}

fn user_step(types: &[&str], turn: i64) -> Option<usize> {
    types.iter().enumerate().filter(|(_, kind)| **kind == USER_STEP).nth(usize::try_from(turn).ok()?).map(|(index, _)| index)
}

struct StepResult {
    index: i64,
    done: bool,
    result: Option<AgyToolResult>,
}

struct Inner {
    me: Weak<Inner>,
    init: AgyConnectionInit,
    client: RefCell<Option<Rc<AgyStdioClient>>>,
    events: RefCell<Option<Rc<dyn AgentConnectionEvents>>>,
    session_id: RefCell<Option<String>>,
    pid: Rc<Cell<Option<u32>>>,
    config_ids: RefCell<IndexSet<String>>,
    mode_config_ids: RefCell<IndexSet<String>>,
    child_loads: RefCell<HashMap<String, Rc<RefCell<Vec<SessionUpdate>>>>>,
    live_children: RefCell<HashMap<String, String>>,
    child_queue: RefCell<Deferred<()>>,
    flow: RefCell<Option<Rc<AgyFlow>>>,
    server: Option<Rc<dyn AgyServer>>,
    csrf: String,
    server_ready: Cell<bool>,
    initializing: RefCell<Option<Deferred<Result<AgyStdioInitialize>>>>,
    created: RefCell<Option<String>>,
    prompted: Cell<bool>,
    session_tool_calls: RefCell<HashSet<String>>,
    result_sought: RefCell<HashSet<String>>,
    replayed_calls: RefCell<HashMap<String, IndexSet<String>>>,
    replaying: RefCell<HashSet<String>>,
    result_floor: RefCell<HashMap<String, i64>>,
    bypassing: Cell<bool>,
    agy_mode: RefCell<Option<String>>,
}

struct Handlers {
    running: RefCell<Option<Rc<Inner>>>,
    connection: Weak<Inner>,
    events: Rc<dyn AgentConnectionEvents>,
}

impl AgyStdioHandlers for Handlers {
    fn update(&self, update: Option<&Value>, session_id: Option<&str>) {
        if let Some(connection) = self.connection.upgrade() {
            connection.received(self.events.as_ref(), update, session_id);
        }
    }

    fn permission(&self, params: Option<&Value>) -> LocalFuture<Result<Value>> {
        let cancelled = || rt::ready(Ok(permission_outcome(&PermissionDecision::Cancelled)));
        let (Some(request), Some(connection)) = (decode_permission_request(params), self.connection.upgrade()) else { return cancelled() };
        let mut asked = request.clone();
        if connection.bypassing.get() {
            asked.auto_approve = Some(true);
        }
        let conversation = jstring(jget(params, &["sessionId"]));
        let decided = self.events.permission(asked, None);
        rt::boxed(async move {
            let decision = decided.await?;
            connection.deliver_denial(conversation, &request, &decision).await;
            Ok(permission_outcome(&decision))
        })
    }

    fn elicitation(&self, params: Option<&Value>) -> LocalFuture<Result<Value>> {
        self.events.elicitation(decode_elicitation(params), None)
    }

    fn exited(&self, code: i32, stderr_tail: &str) {
        let connection = self.running.take();
        if let Some(connection) = &connection {
            connection.stop_flow();
            if let Some(blanks) = &connection.init.blanks {
                blanks.leave(&connection.peer());
            }
        }
        self.events.exited(code, stderr_tail.to_owned());
    }
}

struct FlowSink(Weak<Inner>);

impl AgyFlowSink for FlowSink {
    fn child(&self, conversation_id: &str, parent_tool_call_id: &str, historical: bool) {
        if let Some(connection) = self.0.upgrade() {
            connection.attach_child(conversation_id, parent_tool_call_id, historical);
        }
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        if let Some(events) = self.0.upgrade().and_then(|connection| connection.events()) {
            events.background_task(update);
        }
    }

    fn update(&self, update: SessionUpdate) {
        if let Some(connection) = self.0.upgrade() {
            connection.emit(update);
        }
    }

    fn down(&self) {
        if let Some(connection) = self.0.upgrade() {
            connection.live_children.borrow_mut().clear();
        }
    }
}

impl BlankPeer for Inner {
    fn forget(&self, conversation_id: &str) -> LocalFuture<Result<bool>> {
        let Some(connection) = self.me.upgrade() else { return rt::ready(Ok(false)) };
        let conversation_id = conversation_id.to_owned();
        promise(async move {
            if connection.session_id().as_ref() == Some(&conversation_id) {
                return Ok(true);
            }
            let Some(server) = connection.server.clone().filter(|_| connection.is_running()) else { return Ok(false) };
            if !server.available(Some(0)).await {
                return Ok(false);
            }
            delete_conversation(server.as_ref(), &conversation_id, BLANK_DELETE_TIMEOUT_MS).await;
            Ok(true)
        })
    }
}

async fn delete_conversation(server: &dyn AgyServer, conversation_id: &str, timeout_ms: u64) {
    let _ = server.call("DeleteCascadeTrajectory", json!({ "cascadeId": conversation_id }), Some(timeout_ms)).await;
}

impl Inner {
    fn events(&self) -> Option<Rc<dyn AgentConnectionEvents>> {
        self.events.borrow().clone()
    }

    fn emit(&self, update: SessionUpdate) {
        if let Some(events) = self.events() {
            events.update(update);
        }
    }

    fn client(&self) -> Option<Rc<AgyStdioClient>> {
        self.client.borrow().clone()
    }

    fn session_id(&self) -> Option<String> {
        self.session_id.borrow().clone()
    }

    fn flow(&self) -> Option<Rc<AgyFlow>> {
        self.flow.borrow().clone()
    }

    fn stop_flow(&self) {
        if let Some(flow) = self.flow() {
            flow.stop();
        }
    }

    fn peer(self: &Rc<Self>) -> Rc<dyn BlankPeer> {
        self.clone()
    }

    fn is_running(&self) -> bool {
        self.client().is_some_and(|client| client.is_running())
    }

    fn ready_server(&self, refusal: impl FnOnce() -> String) -> Result<(Rc<dyn AgyServer>, String)> {
        match (&self.server, self.session_id()) {
            (Some(server), Some(session_id)) if self.server_ready.get() => Ok((server.clone(), session_id)),
            _ => Err(AgentError::unsupported(refusal())),
        }
    }

    fn started_client(&self) -> Result<Rc<AgyStdioClient>> {
        self.client().ok_or_else(|| AgentError::closed(t!("The agent hasn't been started.")))
    }

    async fn server_available(&self) -> bool {
        match &self.server {
            Some(server) => server.available(None).await,
            None => false,
        }
    }

    fn start(self: &Rc<Self>, events: Rc<dyn AgentConnectionEvents>) -> Result<Option<u32>> {
        *self.events.borrow_mut() = Some(events.clone());
        let transport = self.init.transport.clone().unwrap_or_else(|| {
            let mut command = self.init.command.clone();
            command.env.insert(AGY_CSRF_ENV.to_owned(), self.csrf.clone());
            Rc::new(AgentProcess::new(command))
        });
        let handlers = Rc::new(Handlers { running: RefCell::new(Some(self.clone())), connection: Rc::downgrade(self), events });
        let client = AgyStdioClient::new(transport, handlers.clone(), None);
        *self.client.borrow_mut() = Some(client.clone());
        self.pid.set(client.start().inspect_err(|_| drop(handlers.running.take()))?);
        if let Some(blanks) = &self.init.blanks {
            blanks.join(&self.peer());
        }
        Ok(self.pid.get())
    }

    fn received(self: &Rc<Self>, events: &dyn AgentConnectionEvents, update: Option<&Value>, session_id: Option<&str>) {
        let own = self.session_id();
        if let (Some(conversation), Some(own)) = (session_id, &own)
            && conversation != own
        {
            let collecting = self.child_loads.borrow().get(conversation).cloned();
            if let Some(collecting) = collecting {
                let collected = decode_session_update(update);
                collecting.borrow_mut().push(collected.clone());
                self.watch_result(Some(conversation), &collected, true, None);
                return;
            }
            let parent = self.live_children.borrow().get(conversation).cloned();
            if let Some(parent) = parent
                && let Some(routed) = under_parent(decode_session_update(update), &parent)
            {
                events.update(routed.clone());
                self.watch_result(Some(conversation), &routed, self.is_replaying(conversation), Some(&parent));
            }
            return;
        }
        let Some(decoded) = self.with_bypass(decode_session_update(update)) else { return };
        let watched = matches!(decoded, SessionUpdate::ToolCall { .. }).then(|| decoded.clone());
        events.update(decoded);
        if let Some(watched) = watched {
            let conversation = session_id.map(str::to_owned).or_else(|| self.session_id());
            let replaying = conversation.as_deref().is_some_and(|conversation| self.is_replaying(conversation));
            self.watch_result(conversation.as_deref(), &watched, replaying, None);
        }
    }

    fn is_replaying(&self, conversation: &str) -> bool {
        self.replaying.borrow().contains(conversation)
    }

    fn modes_with_bypass(&self, decoded: DecodedModes) -> OpenedModes {
        let mut modes = decoded.modes;
        if !modes.iter().any(|mode| mode.id == SESSION_MODE.bypass) {
            modes.push(SessionMode { id: SESSION_MODE.bypass.to_owned(), name: BYPASS_NAME.to_owned(), description: Some(BYPASS_DESCRIPTION.to_owned()) });
        }
        OpenedModes { current: if self.bypassing.get() { Some(SESSION_MODE.bypass.to_owned()) } else { decoded.current }, modes }
    }

    fn options_with_bypass(&self, mut options: Vec<SessionConfigOption>) -> Vec<SessionConfigOption> {
        for option in options.iter_mut().filter(|option| is_mode_option(option)) {
            if !option.options.iter().any(|choice| choice.value == SESSION_MODE.bypass) {
                option.options.push(SessionConfigChoice {
                    value: SESSION_MODE.bypass.to_owned(),
                    name: BYPASS_NAME.to_owned(),
                    description: Some(BYPASS_DESCRIPTION.to_owned()),
                });
            }
            if self.bypassing.get() {
                option.current_value = SESSION_MODE.bypass.to_owned();
            }
        }
        options
    }

    fn with_bypass(&self, update: SessionUpdate) -> Option<SessionUpdate> {
        if self.init.spec.bare {
            return Some(update);
        }
        match update {
            SessionUpdate::ConfigOptions { options } => {
                self.note_agy_mode(&options);
                Some(SessionUpdate::ConfigOptions { options: self.options_with_bypass(options) })
            }
            SessionUpdate::Mode { mode_id } => {
                *self.agy_mode.borrow_mut() = Some(mode_id.clone());
                (!self.bypassing.get()).then_some(SessionUpdate::Mode { mode_id })
            }
            other => Some(other),
        }
    }

    fn note_agy_mode(&self, options: &[SessionConfigOption]) {
        if let Some(option) = options.iter().find(|option| is_mode_option(option)) {
            *self.agy_mode.borrow_mut() = Some(option.current_value.clone());
        }
    }

    async fn set_agy_mode(&self, client: &AgyStdioClient, session_id: &str, mode: &str) -> Result<Option<Vec<SessionConfigOption>>> {
        let config_id = self.mode_config_ids.borrow().first().cloned();
        let Some(config_id) = config_id else {
            client.set_mode(session_id, mode_to_agy(mode)).await?;
            *self.agy_mode.borrow_mut() = Some(mode.to_owned());
            return Ok(None);
        };
        let answered = client.set_config_option(session_id, &config_id, mode_to_agy(mode)).await?;
        *self.agy_mode.borrow_mut() = Some(mode.to_owned());
        Ok(listed_options(&answered))
    }

    async fn set_mode(&self, client: &AgyStdioClient, session_id: &str, mode: &str) -> Result<Option<Vec<SessionConfigOption>>> {
        let was = self.bypassing.get();
        let mut options = None;
        if mode == SESSION_MODE.bypass {
            let is_default = self.agy_mode.borrow().as_deref() == Some(SESSION_MODE.default);
            if !is_default {
                options = self.set_agy_mode(client, session_id, SESSION_MODE.default).await?;
            }
            self.bypassing.set(true);
        } else {
            self.bypassing.set(false);
            match self.set_agy_mode(client, session_id, mode).await {
                Ok(listed) => options = listed,
                Err(error) => {
                    let current = self.agy_mode.borrow().clone().filter(|_| was);
                    if let Some(mode_id) = current {
                        self.emit(SessionUpdate::Mode { mode_id });
                    }
                    return Err(error);
                }
            }
        }
        if self.mode_config_ids.borrow().is_empty() {
            self.emit(SessionUpdate::Mode { mode_id: mode.to_owned() });
        }
        Ok(options.map(|options| self.options_with_bypass(options)))
    }

    fn require(&self) -> Result<(Rc<AgyStdioClient>, String)> {
        self.client().zip(self.session_id()).ok_or_else(|| AgentError::closed(t!("The session isn't running.")))
    }

    fn request(&self, session_id: Option<&str>) -> Value {
        let spec = &self.init.spec;
        let mut request = json!({ "cwd": spec.cwd, "mcpServers": stdio_mcp_servers(&spec.mcp_servers) });
        for (key, value) in &self.init.session_params {
            request[key] = value.clone();
        }
        if let Some(session_id) = session_id {
            request["sessionId"] = session_id.into();
        }
        request
    }

    fn initialize(&self, client: &AgyStdioClient) -> Deferred<Result<AgyStdioInitialize>> {
        self.initializing.borrow_mut().get_or_insert_with(|| rt::start(client.initialize())).clone()
    }

    async fn open_session(&self, client: &AgyStdioClient) -> Result<(Option<String>, Value)> {
        let version = self.initialize(client).wait().await?.agent_version;
        let result = match &self.init.open {
            SessionOpen::New => client.new_session(self.request(None)).await?,
            SessionOpen::Fork { .. } => return Err(AgentError::unsupported(t!("This agent opens forks as resumed sessions."))),
            SessionOpen::Resume { session_id, replay: true } => {
                self.replaying.borrow_mut().insert(session_id.clone());
                client.load_session(self.request(Some(session_id)), None).await?
            }
            SessionOpen::Resume { session_id, replay: false } => client.resume_session(self.request(Some(session_id))).await?,
        };
        Ok((version, result))
    }

    async fn open(self: Rc<Self>) -> Result<SessionOpened> {
        let client = self.started_client()?;
        let opened = self.open_session(&client).await;
        let (resumed, replayed) = match &self.init.open {
            SessionOpen::Resume { session_id, replay } => (Some(session_id.clone()), *replay),
            _ => (None, false),
        };
        if let Some(session_id) = &resumed {
            self.replaying.borrow_mut().remove(session_id);
        }
        let (agent_version, result) = opened.map_err(opening_error)?;
        let session_id = jstring(jget(&result, &["sessionId"]))
            .or(resumed)
            .ok_or_else(|| AgentError::new(AgentErrorCode::Rejected, t!("The agent didn't return a session id.")))?;
        *self.session_id.borrow_mut() = Some(session_id.clone());
        if self.init.open == SessionOpen::New {
            *self.created.borrow_mut() = Some(session_id.clone());
        }
        let bare = self.init.spec.bare;
        let listed = listed_options(&result);
        let options = listed.as_deref().unwrap_or_default();
        *self.config_ids.borrow_mut() = options.iter().map(|option| option.id.clone()).collect();
        *self.mode_config_ids.borrow_mut() = options.iter().filter(|option| is_mode_option(option)).map(|option| option.id.clone()).collect();
        let decoded = jget(&result, &["modes"]).filter(|modes| !modes.is_null()).map(|modes| decode_modes(Some(modes)));
        *self.agy_mode.borrow_mut() = decoded.as_ref().and_then(|modes| modes.current.clone());
        self.note_agy_mode(options);
        let strays = self.agy_mode.borrow().as_deref().is_some_and(|mode| mode != SESSION_MODE.default);
        if self.bypassing.get() && strays && self.set_agy_mode(&client, &session_id, SESSION_MODE.default).await.is_err() {
            self.bypassing.set(false);
        }
        let config_options = listed.map(|listed| if bare { listed } else { self.options_with_bypass(listed) });
        self.server_ready.set(!bare && self.server_available().await);
        if let Some(blanks) = &self.init.blanks {
            drop(blanks.settle(&self.peer()));
        }
        for update in self.fill_replayed(&session_id, None).await {
            self.emit(update);
        }
        if self.server_ready.get() {
            self.start_flow(&session_id, replayed).await;
        }
        let ready = self.server_ready.get();
        Ok(SessionOpened {
            session_id,
            agent_version,
            abilities: SessionAbilities {
                fork: ready,
                mcp_control: ready,
                deny_feedback: ready,
                side_question: ready,
                file_rewind: ready,
                rename: ready,
                stop_task: ready && self.flow().is_some_and(|flow| flow.live()),
                ..NO_SESSION_ABILITIES
            },
            modes: decoded.map(|modes| if bare { OpenedModes { current: modes.current, modes: modes.modes } } else { self.modes_with_bypass(modes) }),
            config_options,
        })
    }

    async fn start_flow(self: &Rc<Self>, session_id: &str, replayed: bool) {
        let Some(server) = self.server.clone().filter(|server| server.streams()) else { return };
        let flow = AgyFlow::new(server, Rc::new(FlowSink(self.me.clone())), AgyFlowOptions { past: replayed, ..Default::default() });
        *self.flow.borrow_mut() = Some(flow.clone());
        if !flow.start(session_id, FLOW_ATTACH_TIMEOUT_MS).await {
            *self.flow.borrow_mut() = None;
            self.live_children.borrow_mut().clear();
            return;
        }
        let queue = self.child_queue.borrow().clone();
        rt::within(PAST_CHILDREN_BUDGET_MS, queue.ended()).await;
    }

    fn attach_child(self: &Rc<Self>, conversation_id: &str, parent: &str, historical: bool) {
        if self.live_children.borrow().contains_key(conversation_id) || self.session_id().as_deref() == Some(conversation_id) {
            return;
        }
        self.live_children.borrow_mut().insert(conversation_id.to_owned(), parent.to_owned());
        if let Some(flow) = self.flow() {
            flow.watch_child(conversation_id, historical);
        }
        let queued = self.child_queue.borrow().clone();
        let (connection, conversation_id, parent) = (self.clone(), conversation_id.to_owned(), parent.to_owned());
        *self.child_queue.borrow_mut() = rt::start(async move {
            queued.ended().await;
            let Some(client) = connection.client().filter(|client| client.is_running()) else { return };
            connection.replaying.borrow_mut().insert(conversation_id.clone());
            let _ = client.load_session(connection.child_request(&conversation_id), Some(60_000)).await;
            connection.replaying.borrow_mut().remove(&conversation_id);
            for update in connection.fill_replayed(&conversation_id, Some(&parent)).await {
                connection.emit(update);
            }
        });
    }

    fn child_request(&self, conversation_id: &str) -> Value {
        json!({ "sessionId": conversation_id, "cwd": self.init.spec.cwd, "mcpServers": [] })
    }

    fn watch_result(self: &Rc<Self>, conversation_id: Option<&str>, update: &SessionUpdate, replaying: bool, parent: Option<&str>) {
        let (SessionUpdate::ToolCall { update: call, .. }, Some(conversation_id)) = (update, conversation_id) else { return };
        let id = &call.tool_call_id;
        if call.name.as_deref().is_some_and(is_session_mcp_tool) {
            self.session_tool_calls.borrow_mut().insert(id.clone());
        }
        if call.status != Some(ToolStatus::Completed) || !self.session_tool_calls.borrow().contains(id) || self.result_sought.borrow().contains(id) {
            return;
        }
        if call.text.is_some() || call.raw_output.is_some() || call.images.is_some() {
            return;
        }
        self.result_sought.borrow_mut().insert(id.clone());
        if replaying {
            self.replayed_calls.borrow_mut().entry(conversation_id.to_owned()).or_default().insert(id.clone());
            return;
        }
        run_now(self.clone().fill_live(conversation_id.to_owned(), id.clone(), parent.map(str::to_owned)));
    }

    async fn step_results(&self, server: &dyn AgyServer, conversation_id: &str, from: Option<i64>) -> Result<IndexMap<String, StepResult>> {
        let steps = self.steps(server, conversation_id, from, 30_000).await?;
        Ok(steps
            .iter()
            .enumerate()
            .filter_map(|(position, step)| {
                let found = StepResult {
                    index: from.unwrap_or(0) + position as i64,
                    done: jstr(jget(step, &["status"])) == Some(STEP_DONE),
                    result: agy_step_result(Some(step)),
                };
                Some((tool_call_id(step)?.to_owned(), found))
            })
            .collect())
    }

    async fn fill_live(self: Rc<Self>, conversation_id: String, tool_call_id: String, parent: Option<String>) {
        let Some(server) = self.server.clone().filter(|_| self.server_ready.get()) else { return };
        for attempt in 0..RESULT_READ_ATTEMPTS {
            if attempt > 0 {
                rt::sleep(RESULT_READ_RETRY_MS).await;
            }
            if !self.is_running() {
                return;
            }
            let known = self.flow().and_then(|flow| flow.step_index(&conversation_id, &tool_call_id));
            let from = known.or_else(|| self.result_floor.borrow().get(&conversation_id).copied());
            let Ok(mut found) = self.step_results(server.as_ref(), &conversation_id, from).await else { return };
            let Some(step) = found.swap_remove(&tool_call_id) else { continue };
            {
                let mut floors = self.result_floor.borrow_mut();
                let floor = floors.entry(conversation_id.clone()).or_insert(0);
                *floor = step.index.max(*floor);
            }
            if let Some(result) = step.result {
                let update = Box::new(result_update(&tool_call_id, result, parent.as_deref()));
                self.emit(SessionUpdate::ToolCall { created: false, update });
                return;
            }
            if step.done {
                return;
            }
        }
    }

    async fn fill_replayed(&self, conversation_id: &str, parent: Option<&str>) -> Vec<SessionUpdate> {
        let waiting = self.replayed_calls.borrow_mut().remove(conversation_id).unwrap_or_default();
        if waiting.is_empty() {
            return Vec::new();
        }
        let mut results = self.init.tool_results.as_ref().map(|read| read(conversation_id)).unwrap_or_default();
        let server = self.server.clone().filter(|_| self.server_ready.get() && waiting.iter().any(|id| !results.contains_key(id)));
        if let Some(server) = server
            && let Ok(steps) = self.step_results(server.as_ref(), conversation_id, None).await
        {
            for (id, step) in steps {
                if let Some(result) = step.result {
                    results.entry(id).or_insert(result);
                }
            }
        }
        waiting
            .iter()
            .filter_map(|id| {
                let update = Box::new(result_update(id, results.get(id)?.clone(), parent));
                Some(SessionUpdate::ToolCall { created: false, update })
            })
            .collect()
    }

    async fn steps(&self, server: &dyn AgyServer, cascade_id: &str, from: Option<i64>, timeout_ms: u64) -> Result<Vec<Value>> {
        let mut request = json!({ "cascadeId": cascade_id });
        if let Some(from) = from.filter(|from| *from > 0) {
            request["stepOffset"] = from.into();
        }
        let mut reply = server.call("GetCascadeTrajectorySteps", request, Some(timeout_ms)).await?;
        Ok(match reply.get_mut("steps").map(Value::take) {
            Some(Value::Array(steps)) => steps,
            _ => Vec::new(),
        })
    }

    async fn deny_step(&self, server: &dyn AgyServer, cascade_id: &str, instruction: &str, call_id: Option<&str>, from: Option<i64>) -> Result<bool> {
        let steps = self.steps(server, cascade_id, from, 60_000).await?;
        let waiting = |step: &Value| jstr(jget(step, &["status"])) == Some(STEP_WAITING) && tool_call_id(step) == call_id;
        let Some(position) = steps.iter().rposition(waiting) else { return Ok(false) };
        let step = &steps[position];
        if jobj(jget(step, &["requestedInteraction", "permission"])).is_none() {
            return Ok(false);
        }
        let info = jget(step, &["metadata", "sourceTrajectoryStepInfo"]);
        let mut interaction = JsonObject::new();
        if let Some(trajectory_id) = jstr(jget(info, &["trajectoryId"])) {
            interaction.insert("trajectoryId".to_owned(), trajectory_id.into());
        }
        let step_index = jint(jget(info, &["stepIndex"])).unwrap_or(from.unwrap_or(0) + position as i64);
        interaction.insert("stepIndex".to_owned(), step_index.into());
        interaction.insert("permission".to_owned(), json!({ "allow": false, "userDenyInstruction": instruction }));
        server.call("HandleCascadeUserInteraction", json!({ "cascadeId": cascade_id, "interaction": interaction }), Some(30_000)).await?;
        Ok(true)
    }

    async fn deliver_denial(&self, cascade_id: Option<String>, request: &PermissionRequest, decision: &PermissionDecision) {
        let PermissionDecision::Selected { option_id, feedback } = decision else { return };
        let feedback = text::trim(feedback.as_deref().unwrap_or(""));
        let rejects = request
            .options
            .iter()
            .find(|option| option.option_id == *option_id)
            .is_some_and(|option| matches!(option.kind, PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways));
        if feedback.is_empty() || !rejects {
            return;
        }
        let mut delivered = false;
        if let (Some(server), Some(target), true) = (&self.server, cascade_id.or_else(|| self.session_id()), self.server_ready.get()) {
            let from = self.flow().and_then(|flow| flow.step_index(&target, &request.tool_use_id));
            delivered = self.deny_step(server.as_ref(), &target, feedback, Some(&request.tool_use_id), from).await.unwrap_or(false);
        }
        if !delivered {
            self.emit(SessionUpdate::Notice {
                severity: NoticeSeverity::Warning,
                title: t!("Couldn't pass the denial reason to the agent"),
                description: Some(text::slice(feedback, 0, 300).to_owned()),
            });
        }
    }

    async fn options(self: Rc<Self>) -> Result<AgentOptions> {
        let client = self.started_client()?;
        self.initialize(&client).wait().await?;
        let result = client.new_session(self.request(None)).await?;
        if let Some(session_id) = jstr(jget(&result, &["sessionId"])) {
            let attached = self.server_available().await;
            self.discard_probe(&client, session_id, attached).await;
        }
        Ok(AgentOptions {
            modes: self.modes_with_bypass(decode_modes(jget(&result, &["modes"]))).modes,
            config_options: self.options_with_bypass(decode_config_options(jget(&result, &["configOptions"]))),
        })
    }

    async fn discard_probe(&self, client: &AgyStdioClient, session_id: &str, attached: bool) {
        if let Some(server) = self.server.as_ref().filter(|_| attached) {
            delete_conversation(server.as_ref(), session_id, PROBE_DELETE_TIMEOUT_MS).await;
        }
        client.close_session(session_id).await;
    }

    async fn prompt(self: Rc<Self>, input: PromptInput) -> Result<TurnResult> {
        let (client, session_id) = self.require()?;
        self.prompted.set(true);
        let result = client.prompt(&session_id, stdio_prompt_blocks(&input)).await.map_err(rejected)?;
        Ok(TurnResult { usage: decode_turn_usage(result.usage.as_ref()), stop_reason: result.stop_reason })
    }

    async fn set_config(self: Rc<Self>, config_id: String, value: String) -> Result<Option<Vec<SessionConfigOption>>> {
        let (client, session_id) = self.require()?;
        let is_mode = self.mode_config_ids.borrow().contains(&config_id) || (config_id == "mode" && !self.config_ids.borrow().contains(&config_id));
        if is_mode {
            return self.set_mode(&client, &session_id, &value).await.map_err(rejected);
        }
        let result = client.set_config_option(&session_id, &config_id, &value).await.map_err(rejected)?;
        Ok(listed_options(&result).map(|options| self.options_with_bypass(options)))
    }

    async fn fork(self: Rc<Self>, point: Option<ForkPoint>) -> Result<SessionOpen> {
        let (server, session_id) = self.ready_server(|| t!("This session can't fork the conversation."))?;
        let turn = match point {
            None => None,
            Some(ForkPoint::Turn(turn)) => Some(turn),
            Some(_) => return Err(AgentError::unsupported(t!("This agent can only fork by the position of your turns."))),
        };
        let steps = self.steps(server.as_ref(), &session_id, None, 60_000).await?;
        let types = step_types(&steps);
        let end = match turn {
            None => types.len(),
            Some(turn) => user_step(&types, turn).ok_or_else(|| AgentError::new(AgentErrorCode::NotFound, t!("Couldn't find the point to fork from.")))?,
        };
        let at = types[..end]
            .iter()
            .rposition(|kind| *kind != USER_STEP)
            .ok_or_else(|| AgentError::new(AgentErrorCode::NotFound, t!("There's no conversation before the fork point.")))?;
        let session_id = self.copy_up_to(server.as_ref(), &session_id, at, types.len() - 1).await?;
        Ok(SessionOpen::Resume { session_id, replay: true })
    }

    async fn copy_up_to(&self, server: &dyn AgyServer, session_id: &str, at: usize, last: usize) -> Result<String> {
        let request = json!({ "sourceCascadeId": session_id, "forkAtStepIndex": at, "targetForkWorkspace": "FORK_TARGET_CURRENT_WORKSPACE" });
        let refusal = match server.call("ForkConversation", request, Some(60_000)).await {
            Ok(forked) => match jstring(jget(&forked, &["newCascadeId"])) {
                Some(id) => return Ok(id),
                None => AgentError::new(AgentErrorCode::Rejected, t!("The agent didn't return the fork's session id.")),
            },
            Err(error) => error,
        };
        let request = json!({
            "baseTrajectoryIdentifier": { "cascadeId": session_id }, "source": "CORTEX_TRAJECTORY_SOURCE_CLI",
            "workspaceUris": [format!("file://{}", encode_uri(&self.init.spec.cwd))],
        });
        let started = server.call("StartCascade", request, Some(60_000)).await.ok();
        let Some(copy) = started.and_then(|started| jstring(jget(&started, &["cascadeId"]))) else { return Err(refusal) };
        if at < last {
            let request = json!({ "cascadeId": copy, "stepIndex": at, "conversationOnly": true });
            if server.call("RevertToCascadeStep", request, Some(120_000)).await.is_err() {
                delete_conversation(server, &copy, 30_000).await;
                return Err(refusal);
            }
        }
        Ok(copy)
    }

    async fn side_question(self: Rc<Self>, question: String) -> Result<Option<String>> {
        let (server, session_id) = self.ready_server(|| t!("This session can't take side questions."))?;
        let request = json!({
            "baseTrajectoryIdentifier": { "cascadeId": session_id }, "trajectoryType": "CORTEX_TRAJECTORY_TYPE_SIDE_QUESTION",
            "source": "CORTEX_TRAJECTORY_SOURCE_CLI",
        });
        let started = server.call("StartCascade", request, Some(60_000)).await?;
        let side = jstring(jget(&started, &["cascadeId"]))
            .ok_or_else(|| AgentError::new(AgentErrorCode::Rejected, t!("The agent couldn't open a side conversation.")))?;
        let answer = self.side_answer(server.as_ref(), &side, &question).await;
        delete_conversation(server.as_ref(), &side, 30_000).await;
        answer
    }

    async fn side_answer(&self, server: &dyn AgyServer, side: &str, question: &str) -> Result<Option<String>> {
        let base = self.steps(server, side, None, 60_000).await?.len() as i64;
        let request = json!({ "cascadeId": side, "items": [{ "text": question }] });
        server.call("SendUserCascadeMessage", request, Some(60_000)).await?;
        let deadline = time::now_ms() + SIDE_QUESTION_TIMEOUT_MS;
        let mut denied = HashSet::new();
        loop {
            rt::sleep(SIDE_QUESTION_POLL_MS).await;
            let tail = self.steps(server, side, Some(base), 60_000).await?;
            let last = tail.last();
            match jstr(jget(last, &["type"])) {
                Some(PLANNER_STEP)
                    if jstr(jget(last, &["status"])) == Some(STEP_DONE)
                        && jarr(jget(last, &["plannerResponse", "toolCalls"])).is_none_or(|calls| calls.is_empty()) =>
                {
                    return Ok(jstring(jget(last, &["plannerResponse", "response"])).filter(|text| !text::trim(text).is_empty()));
                }
                Some(ERROR_STEP) => {
                    let message = jstring(jget(last, &["errorMessage", "error", "userErrorMessage"]));
                    return Err(AgentError::new(AgentErrorCode::Rejected, message.unwrap_or_else(|| t!("The side question ended with an error."))));
                }
                _ => {}
            }
            for (position, step) in tail.iter().enumerate() {
                let waits = jstr(jget(step, &["status"])) == Some(STEP_WAITING) && jobj(jget(step, &["requestedInteraction"])).is_some();
                if !waits || !denied.insert(position) {
                    continue;
                }
                if !self.deny_step(server, side, SIDE_QUESTION_DENIAL, tool_call_id(step), Some(base)).await? {
                    return Err(AgentError::new(AgentErrorCode::Rejected, t!("The side question stopped to wait for your answer.")));
                }
            }
            if time::now_ms() >= deadline {
                return Err(AgentError::new(AgentErrorCode::Timeout, t!("The side question's answer didn't arrive in time.")));
            }
        }
    }

    async fn stop_task(self: Rc<Self>, task_id: String) -> Result<()> {
        let (server, session_id) = self.ready_server(|| t!("This session can't stop tasks one by one."))?;
        let index = self
            .flow()
            .and_then(|flow| flow.step_index(&session_id, task_id.strip_prefix("tool:").unwrap_or(&task_id)))
            .ok_or_else(|| AgentError::new(AgentErrorCode::NotFound, t!("Couldn't find that task's step.")))?;
        server.call("CancelCascadeSteps", json!({ "cascadeId": session_id, "stepIndices": [index] }), Some(30_000)).await?;
        Ok(())
    }

    async fn rename(self: Rc<Self>, title: String) -> Result<()> {
        let (server, session_id) = self.ready_server(|| t!("This session can't save the title to the agent's history."))?;
        let request = json!({ "cascadeIds": [session_id], "annotations": { "title": title }, "mergeAnnotations": true });
        server.call("UpdateConversationAnnotations", request, Some(30_000)).await?;
        Ok(())
    }

    async fn open_probe(&self, client: &AgyStdioClient) -> Result<Option<String>> {
        self.initialize(client).wait().await?;
        Ok(jstring(jget(&client.new_session(self.request(None)).await?, &["sessionId"])))
    }

    async fn plan_usage(self: Rc<Self>) -> Result<PlanUsage> {
        let (Some(server), Some(client)) = (self.server.clone(), self.client()) else {
            return Err(AgentError::unsupported(t!("This connection can't read plan limits.")));
        };
        let probe = match self.session_id() {
            Some(_) => None,
            None => self.open_probe(&client).await.map_err(opening_error)?,
        };
        let attached = server.available(None).await;
        let usage = if attached {
            server.call("RetrieveUserQuotaSummary", json!({}), Some(30_000)).await.map(|reply| agy_plan_usage(&reply, time::now_ms()))
        } else {
            Err(AgentError::unsupported(t!("Couldn't connect to the agy server.")))
        };
        if let Some(probe) = probe {
            self.discard_probe(&client, &probe, attached).await;
        }
        usage
    }

    async fn rewind_files(self: Rc<Self>, point: ForkPoint, dry_run: bool) -> Result<FileRewind> {
        let (server, session_id) = self.ready_server(|| t!("This session can't rewind files."))?;
        let ForkPoint::Turn(turn) = point else {
            return Err(AgentError::unsupported(t!("This agent can only rewind by the position of your turns.")));
        };
        let steps = self.steps(server.as_ref(), &session_id, None, 60_000).await?;
        let types = step_types(&steps);
        let Some(user) = user_step(&types, turn) else {
            return Ok(FileRewind { error: Some(t!("Couldn't find the point to rewind to.")), ..Default::default() });
        };
        let preview = revert_preview(&server.call("GetRevertPreview", json!({ "cascadeId": session_id, "stepIndex": user }), Some(60_000)).await?);
        if dry_run || preview.files.is_empty() {
            return Ok(preview);
        }
        let Some(at) = types.iter().rposition(|kind| *kind != USER_STEP).filter(|at| *at >= user) else {
            return Ok(FileRewind { can_rewind: true, ..Default::default() });
        };
        let copy = self.copy_up_to(server.as_ref(), &session_id, at, types.len() - 1).await?;
        let reverted = server.call("RevertToCascadeStep", json!({ "cascadeId": copy, "stepIndex": user }), Some(120_000)).await;
        delete_conversation(server.as_ref(), &copy, 30_000).await;
        let reverted = reverted?;
        let files = jarr(jget(&reverted, &["metadata", "revertedUris"])).into_iter().flatten().filter_map(|uri| file_uri_path(jstr(uri))).collect();
        Ok(FileRewind { files, ..preview })
    }

    async fn transcripts(self: Rc<Self>) -> Result<Vec<Vec<SessionUpdate>>> {
        let (Some(client), Some(session_id)) = (self.client(), self.session_id()) else { return Ok(Vec::new()) };
        let mut transcripts = Vec::new();
        for child in (self.init.subagent_sessions)(&session_id) {
            if !client.is_running() {
                break;
            }
            let updates = Rc::new(RefCell::new(Vec::new()));
            self.child_loads.borrow_mut().insert(child.clone(), updates.clone());
            let _ = client.load_session(self.child_request(&child), Some(30_000)).await;
            self.child_loads.borrow_mut().remove(&child);
            let filled = self.fill_replayed(&child, None).await;
            let mut updates = updates.take();
            updates.extend(filled);
            transcripts.push(updates);
        }
        Ok(transcripts)
    }

    async fn close(self: Rc<Self>, options: SessionClose) -> Result<()> {
        self.stop_flow();
        let (Some(client), Some(session_id)) = (self.client(), self.session_id()) else { return Ok(()) };
        let blank = options.discard && self.created.borrow().as_ref() == Some(&session_id) && !self.prompted.get();
        if blank {
            self.discard_blank(&session_id).await;
        }
        client.close_session(&session_id).await;
        Ok(())
    }

    async fn discard_blank(self: &Rc<Self>, session_id: &str) {
        let Some(server) = self.server.clone() else { return };
        if !server.available(Some(BLANK_ATTACH_TIMEOUT_MS)).await {
            return;
        }
        if !self.steps(server.as_ref(), session_id, None, BLANK_DELETE_TIMEOUT_MS).await.is_ok_and(|steps| steps.is_empty()) {
            return;
        }
        let request = json!({ "cascadeId": session_id });
        if server.call("DeleteCascadeTrajectory", request, Some(BLANK_DELETE_TIMEOUT_MS)).await.is_err() {
            return;
        }
        if let Some(blanks) = &self.init.blanks {
            blanks.discarded(session_id, &self.peer()).await;
        }
    }
}

fn rejected(error: Error) -> Error {
    AgentError::new(AgentErrorCode::Rejected, stdio_error_text(&error))
}

fn opening_error(error: Error) -> Error {
    if is_auth_required(&error) { AgentError::auth_required() } else { rejected(error) }
}

struct TurnEndSubagents(Rc<Inner>);

impl AgentSubagents for TurnEndSubagents {
    fn tool(&self) -> &str {
        AGY_SUBAGENT_TOOL
    }

    fn transcripts(&self) -> LocalFuture<Result<Vec<Vec<SessionUpdate>>>> {
        promise(self.0.clone().transcripts())
    }
}

struct McpControl(Rc<dyn AgyServer>);

impl AgentMcpControl for McpControl {
    fn status(&self) -> LocalFuture<Result<Vec<McpServerState>>> {
        let server = self.0.clone();
        promise(async move {
            let reply = server.call("GetMcpServerStates", json!({}), None).await?;
            Ok(jarr(jget(&reply, &["states"])).into_iter().flatten().filter_map(mcp_state).collect())
        })
    }

    fn act(&self, action: McpAction, name: &str) -> LocalFuture<Result<()>> {
        let (method, request) = match action {
            McpAction::Reconnect => ("RefreshMcpServers", json!({ "serverName": name })),
            _ => ("ToggleMcpServer", json!({ "serverName": name, "enabled": action == McpAction::Enable })),
        };
        let server = self.0.clone();
        promise(async move { server.call(method, request, Some(60_000)).await.map(drop) })
    }
}

pub struct AgyConnection(Rc<Inner>);

impl AgyConnection {
    pub fn new(init: AgyConnectionInit) -> Rc<Self> {
        let csrf = uuid::Uuid::new_v4().to_string();
        let pid = Rc::new(Cell::new(None));
        let server = init.language_server.clone().or_else(|| {
            if init.transport.is_some() {
                return None;
            }
            let own_pid = pid.clone();
            let server: Rc<dyn AgyServer> = Rc::new(AgyLanguageServer::new(AgyLanguageServerInit {
                csrf: csrf.clone(),
                home: home_dir(&init.spec.env),
                pid: Rc::new(move || own_pid.get()),
                data_root: init.data_root.clone(),
            }));
            Some(server)
        });
        Rc::new(AgyConnection(Rc::new_cyclic(|me| Inner {
            me: me.clone(),
            bypassing: Cell::new(init.spec.skip_permissions && !init.spec.bare),
            init,
            client: RefCell::default(),
            events: RefCell::default(),
            session_id: RefCell::default(),
            pid,
            config_ids: RefCell::default(),
            mode_config_ids: RefCell::default(),
            child_loads: RefCell::default(),
            live_children: RefCell::default(),
            child_queue: RefCell::new(Deferred::resolved(())),
            flow: RefCell::default(),
            server,
            csrf,
            server_ready: Cell::new(false),
            initializing: RefCell::default(),
            created: RefCell::default(),
            prompted: Cell::new(false),
            session_tool_calls: RefCell::default(),
            result_sought: RefCell::default(),
            replayed_calls: RefCell::default(),
            replaying: RefCell::default(),
            result_floor: RefCell::default(),
            agy_mode: RefCell::default(),
        })))
    }

    pub fn forget(&self, conversation_id: &str) -> LocalFuture<Result<bool>> {
        self.0.forget(conversation_id)
    }
}

impl AgentConnection for AgyConnection {
    fn is_running(&self) -> bool {
        self.0.is_running()
    }

    fn start(&self, events: Rc<dyn AgentConnectionEvents>) -> Result<Option<u32>> {
        self.0.start(events)
    }

    fn open(&self) -> LocalFuture<Result<SessionOpened>> {
        promise(self.0.clone().open())
    }

    fn prompt(&self, input: PromptInput) -> LocalFuture<Result<TurnResult>> {
        promise(self.0.clone().prompt(input))
    }

    fn steer(&self, _input: PromptInput) -> LocalFuture<Result<SteerOutcome>> {
        rt::ready(Ok(SteerOutcome::Idle))
    }

    fn cancel(&self) {
        if let (Some(client), Some(session_id)) = (self.0.client(), self.0.session_id()) {
            client.cancel(&session_id);
        }
    }

    fn set_config(&self, config_id: &str, value: &str) -> LocalFuture<Result<Option<Vec<SessionConfigOption>>>> {
        promise(self.0.clone().set_config(config_id.to_owned(), value.to_owned()))
    }

    fn list_sessions(&self, cwd: &str) -> LocalFuture<Result<Vec<ListedSession>>> {
        match self.0.client() {
            Some(client) => client.list_sessions(cwd),
            None => rt::ready(Ok(Vec::new())),
        }
    }

    fn fork(&self, point: Option<ForkPoint>) -> LocalFuture<Result<SessionOpen>> {
        promise(self.0.clone().fork(point))
    }

    fn options(&self) -> LocalFuture<Result<AgentOptions>> {
        promise(self.0.clone().options())
    }

    fn subagents(&self) -> Option<Rc<dyn AgentSubagents>> {
        if self.0.flow().is_some_and(|flow| flow.live()) {
            return None;
        }
        Some(Rc::new(TurnEndSubagents(self.0.clone())))
    }

    fn side_question(&self, question: &str) -> Option<LocalFuture<Result<Option<String>>>> {
        Some(promise(self.0.clone().side_question(question.to_owned())))
    }

    fn stop_task(&self, task_id: &str) -> Option<LocalFuture<Result<()>>> {
        Some(promise(self.0.clone().stop_task(task_id.to_owned())))
    }

    fn rewind_files(&self, point: ForkPoint, dry_run: bool) -> Option<LocalFuture<Result<FileRewind>>> {
        Some(promise(self.0.clone().rewind_files(point, dry_run)))
    }

    fn rename(&self, title: &str) -> Option<LocalFuture<Result<()>>> {
        Some(promise(self.0.clone().rename(title.to_owned())))
    }

    fn plan_usage(&self) -> Option<LocalFuture<Result<PlanUsage>>> {
        Some(promise(self.0.clone().plan_usage()))
    }

    fn mcp(&self) -> Option<Rc<dyn AgentMcpControl>> {
        let server = self.0.server.clone().filter(|_| self.0.server_ready.get())?;
        Some(Rc::new(McpControl(server)))
    }

    fn close(&self, options: SessionClose) -> LocalFuture<Result<()>> {
        promise(self.0.clone().close(options))
    }

    fn close_input(&self) {
        if let Some(client) = self.0.client() {
            client.close_input();
        }
    }

    fn signal(&self, signal: i32) {
        if let Some(client) = self.0.client() {
            client.signal(signal);
        }
    }
}
