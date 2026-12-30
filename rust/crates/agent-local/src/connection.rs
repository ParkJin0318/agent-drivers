use std::cell::{Cell, RefCell};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::{Rc, Weak};

use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentError, AgentErrorCode, AgentOptions, AgentSessionSpec, ForkPoint, GateCall, GateDecision, GateKind,
    ListedSession, NO_SESSION_ABILITIES, OpenedModes, PromptInput, SessionAbilities, SessionClose, SessionOpen, SessionOpened, SteerOutcome, TurnResult,
    connection_error_text,
};
use agent_protocol::{
    CompactionStatus, JsonObject, NoticeSeverity, PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest, SESSION_MODE,
    SessionConfigChoice, SessionConfigOption, SessionMode, SessionUpdate, ToolCallUpdate, ToolKind, ToolStatus, TurnUsage, jget, jobj, jstr, parse_json, t,
};
use futures::FutureExt;
use futures::future::try_join;
use httpkit::Fetch;
use indexmap::IndexSet;
use jskit::rt::{self, AbortController, AbortSignal, Deferred, LocalFuture};
use jskit::{Result, json, text, time};
use serde_json::{Value, json as value};

use crate::endpoint::{
    ChatContent, ChatContentPart, ChatDelta, ChatMessage, ChatOutcome, ChatRequest, ChatTool, ChatToolCall, ContextOverflow, DEFAULT_CONTEXT_SIZE,
    ModelEndpoint, model_display_name,
};
use crate::mcp::{McpTool, McpTools};
use crate::paths::basename;
use crate::prompt::{local_environment, local_system_prompt};
use crate::server::{LocalModelServers, ModelLaunch, ReleaseServer};
use crate::skills::{pack_skills, skill_tool};
use crate::store::{LocalSessionFiles, StoredLine, StoredTool, message_text, replay_updates, stored_tool};
use crate::tokens::estimate_tokens;
use crate::tool_search::{CALL_TOOL, TOOL_SEARCH, call_tool_tool, chat_tool, search_result_text, search_tools, should_defer, tool_search_tool};
use crate::tools::{BuiltinTool, ToolContext, ToolShape, builtin_tools, clip};

pub struct LocalConnectionInit {
    pub spec: AgentSessionSpec,
    pub open: SessionOpen,
    pub endpoint: ModelEndpoint,
    pub servers: Rc<LocalModelServers>,
    pub files: Rc<LocalSessionFiles>,
    pub launch: Option<ModelLaunch>,
    pub models_cache: Option<String>,
    pub fetcher: Option<Fetch>,
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

pub fn local_modes() -> Vec<SessionMode> {
    let mode = |id: &str, name: &str, description: &str| SessionMode { id: id.into(), name: name.into(), description: Some(description.into()) };
    vec![
        mode(SESSION_MODE.default, "Default", "Ask before edits and commands."),
        mode(SESSION_MODE.accept_edits, "Accept edits", "Edit files without asking. Ask before commands."),
        mode(SESSION_MODE.plan, "Plan", "Read and plan. Don't edit files."),
        mode(SESSION_MODE.bypass, "Bypass permissions", "Approve every tool call without asking."),
    ]
}

const MODEL_CONFIG: &str = "model";
const THINKING_CONFIG: &str = "thinking";
const MODE_CONFIG: &str = "mode";
const ALLOW_ONCE: &str = "allow";
const ALLOW_SESSION: &str = "allow-session";
const REJECT: &str = "reject";
const MAX_STEPS: usize = 60;
const TOOL_RESULT_LIMIT: usize = 12_000;
const DISPLAY_LIMIT: usize = 60_000;
const SHRUNK_RESULT: usize = 400;
const CONTEXT_SHARE: f64 = 0.75;
const MESSAGE_OVERHEAD: i64 = 6;
const COMPACT_COMMAND: &str = "/compact";
const PLAN_NOTE: &str = "(지금은 계획 모드입니다. 파일을 고치거나 상태를 바꾸는 명령을 실행하지 말고, 읽고 조사해 계획만 세워 답합니다.)";
const DEFERRED_NOTE: &str = "MCP 도구 일부는 컨텍스트를 아끼려고 이름만 ToolSearch 설명에 둡니다. 그런 도구는 ToolSearch 로 정의를 읽고 CallTool 로 부릅니다.";
const TRIMMED_NOTE: &str = "(앞선 대화 일부는 컨텍스트 한도 때문에 생략되었습니다.)";

enum Verdict {
    Allowed,
    Refused { reason: String, cancelled: bool },
}

impl Verdict {
    fn refused(reason: impl Into<String>) -> Self {
        Verdict::Refused { reason: reason.into(), cancelled: false }
    }

    fn cancelled(reason: impl Into<String>) -> Self {
        Verdict::Refused { reason: reason.into(), cancelled: true }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Allow,
    Ask,
    Deny,
}

struct ToolRun {
    message: ChatMessage,
    tool: StoredTool,
    cancelled: bool,
}

struct StepOutcome {
    outcome: ChatOutcome,
    message_id: String,
    started: Vec<String>,
}

#[derive(Default)]
struct Totals {
    input: Cell<i64>,
    output: Cell<i64>,
    cached: Cell<i64>,
}

impl Totals {
    fn result(&self, stop_reason: &str) -> TurnResult {
        let (input, output, cached) = (self.input.get(), self.output.get(), self.cached.get());
        TurnResult {
            stop_reason: stop_reason.to_owned(),
            usage: Some(TurnUsage {
                input_tokens: Some(input),
                output_tokens: Some(output),
                total_tokens: Some(input + output),
                cached_read_tokens: (cached > 0).then_some(cached),
            }),
        }
    }
}

fn message_tokens(message: &ChatMessage) -> i64 {
    let mut body = message_text(message);
    if let ChatMessage::Assistant { reasoning_content, tool_calls, .. } = message {
        body.push_str(reasoning_content.as_deref().unwrap_or(""));
        body.push_str(&json::stringify(tool_calls.as_deref().unwrap_or(&[])));
    }
    MESSAGE_OVERHEAD + estimate_tokens(&body)
}

fn parse_arguments(raw: &str) -> Option<JsonObject> {
    let source = if text::trim(raw).is_empty() { "{}" } else { raw };
    match parse_json(source) {
        Some(Value::Object(object)) => Some(object),
        _ => None,
    }
}

fn inner_arguments(outer: Option<&JsonObject>) -> Option<JsonObject> {
    match outer?.get("arguments") {
        None | Some(Value::Null) => Some(JsonObject::new()),
        Some(Value::String(raw)) => parse_arguments(raw),
        inner => jobj(inner).cloned(),
    }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4())
}

fn compact_command(input: &str) -> bool {
    let trimmed = text::trim(input);
    trimmed.strip_prefix(COMPACT_COMMAND).is_some_and(|rest| rest.chars().next().is_none_or(text::is_space))
}

fn is_user(message: &ChatMessage) -> bool {
    matches!(message, ChatMessage::User { .. })
}

fn shrink(message: &mut ChatMessage) -> bool {
    let ChatMessage::Tool { content, .. } = message else { return false };
    if text::len(content) <= SHRUNK_RESULT {
        return false;
    }
    *content = format!("{}\n… (앞선 출력 줄임)", text::slice(content, 0, SHRUNK_RESULT as i64));
    true
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

pub struct LocalConnection {
    this: Weak<LocalConnection>,
    init: LocalConnectionInit,
    events: RefCell<Option<Rc<dyn AgentConnectionEvents>>>,
    running: Cell<bool>,
    session_id: RefCell<Option<String>>,
    persisted: Cell<bool>,
    system: RefCell<String>,
    environment: RefCell<String>,
    context: RefCell<Vec<ChatMessage>>,
    models: RefCell<Vec<String>>,
    model: RefCell<Option<String>>,
    thinking: Cell<bool>,
    mode: RefCell<String>,
    context_size: Cell<i64>,
    calibration: Cell<f64>,
    fixed_tokens: Cell<Option<i64>>,
    build: RefCell<Option<String>>,
    turn: RefCell<Option<Rc<AbortController>>>,
    queue: RefCell<Option<Deferred<Result<TurnResult>>>>,
    release: RefCell<Option<ReleaseServer>>,
    mcp_tools: Rc<McpTools>,
    session_allowed: RefCell<IndexSet<String>>,
    deferring: Cell<bool>,
    builtins: Vec<BuiltinTool>,
}

impl LocalConnection {
    pub fn new(init: LocalConnectionInit) -> Rc<Self> {
        let spec = &init.spec;
        let mcp_tools = McpTools::new(if spec.bare { &[] } else { &spec.mcp_servers }, init.fetcher.clone());
        let skills = skill_tool(&if spec.bare { Vec::new() } else { pack_skills(&spec.packs) });
        let mut builtins = Vec::new();
        if !spec.no_builtin_tools {
            builtins = builtin_tools();
            builtins.extend(skills);
            builtins.retain(|tool| !spec.denied_tools.iter().flatten().any(|denied| *denied == tool.name));
        }
        let mode = if spec.skip_permissions { SESSION_MODE.bypass } else { SESSION_MODE.default };
        let thinking = !spec.thinking_off;
        Rc::new_cyclic(|this| LocalConnection {
            this: this.clone(),
            events: RefCell::default(),
            running: Cell::new(false),
            session_id: RefCell::default(),
            persisted: Cell::new(false),
            system: RefCell::default(),
            environment: RefCell::default(),
            context: RefCell::default(),
            models: RefCell::default(),
            model: RefCell::default(),
            thinking: Cell::new(thinking),
            mode: RefCell::new(mode.to_owned()),
            context_size: Cell::new(DEFAULT_CONTEXT_SIZE),
            calibration: Cell::new(1.0),
            fixed_tokens: Cell::new(None),
            build: RefCell::default(),
            turn: RefCell::default(),
            queue: RefCell::default(),
            release: RefCell::default(),
            mcp_tools,
            session_allowed: RefCell::default(),
            deferring: Cell::new(false),
            builtins,
            init,
        })
    }

    fn strong(&self) -> Rc<Self> {
        self.this.upgrade().expect("LocalConnection is always held by an Rc")
    }

    fn emit(&self, update: SessionUpdate) {
        let events = self.events.borrow().clone();
        if let Some(events) = events {
            events.update(update);
        }
    }

    fn now(&self) -> i64 {
        self.init.now.as_ref().map_or_else(time::now_ms, |now| now())
    }

    fn mode(&self) -> String {
        self.mode.borrow().clone()
    }

    fn require(&self) -> Result<String> {
        let session_id = self.session_id.borrow().clone().filter(|_| self.running.get());
        session_id.ok_or_else(|| AgentError::closed(t!("The session isn't running.")))
    }

    async fn open_session(&self) -> Result<SessionOpened> {
        let LocalConnectionInit { open, spec, files, .. } = &self.init;
        let resumed = match open {
            SessionOpen::New => None,
            SessionOpen::Fork { .. } => return Err(AgentError::unsupported(t!("Local model sessions can't fork the conversation."))),
            SessionOpen::Resume { session_id, replay } => {
                let Some(stored) = files.read(session_id) else {
                    let message = t!("Couldn't find the local model session {id}.", id = session_id.as_str());
                    return Err(AgentError::new(AgentErrorCode::NotFound, message));
                };
                Some((session_id, *replay, stored))
            }
        };
        self.acquire_server().await?;
        self.read_server().await?;
        self.mcp_tools.load().wait().await;
        self.deferring.set(should_defer(&self.mcp_offered(), self.context_size.get()));
        let mut system = local_system_prompt(spec);
        if self.deferring.get() {
            system.push_str("\n\n");
            system.push_str(DEFERRED_NOTE);
        }
        self.system.replace(system);
        self.environment.replace(local_environment(spec, self.now()));
        let session_id = match resumed {
            None => uuid::Uuid::new_v4().to_string(),
            Some((session_id, _, _)) => session_id.clone(),
        };
        self.session_id.replace(Some(session_id.clone()));
        if let Some((_, replay, stored)) = resumed {
            self.persisted.set(true);
            let messages = stored.iter().filter_map(|line| match line {
                StoredLine::Message { message, .. } => Some(message.clone()),
                _ => None,
            });
            self.context.replace(messages.collect());
            if replay {
                replay_updates(&stored).into_iter().for_each(|update| self.emit(update));
            }
        }
        Ok(SessionOpened {
            session_id,
            abilities: SessionAbilities { deny_feedback: true, rename: true, ..NO_SESSION_ABILITIES },
            modes: Some(OpenedModes { current: Some(self.mode()), modes: local_modes() }),
            config_options: Some(self.config_options()),
            agent_version: self.build.borrow().clone(),
        })
    }

    async fn acquire_server(&self) -> Result<()> {
        if self.release.borrow().is_some() {
            return Ok(());
        }
        let on_launch = || {
            self.emit(SessionUpdate::Notice {
                severity: NoticeSeverity::Info,
                title: t!("Starting the local model server. A large model can take a minute to load."),
                description: None,
            });
        };
        let release = self.init.servers.acquire(&self.init.endpoint, self.init.launch.clone(), &on_launch).await?;
        self.release.replace(Some(release));
        if !self.running.get() {
            self.release_server();
        }
        Ok(())
    }

    fn release_server(&self) {
        let release = self.release.take();
        if let Some(release) = release {
            release();
        }
    }

    async fn read_server(&self) -> Result<()> {
        let endpoint = &self.init.endpoint;
        let (models, facts) = try_join(endpoint.models(), endpoint.facts().map(Ok)).await?;
        if models.is_empty() {
            let message = t!("The local model server at {url} lists no models.", url = endpoint.base_url.as_str());
            return Err(AgentError::new(AgentErrorCode::Rejected, message));
        }
        if !self.model.borrow().as_ref().is_some_and(|model| models.contains(model)) {
            self.model.replace(models.first().cloned());
        }
        if let Some(size) = facts.context_size {
            self.context_size.set(size);
        }
        if facts.build.is_some() {
            self.build.replace(facts.build);
        }
        self.save_models(&models);
        self.models.replace(models);
        Ok(())
    }

    fn save_models(&self, models: &[String]) {
        let Some(path) = &self.init.models_cache else { return };
        if let Some(parent) = Path::new(path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, format!("{}\n", json::pretty(&value!({ "models": models }))));
    }

    fn cached_models(&self) -> Vec<String> {
        let source = self.init.models_cache.as_ref().and_then(|path| fs::read(path).ok());
        let parsed = source.and_then(|bytes| parse_json(&String::from_utf8_lossy(&bytes)));
        let listed = parsed.as_ref().and_then(|parsed| jget(parsed, &["models"])).and_then(Value::as_array);
        let models: Vec<String> = listed.into_iter().flatten().filter_map(Value::as_str).filter(|model| !model.is_empty()).map(str::to_owned).collect();
        if !models.is_empty() {
            return models;
        }
        let executable = self.init.launch.as_ref().map_or("", |launch| &launch.executable);
        let launcher = text::trim(basename(executable));
        vec![if launcher.is_empty() { "local".to_owned() } else { launcher.to_owned() }]
    }

    fn chosen_model(&self) -> String {
        let chosen = self.model.borrow().clone();
        chosen.or_else(|| self.models.borrow().first().cloned()).unwrap_or_default()
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        let choice = |value: &str, name: String, description: Option<String>| SessionConfigChoice { value: value.to_owned(), name, description };
        let option = |id: &str, name: String, category: &str, current_value: String, options: Vec<SessionConfigChoice>| SessionConfigOption {
            id: id.to_owned(),
            name,
            category: Some(category.to_owned()),
            current_value,
            options,
        };
        let models = self.models.borrow().iter().map(|model| choice(model, model_display_name(model), None)).collect();
        let thinking = vec![choice("on", t!("Thinking on"), None), choice("off", t!("Thinking off"), None)];
        let modes = local_modes().into_iter().map(|mode| choice(&mode.id, mode.name, mode.description)).collect();
        vec![
            option(MODEL_CONFIG, t!("Model"), "model", self.chosen_model(), models),
            option(THINKING_CONFIG, t!("Thinking"), "thought_level", on_off(self.thinking.get()).to_owned(), thinking),
            option(MODE_CONFIG, t!("Mode"), "mode", self.mode(), modes),
        ]
    }

    async fn read_options(&self) -> AgentOptions {
        let endpoint = &self.init.endpoint;
        let mut models = Vec::new();
        if endpoint.reachable(None).await {
            models = endpoint.models().await.unwrap_or_default();
            if !models.is_empty() {
                self.save_models(&models);
            }
        }
        if models.is_empty() {
            models = self.cached_models();
        }
        self.model.replace(models.first().cloned());
        self.models.replace(models);
        AgentOptions { modes: local_modes(), config_options: self.config_options() }
    }

    fn apply_config(&self, config_id: &str, value: &str) -> Result<Vec<SessionConfigOption>> {
        match config_id {
            MODEL_CONFIG => {
                if !self.models.borrow().iter().any(|model| model == value) {
                    let message = t!("The local model server doesn't offer {model}.", model = value);
                    return Err(AgentError::new(AgentErrorCode::Rejected, message));
                }
                self.model.replace(Some(value.to_owned()));
            }
            THINKING_CONFIG => self.thinking.set(value != "off"),
            MODE_CONFIG => {
                if !local_modes().iter().any(|mode| mode.id == value) {
                    return Err(AgentError::new(AgentErrorCode::Rejected, t!("Unknown mode: {mode}", mode = value)));
                }
                self.mode.replace(value.to_owned());
            }
            _ => return Err(AgentError::unsupported(t!("Local model sessions don't have the setting {id}.", id = config_id))),
        }
        Ok(self.config_options())
    }

    fn rename_session(&self, title: &str) -> Result<()> {
        let session_id = self.require()?;
        self.persist(&session_id)?;
        self.init.files.rename(&session_id, title)?;
        Ok(())
    }

    fn abort_turn(&self) {
        let turn = self.turn.borrow().clone();
        if let Some(turn) = turn {
            turn.abort();
        }
    }

    fn stop(&self) {
        if !self.running.replace(false) {
            return;
        }
        self.abort_turn();
        self.release_server();
        let events = self.events.borrow().clone();
        if let Some(events) = events {
            events.exited(0, String::new());
        }
    }

    fn persist(&self, session_id: &str) -> Result<()> {
        if self.persisted.get() {
            return Ok(());
        }
        self.init.files.create(session_id, &self.init.spec.cwd)?;
        self.persisted.set(true);
        Ok(())
    }

    fn record(&self, line: StoredLine) -> Result<()> {
        let Some(session_id) = self.session_id.borrow().clone() else { return Ok(()) };
        self.persist(&session_id)?;
        self.init.files.append(&session_id, &line)
    }

    fn stamp(&self) -> String {
        time::iso(self.now())
    }

    fn user_message(&self, input: &PromptInput) -> ChatMessage {
        let mut parts = vec![input.text.clone()];
        if !input.files.is_empty() {
            let files: Vec<String> = input.files.iter().map(|file| format!("- {}{}", file.path, if file.directory { " (폴더)" } else { "" })).collect();
            parts.push(format!("첨부한 경로:\n{}", files.join("\n")));
        }
        if !input.images.is_empty() {
            parts.push(format!("(이미지 {}개가 첨부됐지만 이 모델은 이미지를 보지 못합니다.)", input.images.len()));
        }
        if self.mode() == SESSION_MODE.plan {
            parts.push(PLAN_NOTE.to_owned());
        }
        parts.retain(|part| !text::trim(part).is_empty());
        ChatMessage::User { content: ChatContent::Text(parts.join("\n\n")) }
    }

    async fn run_turn(&self, input: PromptInput) -> Result<TurnResult> {
        self.require()?;
        if compact_command(&input.text) {
            self.compact(true)?;
            return Ok(TurnResult::stopped("end_turn"));
        }
        let user = self.user_message(&input);
        self.context.borrow_mut().push(user.clone());
        self.record(StoredLine::Message {
            at: self.stamp(),
            id: Some(new_id("user")),
            message: user,
            display: Some(input.text),
            files: (!input.files.is_empty()).then_some(input.files),
            tool: None,
        })?;
        let abort = Rc::new(AbortController::new());
        self.turn.replace(Some(abort.clone()));
        let totals = Totals::default();
        let mut result = self.run_steps(&abort.signal, &totals).await;
        if result.is_err() && abort.signal.aborted() {
            result = self.interrupted(&totals);
        }
        let mut turn = self.turn.borrow_mut();
        if turn.as_ref().is_some_and(|current| Rc::ptr_eq(current, &abort)) {
            *turn = None;
        }
        result
    }

    async fn run_steps(&self, signal: &AbortSignal, totals: &Totals) -> Result<TurnResult> {
        for _ in 0..MAX_STEPS {
            self.fit()?;
            let StepOutcome { outcome, message_id, started } = self.step(signal).await?;
            if let Some(usage) = &outcome.usage {
                totals.input.set(totals.input.get() + usage.prompt);
                totals.output.set(totals.output.get() + usage.completion);
                totals.cached.set(totals.cached.get() + usage.cached.unwrap_or(0));
            }
            let cancelled = signal.aborted();
            let calls = if cancelled { Vec::new() } else { outcome.tool_calls };
            if cancelled {
                for id in started {
                    self.fail_call(id, "사용자가 턴을 멈췄습니다.".to_owned());
                }
            }
            if !outcome.text.is_empty() || !calls.is_empty() || !outcome.reasoning.is_empty() {
                let assistant = ChatMessage::Assistant {
                    content: Some(outcome.text).filter(|text| !text.is_empty()),
                    reasoning_content: Some(outcome.reasoning).filter(|text| !text.is_empty()),
                    tool_calls: (!calls.is_empty()).then(|| calls.clone()),
                };
                self.context.borrow_mut().push(assistant.clone());
                self.record(StoredLine::Message { at: self.stamp(), id: Some(message_id), message: assistant, display: None, files: None, tool: None })?;
            }
            if cancelled {
                return self.interrupted(totals);
            }
            if calls.is_empty() {
                return Ok(totals.result(if outcome.finish_reason == "length" { "max_tokens" } else { "end_turn" }));
            }
            for (index, call) in calls.iter().enumerate() {
                let run = if signal.aborted() { self.skipped(call) } else { self.run_tool(call, signal).await? };
                let stopped = run.cancelled;
                self.keep(run)?;
                if stopped {
                    for rest in &calls[index + 1..] {
                        self.keep(self.skipped(rest))?;
                    }
                    return self.interrupted(totals);
                }
            }
            if signal.aborted() {
                return self.interrupted(totals);
            }
        }
        Ok(totals.result("max_turn_requests"))
    }

    fn keep(&self, run: ToolRun) -> Result<()> {
        self.context.borrow_mut().push(run.message.clone());
        self.record(StoredLine::Message { at: self.stamp(), id: None, message: run.message, display: None, files: None, tool: Some(stored_tool(run.tool)) })
    }

    fn interrupted(&self, totals: &Totals) -> Result<TurnResult> {
        self.record(StoredLine::Interrupted { at: self.stamp() })?;
        Ok(totals.result("cancelled"))
    }

    fn mcp_offered(&self) -> Vec<McpTool> {
        let denied = |tool: &&McpTool| !self.init.spec.denied_tools.iter().flatten().any(|name| *name == tool.full_name);
        self.mcp_tools.tools().iter().filter(denied).cloned().collect()
    }

    fn deferred(&self) -> Vec<McpTool> {
        if !self.deferring.get() {
            return Vec::new();
        }
        self.mcp_offered().into_iter().filter(|tool| !tool.always_load).collect()
    }

    fn tools(&self) -> Vec<ChatTool> {
        let deferred = self.deferred();
        let mut tools: Vec<ChatTool> =
            self.builtins.iter().map(|tool| ChatTool::new(tool.name.clone(), tool.description.clone(), tool.parameters.clone())).collect();
        if !deferred.is_empty() {
            tools.extend([tool_search_tool(&deferred), call_tool_tool()]);
        }
        tools.extend(self.mcp_offered().iter().filter(|tool| !self.deferring.get() || tool.always_load).map(chat_tool));
        tools
    }

    fn builtin(&self, name: &str) -> Option<&BuiltinTool> {
        self.builtins.iter().find(|tool| tool.name == name)
    }

    fn budget(&self) -> i64 {
        (self.context_size.get() as f64 * CONTEXT_SHARE).floor() as i64
    }

    fn estimate(&self) -> i64 {
        let fixed = self.fixed_tokens.get().unwrap_or_else(|| {
            let tools = json::stringify(&self.tools());
            let fixed = estimate_tokens(&self.system.borrow()) + estimate_tokens(&self.environment.borrow()) + estimate_tokens(&tools);
            self.fixed_tokens.set(Some(fixed));
            fixed
        });
        let messages: i64 = self.context.borrow().iter().map(message_tokens).sum();
        ((fixed + messages) as f64 * self.calibration.get()).ceil() as i64
    }

    fn last_human(&self) -> usize {
        self.context.borrow().iter().rposition(is_user).unwrap_or(0)
    }

    fn fit(&self) -> Result<()> {
        if self.estimate() > self.budget() { self.compact(false) } else { Ok(()) }
    }

    fn compact(&self, forced: bool) -> Result<()> {
        let budget = if forced { self.budget().div_euclid(2) } else { self.budget() };
        let over = || self.estimate() > budget;
        let before = self.context.borrow().len();
        let mut changed = false;
        for index in 0..self.last_human() {
            if !forced && !over() {
                break;
            }
            if let ChatMessage::Assistant { reasoning_content, .. } = &mut self.context.borrow_mut()[index] {
                changed |= reasoning_content.take().is_some();
            }
        }
        for index in 0..self.last_human() {
            if !over() {
                break;
            }
            changed |= shrink(&mut self.context.borrow_mut()[index]);
        }
        while over() {
            let second = self.context.borrow().iter().enumerate().filter(|(_, message)| is_user(message)).nth(1).map(|(index, _)| index);
            let Some(second) = second else { break };
            self.context.borrow_mut().drain(..second);
            changed = true;
        }
        if over() {
            let results = |message: &ChatMessage| matches!(message, ChatMessage::Tool { .. });
            let tools: Vec<usize> = self.context.borrow().iter().enumerate().filter(|(_, message)| results(message)).map(|(index, _)| index).collect();
            for index in &tools[..tools.len().saturating_sub(2)] {
                if !over() {
                    break;
                }
                changed |= shrink(&mut self.context.borrow_mut()[*index]);
            }
        }
        if self.context.borrow().len() < before
            && let Some(ChatMessage::User { content: ChatContent::Text(content) }) = self.context.borrow_mut().first_mut()
            && !content.starts_with(TRIMMED_NOTE)
        {
            *content = format!("{TRIMMED_NOTE}\n\n{content}");
        }
        if !changed && !forced {
            return Ok(());
        }
        let id = new_id("compact");
        self.emit(SessionUpdate::Compaction { id: id.clone(), status: CompactionStatus::Completed, summary: None, error: None });
        self.record(StoredLine::Compacted { at: self.stamp(), id })
    }

    fn request_messages(&self) -> Vec<ChatMessage> {
        let context = self.context.borrow();
        let first = context.iter().position(is_user);
        let mut messages = vec![ChatMessage::System { content: self.system.borrow().clone() }];
        messages.extend(context.iter().enumerate().map(|(index, message)| if Some(index) == first { self.with_environment(message) } else { message.clone() }));
        messages
    }

    fn with_environment(&self, message: &ChatMessage) -> ChatMessage {
        let environment = self.environment.borrow();
        match message {
            ChatMessage::User { content } if !environment.is_empty() => ChatMessage::User {
                content: match content {
                    ChatContent::Text(content) => ChatContent::Text(format!("{environment}\n\n{content}")),
                    ChatContent::Parts(parts) => {
                        let mut all = vec![ChatContentPart::Text { text: environment.clone() }];
                        all.extend(parts.iter().cloned());
                        ChatContent::Parts(all)
                    }
                },
            },
            message => message.clone(),
        }
    }

    fn on_delta(&self, delta: ChatDelta, message_id: &str, said: &RefCell<ChatOutcome>, started: &RefCell<Vec<String>>) {
        match delta {
            ChatDelta::Reasoning { text } => {
                said.borrow_mut().reasoning.push_str(&text);
                self.emit(SessionUpdate::Thought { text, parent_tool_use_id: None });
            }
            ChatDelta::Text { text } => {
                said.borrow_mut().text.push_str(&text);
                self.emit(SessionUpdate::AgentText { text, message_id: Some(message_id.to_owned()), parent_tool_use_id: None });
            }
            ChatDelta::ToolCall { id, name } => {
                started.borrow_mut().push(id.clone());
                let update = ToolCallUpdate {
                    tool_call_id: id,
                    kind: Some(self.builtin(&name).map_or(ToolKind::Other, |tool| tool.kind)),
                    title: Some(name.clone()),
                    name: Some(name),
                    status: Some(ToolStatus::Pending),
                    ..Default::default()
                };
                self.emit_tool(update, true);
            }
        }
    }

    async fn step(&self, signal: &AbortSignal) -> Result<StepOutcome> {
        let message_id = new_id("msg");
        let mut retried = false;
        loop {
            let said = RefCell::new(ChatOutcome::default());
            let started = RefCell::new(Vec::new());
            let request = ChatRequest { model: self.chosen_model(), messages: self.request_messages(), tools: self.tools(), thinking: self.thinking.get() };
            let on_delta = |delta: ChatDelta| self.on_delta(delta, &message_id, &said, &started);
            let answer = self.init.endpoint.chat(&request, &on_delta, Some(signal)).await;
            let started = started.take();
            let error = match answer {
                Ok(outcome) => {
                    if let Some(usage) = &outcome.usage {
                        let estimated = self.estimate() as f64 / self.calibration.get();
                        if estimated > 0.0 && usage.prompt > 0 {
                            self.calibration.set((usage.prompt as f64 / estimated).clamp(0.5, 3.0));
                        }
                        self.emit(SessionUpdate::Usage {
                            used: usage.prompt + usage.completion,
                            size: self.context_size.get(),
                            cost: None,
                            rate_limit: None,
                            breakdown: None,
                        });
                    }
                    return Ok(StepOutcome { outcome, message_id, started });
                }
                Err(error) => error,
            };
            if signal.aborted() {
                let outcome = ChatOutcome { finish_reason: "cancelled".to_owned(), ..said.take() };
                return Ok(StepOutcome { outcome, message_id, started });
            }
            for id in started {
                self.fail_call(id, connection_error_text(&error));
            }
            match error.downcast_ref::<ContextOverflow>() {
                Some(overflow) if !retried => {
                    retried = true;
                    if let Some(size) = overflow.context_size {
                        self.context_size.set(size);
                    }
                    self.calibration.set((self.calibration.get() * 1.5).min(3.0));
                    self.compact(true)?;
                }
                _ => return Err(error),
            }
        }
    }

    fn skipped(&self, call: &ChatToolCall) -> ToolRun {
        let name = &call.function.name;
        ToolRun {
            message: ChatMessage::Tool { tool_call_id: call.id.clone(), content: "사용자가 턴을 멈춰 실행하지 않았습니다.".to_owned() },
            tool: StoredTool { name: name.clone(), title: name.clone(), kind: ToolKind::Other, failed: true, locations: None, diffs: None },
            cancelled: true,
        }
    }

    fn emit_tool(&self, update: ToolCallUpdate, created: bool) {
        self.emit(SessionUpdate::ToolCall { update: Box::new(update), created });
    }

    fn fail_call(&self, id: String, text: String) {
        self.emit_tool(ToolCallUpdate { tool_call_id: id, status: Some(ToolStatus::Failed), text: Some(text), ..Default::default() }, false);
    }

    async fn run_tool(&self, call: &ChatToolCall, signal: &AbortSignal) -> Result<ToolRun> {
        let spec = &self.init.spec;
        let deferred = self.deferred();
        let deferring = !deferred.is_empty();
        let outer = parse_arguments(&call.function.arguments);
        let wrapped = deferring && call.function.name == CALL_TOOL && self.builtin(CALL_TOOL).is_none();
        let (name, input) = if wrapped {
            let target = outer.as_ref().and_then(|outer| jstr(outer.get("name"))).map(text::trim).filter(|name| !name.is_empty());
            (target.unwrap_or(CALL_TOOL).to_owned(), inner_arguments(outer.as_ref()))
        } else {
            (call.function.name.clone(), outer)
        };
        let builtin = self.builtin(&name);
        let mcp_tool = if builtin.is_none() { self.mcp_tools.find(&name) } else { None };
        let search = builtin.is_none() && name == TOOL_SEARCH && deferring;
        let shape = match (builtin, &input) {
            (Some(tool), Some(input)) => (tool.shape)(&Value::Object(input.clone()), &spec.cwd),
            _ if search => {
                let query = input.as_ref().and_then(|input| jstr(input.get("query"))).unwrap_or("");
                ToolShape::titled(ToolKind::Search, text::trim(&format!("{TOOL_SEARCH} {query}")))
            }
            _ => ToolShape::titled(builtin.map_or(ToolKind::Other, |tool| tool.kind), name.clone()),
        };
        let finish = |text: String, failed: bool, cancelled: bool| {
            let update = ToolCallUpdate {
                tool_call_id: call.id.clone(),
                status: Some(if failed { ToolStatus::Failed } else { ToolStatus::Completed }),
                text: Some(clip(&text, DISPLAY_LIMIT)),
                ..Default::default()
            };
            self.emit_tool(update, false);
            Ok(ToolRun {
                message: ChatMessage::Tool { tool_call_id: call.id.clone(), content: clip(&text, TOOL_RESULT_LIMIT) },
                tool: StoredTool {
                    name: name.clone(),
                    title: shape.title.clone(),
                    kind: shape.kind,
                    failed,
                    locations: shape.locations.clone(),
                    diffs: shape.diffs.clone(),
                },
                cancelled,
            })
        };
        let created = ToolCallUpdate {
            tool_call_id: call.id.clone(),
            name: Some(name.clone()),
            title: Some(shape.title.clone()),
            kind: Some(shape.kind),
            status: Some(ToolStatus::Pending),
            raw_input: Some(input.clone().map_or_else(|| value!({ "arguments": call.function.arguments }), Value::Object)),
            locations: shape.locations.clone(),
            diffs: shape.diffs.clone(),
            ..Default::default()
        };
        self.emit_tool(created, true);
        let Some(input) = input else {
            return finish(format!("인자를 JSON 오브젝트로 읽지 못했습니다: {}", text::slice(&call.function.arguments, 0, 300)), true, false);
        };
        if wrapped && name == CALL_TOOL {
            return finish(format!("{CALL_TOOL} 의 name 에 부를 도구 이름을 넣습니다."), true, false);
        }
        if search {
            return finish(search_result_text(&search_tools(&deferred, &input)), false, false);
        }
        if builtin.is_none() && mcp_tool.is_none() {
            let known: Vec<String> = self.tools().into_iter().map(|tool| tool.function.name).collect();
            return finish(format!("없는 도구입니다: {name}. 쓸 수 있는 도구: {}", known.join(", ")), true, false);
        }
        if let Verdict::Refused { reason, cancelled } = self.authorize(&name, &input, &shape, &call.id, builtin, signal).await? {
            return finish(reason, true, cancelled);
        }
        self.emit_tool(ToolCallUpdate { tool_call_id: call.id.clone(), status: Some(ToolStatus::InProgress), ..Default::default() }, false);
        if let Some(tool) = builtin {
            let context = ToolContext { cwd: spec.cwd.clone(), env: spec.env.clone(), signal: signal.clone() };
            return match (tool.run)(Value::Object(input), context).await {
                Ok(outcome) => finish(outcome.text, outcome.failed, signal.aborted()),
                Err(error) => finish(format!("도구가 실패했습니다: {}", error.message()), true, signal.aborted()),
            };
        }
        let Some(tool) = mcp_tool else { return finish(String::new(), true, signal.aborted()) };
        let outcome = self.mcp_tools.call(&tool, input, signal).await;
        if !outcome.images.is_empty() {
            self.emit_tool(ToolCallUpdate { tool_call_id: call.id.clone(), images: Some(outcome.images), ..Default::default() }, false);
        }
        let text = if outcome.text.is_empty() { "(빈 결과)".to_owned() } else { outcome.text };
        finish(text, outcome.failed, signal.aborted())
    }

    fn policy(&self, builtin: Option<&BuiltinTool>) -> Policy {
        let mode = self.mode();
        if mode == SESSION_MODE.bypass {
            return Policy::Allow;
        }
        let Some(tool) = builtin else { return Policy::Ask };
        if tool.edits {
            return if mode == SESSION_MODE.plan {
                Policy::Deny
            } else if mode == SESSION_MODE.accept_edits {
                Policy::Allow
            } else {
                Policy::Ask
            };
        }
        if tool.kind == ToolKind::Execute { Policy::Ask } else { Policy::Allow }
    }

    fn judged(&self, name: &str, input: &JsonObject) -> Option<GateDecision> {
        let spec = &self.init.spec;
        let gate = spec.gate.as_ref()?;
        let call = GateCall { tool_name: name.to_owned(), input: input.clone(), cwd: Some(spec.cwd.clone()), mode: Some(self.mode()) };
        catch_unwind(AssertUnwindSafe(|| gate(&call))).unwrap_or_else(|_| Some(GateDecision::ask(t!("The gate couldn't judge this call, so asking."))))
    }

    async fn authorize(
        &self,
        name: &str,
        input: &JsonObject,
        shape: &ToolShape,
        tool_use_id: &str,
        builtin: Option<&BuiltinTool>,
        signal: &AbortSignal,
    ) -> Result<Verdict> {
        let guard = self.judged(name, input);
        if let Some(GateDecision { kind: GateKind::Deny, reason }) = guard {
            return Ok(Verdict::refused(reason));
        }
        let policy = self.policy(builtin);
        if policy == Policy::Deny {
            return Ok(Verdict::refused("계획 모드에서는 파일을 고치지 않습니다. 계획을 먼저 답하고, 사용자가 모드를 바꾸면 고칩니다."));
        }
        if guard.is_none() && (policy == Policy::Allow || self.session_allowed.borrow().contains(name)) {
            return Ok(Verdict::Allowed);
        }
        let Some(events) = self.events.borrow().clone() else { return Ok(Verdict::cancelled("권한을 물을 곳이 없습니다.")) };
        let option = |id: &str, name: String, kind: PermissionOptionKind| PermissionOption { option_id: id.to_owned(), name, kind };
        let mut options = vec![option(ALLOW_ONCE, t!("Allow"), PermissionOptionKind::AllowOnce)];
        if guard.is_none() {
            options.push(option(ALLOW_SESSION, t!("Allow for this session"), PermissionOptionKind::AllowAlways));
        }
        options.push(option(REJECT, t!("Deny"), PermissionOptionKind::RejectOnce));
        let request = PermissionRequest {
            tool_use_id: tool_use_id.to_owned(),
            tool_name: name.to_owned(),
            title: Some(shape.title.clone()),
            kind: Some(shape.kind),
            input: Value::Object(input.clone()),
            facts: None,
            options,
            diffs: shape.diffs.clone(),
            guard_reason: guard.map(|guard| guard.reason),
            auto_approve: None,
        };
        Ok(match events.permission(request, Some(signal.clone())).await? {
            PermissionDecision::Cancelled => Verdict::cancelled("권한 요청이 취소되었습니다."),
            PermissionDecision::Selected { option_id, .. } if option_id == ALLOW_ONCE => Verdict::Allowed,
            PermissionDecision::Selected { option_id, .. } if option_id == ALLOW_SESSION => {
                self.session_allowed.borrow_mut().insert(name.to_owned());
                Verdict::Allowed
            }
            PermissionDecision::Selected { feedback, .. } => match feedback.as_deref().map(text::trim).filter(|feedback| !feedback.is_empty()) {
                Some(feedback) => Verdict::refused(format!("사용자가 이 호출을 거절하고 이렇게 말했습니다: {feedback}")),
                None => Verdict::refused("사용자가 이 호출을 거절했습니다. 다른 방법을 찾거나 사용자에게 어떻게 할지 묻습니다."),
            },
        })
    }
}

impl AgentConnection for LocalConnection {
    fn is_running(&self) -> bool {
        self.running.get()
    }

    fn start(&self, events: Rc<dyn AgentConnectionEvents>) -> Result<Option<u32>> {
        self.events.replace(Some(events));
        self.running.set(true);
        Ok(None)
    }

    fn open(&self) -> LocalFuture<Result<SessionOpened>> {
        let this = self.strong();
        rt::boxed(async move { this.open_session().await })
    }

    fn prompt(&self, input: PromptInput) -> LocalFuture<Result<TurnResult>> {
        let this = self.strong();
        let before = self.queue.take();
        let run = rt::start(async move {
            if let Some(before) = before {
                before.ended().await;
            }
            this.run_turn(input).await
        });
        self.queue.replace(Some(run.clone()));
        rt::boxed(async move { run.wait().await })
    }

    fn steer(&self, _input: PromptInput) -> LocalFuture<Result<SteerOutcome>> {
        rt::ready(Ok(SteerOutcome::Idle))
    }

    fn cancel(&self) {
        self.abort_turn();
    }

    fn set_config(&self, config_id: &str, value: &str) -> LocalFuture<Result<Option<Vec<SessionConfigOption>>>> {
        rt::ready(self.apply_config(config_id, value).map(Some))
    }

    fn list_sessions(&self, cwd: &str) -> LocalFuture<Result<Vec<ListedSession>>> {
        rt::ready(Ok(self.init.files.list(Some(cwd), None)))
    }

    fn fork(&self, _point: Option<ForkPoint>) -> LocalFuture<Result<SessionOpen>> {
        rt::ready(Err(AgentError::unsupported(t!("Local model sessions can't fork the conversation."))))
    }

    fn options(&self) -> LocalFuture<Result<AgentOptions>> {
        let this = self.strong();
        rt::boxed(async move { Ok(this.read_options().await) })
    }

    fn rename(&self, title: &str) -> Option<LocalFuture<Result<()>>> {
        Some(rt::ready(self.rename_session(title)))
    }

    fn close(&self, _options: SessionClose) -> LocalFuture<Result<()>> {
        self.abort_turn();
        self.release_server();
        rt::ready(Ok(()))
    }

    fn close_input(&self) {
        self.stop();
    }

    fn signal(&self, _signal: i32) {
        self.stop();
    }
}
