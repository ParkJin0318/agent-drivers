use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentDefinition, AgentError, AgentErrorCode, AgentInspectTopic, AgentMcpControl, AgentSessionSpec, AgentSubagents,
    AgentTurnEvent, FileRewind, ForkPoint, InspectSection, ListedSession, NO_SESSION_ABILITIES, PromptInput, ReloadOutcome, SessionAbilities, SessionClose,
    SessionOpen, SessionOpened, SteerOutcome, TaskOutput, TurnResult, agent_error_code, connection_error_text,
};
use agent_protocol::{
    AgentKind, BackgroundTaskUpdate, ElicitationRequest, McpServerState, PermissionDecision, PermissionRequest, PermissionWant, SessionConfigOption,
    SessionMode, SessionUpdate, TurnUsage, canonical_mode_id, config_by_category, option_of, t,
};
use indexmap::{IndexMap, IndexSet};
use jskit::rt::{self, AbortSignal, Deferred, Listeners, LocalFuture, Unsubscribe, boxed, ready};
use jskit::time::now_ms;
use jskit::{Error, Result, Value, string_enum, text, value};

use crate::detached::detached;
use crate::{AgentVersionStatus, SessionClaims, version_status};

const GRACE_SECONDS: i64 = 3;
const ASK_GRACE_SECONDS: i64 = 2;
const NOTE_LIFE_MS: i64 = 60_000;
const ANNOUNCED_LIFE_MS: i64 = 120_000;
const ANNOUNCE_WAIT_MS: u64 = 3_000;

string_enum! {
    pub enum PromptOutcome { Accepted = "accepted", Dropped = "dropped" }
    pub enum TurnOrigin { Prompt = "prompt", Agent = "agent" }
    pub enum SessionInteraction { Permission = "permission", Elicitation = "elicitation" }
}

pub type PromptSettle = Box<dyn FnOnce(PromptOutcome)>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPreferences {
    pub mode: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub type PermissionPolicy = Rc<dyn Fn(PermissionRequest) -> LocalFuture<Result<PermissionDecision>>>;
pub type ElicitationPolicy = Rc<dyn Fn(ElicitationRequest) -> LocalFuture<Result<Value>>>;

#[derive(Clone, Default)]
pub struct SessionPolicy {
    pub permission: Option<PermissionPolicy>,
    pub elicitation: Option<ElicitationPolicy>,
}

pub type AutoAllow = Rc<dyn Fn(&str, &Value) -> bool>;

#[derive(Clone)]
pub struct AgentSessionInit {
    pub id: String,
    pub agent: Rc<dyn AgentDefinition>,
    pub spec: AgentSessionSpec,
    pub open: Option<SessionOpen>,
    pub preferences: Option<SessionPreferences>,
    pub auto_allow: Option<AutoAllow>,
    pub policy: SessionPolicy,
    pub claims: Option<Rc<SessionClaims>>,
    pub connection: Option<Rc<dyn AgentConnection>>,
}

impl AgentSessionInit {
    pub fn new(id: impl Into<String>, agent: Rc<dyn AgentDefinition>, spec: AgentSessionSpec) -> Self {
        AgentSessionInit {
            id: id.into(),
            agent,
            spec,
            open: None,
            preferences: None,
            auto_allow: None,
            policy: SessionPolicy::default(),
            claims: None,
            connection: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum SessionEvent {
    Replay { active: bool },
    Opened { opened: SessionOpened },
    Ready,
    Failed { message: String, error: Error },
    Update { update: SessionUpdate },
    BackgroundTask { update: BackgroundTaskUpdate },
    McpServers { servers: Vec<McpServerState> },
    TurnStarted,
    TurnOpened { origin: TurnOrigin },
    TurnEnded { stop_reason: String, usage: Option<TurnUsage>, duration_ms: Option<i64> },
    TurnFailed { message: String },
    Permission { request_id: String, request: PermissionRequest },
    Elicitation { request_id: String, elicitation: ElicitationRequest },
    Withdrawn { request_id: String, interaction: SessionInteraction },
    Answered { request_id: String, interaction: SessionInteraction, decision: Option<PermissionDecision>, response: Option<Value>, withdrawn: bool },
    Exited { code: i32, stderr_tail: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskTimeout {
    pub ms: u64,
    pub message: String,
}

struct PassNote {
    tool_name: String,
    command: Option<String>,
    at: i64,
}

struct GuardNote {
    tool_name: String,
    command: Option<String>,
    reason: String,
    at: i64,
}

struct AnnouncedCall {
    name: String,
    at: i64,
}

struct AnnounceWaiter {
    name: String,
    heard: Deferred<bool>,
}

struct Dispatch {
    input: PromptInput,
    reply: Reply,
}

struct Reply {
    settle: Option<PromptSettle>,
    done: Option<Deferred<Result<TurnResult>>>,
}

impl Reply {
    fn drop_with(self, error: Error) {
        self.finish(PromptOutcome::Dropped, Err(error));
    }

    fn finish(self, outcome: PromptOutcome, result: Result<TurnResult>) {
        if let Some(settle) = self.settle {
            settle(outcome);
        }
        if let Some(done) = self.done {
            done.resolve(result);
        }
    }
}

pub struct AgentSession {
    pub id: String,
    pub agent: AgentKind,
    pub definition: Rc<dyn AgentDefinition>,
    pub spec: AgentSessionSpec,
    pub open: SessionOpen,
    pub exited: Deferred<()>,
    preferences: Option<SessionPreferences>,
    auto_allow: Option<AutoAllow>,
    policy: SessionPolicy,
    given: Option<Rc<dyn AgentConnection>>,
    claims: Rc<SessionClaims>,
    connection: RefCell<Option<Rc<dyn AgentConnection>>>,
    listeners: Listeners<SessionEvent>,
    started: Cell<bool>,
    ready: Cell<bool>,
    ended: Cell<bool>,
    replaying: Cell<bool>,
    pid: Cell<Option<u32>>,
    stderr_tail: RefCell<String>,
    session_id: RefCell<Option<String>>,
    abilities: RefCell<SessionAbilities>,
    version: RefCell<Option<AgentVersionStatus>>,
    modes: RefCell<Vec<SessionMode>>,
    mode: RefCell<Option<String>>,
    config_options: RefCell<Vec<SessionConfigOption>>,
    in_flight: Cell<i64>,
    agent_turn: Cell<bool>,
    turn_started_at: Cell<Option<i64>>,
    turn_open: Cell<bool>,
    waiting: RefCell<Vec<Dispatch>>,
    decisions: RefCell<IndexMap<String, Deferred<PermissionDecision>>>,
    forms: RefCell<IndexMap<String, Deferred<Value>>>,
    request_counter: Cell<u64>,
    withdrawn: RefCell<IndexSet<String>>,
    guard_notes: RefCell<Vec<GuardNote>>,
    pass_notes: RefCell<Vec<PassNote>>,
    announced_calls: RefCell<IndexMap<String, AnnouncedCall>>,
    announce_waiters: RefCell<Vec<AnnounceWaiter>>,
    opened: Deferred<Result<SessionOpened>>,
}

struct SessionEvents {
    session: Weak<AgentSession>,
    alive: RefCell<Option<Rc<AgentSession>>>,
}

impl AgentConnectionEvents for SessionEvents {
    fn update(&self, update: SessionUpdate) {
        if let Some(session) = self.session.upgrade() {
            session.receive_update(update);
        }
    }

    fn permission(&self, request: PermissionRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>> {
        match self.session.upgrade() {
            Some(session) => session.receive_permission(request, withdrawn),
            None => ready(Ok(PermissionDecision::Cancelled)),
        }
    }

    fn elicitation(&self, request: ElicitationRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        match self.session.upgrade() {
            Some(session) => session.receive_elicitation(request, withdrawn),
            None => ready(Ok(cancelled_form())),
        }
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        if let Some(session) = self.session.upgrade() {
            session.emit(SessionEvent::BackgroundTask { update });
        }
    }

    fn mcp_servers(&self, servers: Vec<McpServerState>) {
        if let Some(session) = self.session.upgrade() {
            session.emit(SessionEvent::McpServers { servers });
        }
    }

    fn agent_turn(&self, event: AgentTurnEvent) {
        if let Some(session) = self.session.upgrade() {
            session.receive_agent_turn(event);
        }
    }

    fn exited(&self, code: i32, stderr_tail: String) {
        let alive = self.alive.take();
        if let Some(session) = self.session.upgrade() {
            session.process_exited(code, stderr_tail);
        }
        drop(alive);
    }
}

fn cancelled_form() -> Value {
    value!({ "action": "cancel" })
}

fn session_ended() -> Error {
    AgentError::closed(t!("The session has ended."))
}

fn not_running() -> Error {
    AgentError::closed(t!("The session isn't running."))
}

impl AgentSession {
    pub fn new(init: AgentSessionInit) -> Rc<Self> {
        Rc::new(AgentSession {
            id: init.id,
            agent: init.agent.kind(),
            definition: init.agent,
            spec: init.spec,
            open: init.open.unwrap_or(SessionOpen::New),
            exited: Deferred::new(),
            preferences: init.preferences,
            auto_allow: init.auto_allow,
            policy: init.policy,
            given: init.connection,
            claims: init.claims.unwrap_or_else(SessionClaims::shared),
            connection: RefCell::new(None),
            listeners: Listeners::new(),
            started: Cell::new(false),
            ready: Cell::new(false),
            ended: Cell::new(false),
            replaying: Cell::new(false),
            pid: Cell::new(None),
            stderr_tail: RefCell::default(),
            session_id: RefCell::new(None),
            abilities: RefCell::new(NO_SESSION_ABILITIES),
            version: RefCell::new(None),
            modes: RefCell::default(),
            mode: RefCell::new(None),
            config_options: RefCell::default(),
            in_flight: Cell::new(0),
            agent_turn: Cell::new(false),
            turn_started_at: Cell::new(None),
            turn_open: Cell::new(false),
            waiting: RefCell::default(),
            decisions: RefCell::default(),
            forms: RefCell::default(),
            request_counter: Cell::new(0),
            withdrawn: RefCell::default(),
            guard_notes: RefCell::default(),
            pass_notes: RefCell::default(),
            announced_calls: RefCell::default(),
            announce_waiters: RefCell::default(),
            opened: Deferred::new(),
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid.get()
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr_tail.borrow().clone()
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.borrow().clone().or_else(|| match &self.open {
            SessionOpen::Resume { session_id, .. } => Some(session_id.clone()),
            _ => None,
        })
    }

    pub fn abilities(&self) -> SessionAbilities {
        *self.abilities.borrow()
    }

    pub fn version(&self) -> Option<AgentVersionStatus> {
        self.version.borrow().clone()
    }

    pub fn is_ready(&self) -> bool {
        self.ready.get()
    }

    pub fn is_open(&self) -> bool {
        self.connection.borrow().is_some() && self.has_session_id() && !self.ended.get()
    }

    pub fn has_exited(&self) -> bool {
        self.ended.get()
    }

    pub fn is_running(&self) -> bool {
        self.connected().is_some_and(|connection| connection.is_running())
    }

    pub fn turn_active(&self) -> bool {
        self.in_flight.get() > 0 || self.agent_turn.get()
    }

    pub fn open_prompts(&self) -> i64 {
        self.in_flight.get()
    }

    pub fn replaying(&self) -> bool {
        self.replaying.get()
    }

    pub fn modes(&self) -> Vec<SessionMode> {
        self.modes.borrow().clone()
    }

    pub fn mode(&self) -> Option<String> {
        self.mode.borrow().clone()
    }

    pub fn config_options(&self) -> Vec<SessionConfigOption> {
        self.config_options.borrow().clone()
    }

    pub fn listen(&self, listener: impl Fn(&SessionEvent) + 'static) -> Unsubscribe {
        self.listeners.add(listener)
    }

    fn emit(&self, event: SessionEvent) {
        self.listeners.emit(&event);
    }

    fn connected(&self) -> Option<Rc<dyn AgentConnection>> {
        self.connection.borrow().clone()
    }

    fn has_session_id(&self) -> bool {
        self.session_id.borrow().is_some()
    }

    pub fn start(self: &Rc<Self>) -> Result<()> {
        self.start_with(|| ())
    }

    pub fn start_with(self: &Rc<Self>, spawned: impl FnOnce()) -> Result<()> {
        if self.started.get() {
            return Ok(());
        }
        if let SessionOpen::Resume { session_id, .. } = &self.open
            && let Err(error) = self.claims.claim(session_id, &self.id)
        {
            self.exited.resolve(());
            return Err(error);
        }
        self.started.set(true);
        let connection = self.launch()?;
        spawned();
        self.boot(connection);
        Ok(())
    }

    fn launch(self: &Rc<Self>) -> Result<Rc<dyn AgentConnection>> {
        self.connect().inspect_err(|_| {
            self.claims.release_all(&self.id);
            self.exited.resolve(());
        })
    }

    fn connect(self: &Rc<Self>) -> Result<Rc<dyn AgentConnection>> {
        self.definition.validate(&self.spec)?;
        let connection = match &self.given {
            Some(connection) => connection.clone(),
            None => self.definition.connect(self.spec.clone(), self.open.clone(), None)?,
        };
        *self.connection.borrow_mut() = Some(connection.clone());
        let events = Rc::new(SessionEvents { session: Rc::downgrade(self), alive: RefCell::new(Some(self.clone())) });
        match connection.start(events.clone()) {
            Ok(pid) => self.pid.set(pid),
            Err(error) => {
                events.alive.take();
                return Err(error);
            }
        }
        Ok(connection)
    }

    pub fn ask<Answer: 'static>(
        self: &Rc<Self>,
        ask: impl FnOnce(Rc<dyn AgentConnection>) -> LocalFuture<Result<Answer>>,
        timeout: AskTimeout,
    ) -> LocalFuture<Result<Answer>> {
        if self.started.get() {
            return ready(Err(AgentError::new(AgentErrorCode::Busy, t!("This session has already started."))));
        }
        self.started.set(true);
        let connection = match self.launch() {
            Ok(connection) => connection,
            Err(error) => return ready(Err(error)),
        };
        let asking = ask(connection.clone());
        detached(async move {
            let answer = rt::within(timeout.ms, asking).await.unwrap_or_else(|| Err(AgentError::new(AgentErrorCode::Timeout, timeout.message)));
            connection.close_input();
            if !wait_for_exit(&connection, ASK_GRACE_SECONDS).await {
                connection.signal(libc::SIGTERM);
            }
            answer
        })
    }

    pub fn opened(&self) -> LocalFuture<Result<SessionOpened>> {
        let opened = self.opened.clone();
        boxed(async move { opened.wait().await })
    }

    fn boot(self: &Rc<Self>, connection: Rc<dyn AgentConnection>) {
        let replays = matches!(self.open, SessionOpen::Resume { replay: true, .. } | SessionOpen::Fork { .. });
        if replays {
            self.set_replaying(true);
        }
        let opening = rt::attempt(|| connection.open()).unwrap_or_else(|panic| ready(Err(panic)));
        let session = self.clone();
        rt::spawn(async move {
            let opened = rt::caught(opening).await.flatten();
            if replays {
                session.set_replaying(false);
            }
            match opened {
                Ok(opened) => session.settle_open(opened).await,
                Err(error) => session.boot_failed(error),
            }
        });
    }

    async fn settle_open(self: Rc<Self>, opened: SessionOpened) {
        self.abilities.replace(opened.abilities);
        self.session_id.replace(Some(opened.session_id.clone()));
        self.version.replace(Some(version_status(self.agent, opened.agent_version.as_deref())));
        if !matches!(self.open, SessionOpen::Resume { .. }) {
            self.claims.adopt(&opened.session_id, &self.id);
        }
        if let Some(modes) = &opened.modes {
            self.modes.replace(modes.modes.clone());
            if modes.current.is_some() {
                self.mode.replace(modes.current.clone());
            }
        }
        if let Some(options) = &opened.config_options {
            self.track_config(options);
        }
        self.emit(SessionEvent::Opened { opened: opened.clone() });
        self.opened.resolve(Ok(opened));
        self.apply_preferences().await;
        self.ready.set(true);
        self.emit(SessionEvent::Ready);
        for dispatch in self.waiting.take() {
            self.send(dispatch);
        }
    }

    fn boot_failed(self: &Rc<Self>, error: Error) {
        let message = if agent_error_code(&error) == Some(AgentErrorCode::AuthRequired) {
            self.definition.login_hint()
        } else {
            t!("Couldn't start the session: {error}", error = connection_error_text(&error))
        };
        self.emit(SessionEvent::Failed { message, error: error.clone() });
        self.opened.resolve(Err(error.clone()));
        self.drop_waiting(&error);
        rt::spawn(self.close(SessionClose::default()));
    }

    fn set_replaying(&self, active: bool) {
        self.replaying.set(active);
        self.emit(SessionEvent::Replay { active });
    }

    fn track_config(&self, options: &[SessionConfigOption]) {
        self.config_options.replace(options.to_vec());
        if let Some(mode) = config_by_category(Some(options), "mode") {
            self.mode.replace(Some(mode.current_value.clone()));
        }
    }

    fn preferred_config(&self, category: &str, value: &str) -> Option<String> {
        let options = self.config_options.borrow();
        if let Some(option) = config_by_category(Some(&options), category) {
            let settable = option.current_value != value && option.options.iter().any(|choice| choice.value == value);
            return settable.then(|| option.id.clone());
        }
        let modal = category == "mode" && self.modes.borrow().iter().any(|mode| mode.id == value) && self.mode.borrow().as_deref() != Some(value);
        modal.then(|| "mode".to_owned())
    }

    async fn apply_preferences(self: &Rc<Self>) {
        let Some(preferences) = &self.preferences else { return };
        let mode = preferences.mode.as_deref().map(|mode| canonical_mode_id(mode).to_owned());
        let wanted = [("model", preferences.model.clone()), ("thought_level", preferences.effort.clone()), ("mode", mode)];
        for (category, value) in wanted {
            let Some(value) = value else { continue };
            if let Some(config_id) = self.preferred_config(category, &value) {
                let _ = self.set_config(&config_id, &value).await;
            }
        }
    }

    fn receive_update(&self, update: SessionUpdate) {
        if let SessionUpdate::ToolCall { update, .. } = &update
            && let Some(name) = &update.name
        {
            self.announce(&update.tool_call_id, name);
        }
        match &update {
            SessionUpdate::ConfigOptions { options } => self.track_config(options),
            SessionUpdate::Mode { mode_id } => {
                self.mode.replace(Some(mode_id.clone()));
            }
            SessionUpdate::ConversationReset { session_id } => {
                self.session_id.replace(Some(session_id.clone()));
                self.claims.adopt(session_id, &self.id);
            }
            _ => {}
        }
        self.emit(SessionEvent::Update { update });
    }

    fn receive_agent_turn(&self, event: AgentTurnEvent) {
        if self.ended.get() {
            return;
        }
        match event {
            AgentTurnEvent::Began => {
                if self.turn_active() {
                    return;
                }
                self.agent_turn.set(true);
                self.turn_started_at.set(Some(now_ms()));
                self.turn_open.set(true);
                self.emit(SessionEvent::TurnStarted);
                self.emit(SessionEvent::TurnOpened { origin: TurnOrigin::Agent });
            }
            AgentTurnEvent::Ended { result, failure } => {
                self.agent_turn.set(false);
                if self.in_flight.get() > 0 {
                    return;
                }
                self.close_turn(match failure {
                    Some(message) => Err(message),
                    None => Ok(result),
                });
            }
        }
    }

    fn announce(&self, tool_call_id: &str, name: &str) {
        if !name.starts_with("mcp__") || self.replaying.get() || self.announced_calls.borrow().contains_key(tool_call_id) {
            return;
        }
        self.announced_calls.borrow_mut().insert(tool_call_id.to_owned(), AnnouncedCall { name: name.to_owned(), at: now_ms() });
        let waiter = {
            let mut waiters = self.announce_waiters.borrow_mut();
            let index = waiters.iter().position(|waiter| waiter.name == name);
            index.map(|index| waiters.remove(index))
        };
        if let Some(waiter) = waiter {
            self.consume_announced(name);
            waiter.heard.resolve(true);
        }
    }

    fn consume_announced(&self, name: &str) -> bool {
        let now = now_ms();
        let mut calls = self.announced_calls.borrow_mut();
        while let Some((id, stale)) = calls.iter().find_map(|(id, call)| {
            let stale = now - call.at > ANNOUNCED_LIFE_MS;
            (stale || call.name == name).then(|| (id.clone(), stale))
        }) {
            calls.shift_remove(&id);
            if !stale {
                return true;
            }
        }
        false
    }

    pub fn announced(self: &Rc<Self>, name: &str) -> LocalFuture<bool> {
        self.announced_within(name, ANNOUNCE_WAIT_MS)
    }

    pub fn announced_within(self: &Rc<Self>, name: &str, timeout_ms: u64) -> LocalFuture<bool> {
        if self.consume_announced(name) {
            return ready(true);
        }
        let heard = Deferred::new();
        self.announce_waiters.borrow_mut().push(AnnounceWaiter { name: name.to_owned(), heard: heard.clone() });
        let (session, waiting) = (Rc::downgrade(self), heard.clone());
        rt::set_timeout(timeout_ms, move || {
            if let Some(session) = session.upgrade() {
                session.announce_waiters.borrow_mut().retain(|waiter| !waiter.heard.same(&waiting));
            }
            waiting.resolve(false);
        });
        boxed(async move { heard.wait().await })
    }

    fn next_request_id(&self, prefix: &str) -> String {
        self.request_counter.set(self.request_counter.get() + 1);
        format!("{prefix}-{}", self.request_counter.get())
    }

    fn when_withdrawn(self: &Rc<Self>, withdrawn: Option<AbortSignal>, request_id: String, interaction: SessionInteraction) {
        let Some(withdrawn) = withdrawn else { return };
        let session = Rc::downgrade(self);
        withdrawn.on_abort(move || {
            if let Some(session) = session.upgrade() {
                session.withdraw(&request_id, interaction);
            }
        });
    }

    fn allowed(&self, request: &PermissionRequest) -> Option<PermissionDecision> {
        option_of(&request.options, PermissionWant::Allow).map(|option| PermissionDecision::Selected { option_id: option.option_id.clone(), feedback: None })
    }

    fn receive_permission(self: &Rc<Self>, decoded: PermissionRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<PermissionDecision>> {
        if self.ended.get() {
            return ready(Ok(PermissionDecision::Cancelled));
        }
        self.announce(&decoded.tool_use_id, &decoded.tool_name);
        let always = self.auto_allow.as_ref().is_some_and(|allow| allow(&decoded.tool_name, &decoded.input))
            || self.spec.allowed_tools.as_ref().is_some_and(|tools| tools.contains(&decoded.tool_name));
        if always && let Some(decision) = self.allowed(&decoded) {
            return ready(Ok(decision));
        }
        let request = self.with_guard_reason(decoded);
        if request.auto_approve == Some(true)
            && request.guard_reason.is_none()
            && (self.spec.gate_command.is_none() || self.take_pass(&request))
            && let Some(decision) = self.allowed(&request)
        {
            return ready(Ok(decision));
        }
        if let Some(decide) = &self.policy.permission {
            return decide(request);
        }
        let request_id = self.next_request_id("perm");
        let decision = Deferred::new();
        self.decisions.borrow_mut().insert(request_id.clone(), decision.clone());
        self.emit(SessionEvent::Permission { request_id: request_id.clone(), request });
        self.when_withdrawn(withdrawn, request_id, SessionInteraction::Permission);
        boxed(async move { Ok(decision.wait().await) })
    }

    fn receive_elicitation(self: &Rc<Self>, elicitation: ElicitationRequest, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        if self.ended.get() {
            return ready(Ok(cancelled_form()));
        }
        if let Some(answer) = &self.policy.elicitation {
            return answer(elicitation);
        }
        let request_id = self.next_request_id("ask");
        let response = Deferred::new();
        self.forms.borrow_mut().insert(request_id.clone(), response.clone());
        self.emit(SessionEvent::Elicitation { request_id: request_id.clone(), elicitation });
        self.when_withdrawn(withdrawn, request_id, SessionInteraction::Elicitation);
        boxed(async move { Ok(response.wait().await) })
    }

    fn withdraw(&self, request_id: &str, interaction: SessionInteraction) {
        if !self.decisions.borrow().contains_key(request_id) && !self.forms.borrow().contains_key(request_id) {
            return;
        }
        self.withdrawn.borrow_mut().insert(request_id.to_owned());
        self.emit(SessionEvent::Withdrawn { request_id: request_id.to_owned(), interaction });
        match interaction {
            SessionInteraction::Permission => self.respond(request_id, PermissionDecision::Cancelled),
            SessionInteraction::Elicitation => self.answer(request_id, cancelled_form()),
        };
    }

    fn with_guard_reason(&self, request: PermissionRequest) -> PermissionRequest {
        if request.guard_reason.is_some() {
            return request;
        }
        let now = now_ms();
        let command = self.definition.gate().command(&request.input);
        let tool_name = self.definition.gate().tool_name(&request.tool_name);
        let mut notes = self.guard_notes.borrow_mut();
        notes.retain(|note| now - note.at < NOTE_LIFE_MS);
        match notes.iter().position(|note| note.tool_name == tool_name && (note.command.is_none() || note.command == command)) {
            Some(index) => PermissionRequest { guard_reason: Some(notes.remove(index).reason), ..request },
            None => request,
        }
    }

    pub fn note_guard(&self, tool_name: &str, command: Option<&str>, reason: &str) {
        self.guard_notes.borrow_mut().push(GuardNote {
            tool_name: tool_name.to_owned(),
            command: command.map(str::to_owned),
            reason: reason.to_owned(),
            at: now_ms(),
        });
    }

    pub fn note_passed(&self, tool_name: &str, command: Option<&str>) {
        let now = now_ms();
        let mut notes = self.pass_notes.borrow_mut();
        notes.retain(|note| now - note.at < NOTE_LIFE_MS);
        notes.push(PassNote { tool_name: tool_name.to_owned(), command: command.map(str::to_owned), at: now });
    }

    fn take_pass(&self, request: &PermissionRequest) -> bool {
        let now = now_ms();
        let command = self.definition.gate().command(&request.input);
        let tool_name = self.definition.gate().tool_name(&request.tool_name);
        let mut notes = self.pass_notes.borrow_mut();
        let index = notes.iter().position(|note| now - note.at < NOTE_LIFE_MS && note.tool_name == tool_name && note.command == command);
        index.map(|index| notes.remove(index)).is_some()
    }

    fn process_exited(&self, code: i32, stderr_tail: String) {
        if self.ended.get() {
            return;
        }
        self.exited.resolve(());
        self.stderr_tail.replace(stderr_tail.clone());
        self.claims.release_all(&self.id);
        self.drop_waiting(&session_ended());
        self.withdraw_pending();
        self.ended.set(true);
        let tail = text::trim(&stderr_tail);
        self.opened.resolve(Err(match tail.rsplit('\n').next() {
            Some(last) if !tail.is_empty() => AgentError::closed(last),
            _ => session_ended(),
        }));
        self.emit(SessionEvent::Exited { code, stderr_tail });
    }

    fn drop_waiting(&self, error: &Error) {
        for dispatch in self.waiting.take() {
            dispatch.reply.drop_with(error.clone());
        }
    }

    pub fn dispatch(self: &Rc<Self>, input: PromptInput, settle: Option<PromptSettle>) {
        self.enqueue(Dispatch { input, reply: Reply { settle, done: None } });
    }

    pub fn prompt(self: &Rc<Self>, input: PromptInput) -> LocalFuture<Result<TurnResult>> {
        let done = Deferred::new();
        self.enqueue(Dispatch { input, reply: Reply { settle: None, done: Some(done.clone()) } });
        boxed(async move { done.wait().await })
    }

    fn enqueue(self: &Rc<Self>, dispatch: Dispatch) {
        if self.in_flight.get() == 0 {
            self.turn_started_at.set(Some(now_ms()));
        }
        if self.ready.get() {
            self.send(dispatch);
        } else if self.ended.get() {
            dispatch.reply.drop_with(session_ended());
        } else {
            self.waiting.borrow_mut().push(dispatch);
        }
    }

    fn live(&self) -> Option<Rc<dyn AgentConnection>> {
        self.connected().filter(|_| self.has_session_id() && !self.ended.get())
    }

    fn send(self: &Rc<Self>, Dispatch { input, reply }: Dispatch) {
        let Some(connection) = self.live() else { return reply.drop_with(not_running()) };
        self.in_flight.set(self.in_flight.get() + 1);
        if !self.turn_open.replace(true) {
            self.emit(SessionEvent::TurnOpened { origin: TurnOrigin::Prompt });
        }
        let answering = rt::attempt(|| connection.prompt(input)).unwrap_or_else(|panic| ready(Err(panic)));
        let session = self.clone();
        rt::spawn(async move {
            match rt::caught(answering).await.flatten() {
                Ok(result) => {
                    reply.finish(PromptOutcome::Accepted, Ok(result.clone()));
                    session.prompt_settled(Ok(result));
                }
                Err(error) => {
                    let message = connection_error_text(&error);
                    reply.drop_with(error);
                    if session.ended.get() {
                        session.in_flight.set((session.in_flight.get() - 1).max(0));
                    } else {
                        session.prompt_settled(Err(message));
                    }
                }
            }
        });
    }

    fn prompt_settled(&self, outcome: Result<TurnResult, String>) {
        self.in_flight.set((self.in_flight.get() - 1).max(0));
        if self.in_flight.get() > 0 {
            return;
        }
        self.agent_turn.set(false);
        self.close_turn(outcome);
    }

    fn close_turn(&self, outcome: Result<TurnResult, String>) {
        let duration_ms = self.turn_started_at.take().map(|started| now_ms() - started);
        self.turn_open.set(false);
        self.emit(match outcome {
            Ok(result) => SessionEvent::TurnEnded { stop_reason: result.stop_reason, usage: result.usage, duration_ms },
            Err(message) => SessionEvent::TurnFailed { message },
        });
    }

    pub fn steer(&self, input: PromptInput) -> LocalFuture<SteerOutcome> {
        let Some(connection) = self.connected().filter(|_| self.abilities.borrow().steering && !self.ended.get()) else { return ready(SteerOutcome::Idle) };
        if self.in_flight.get() == 0 {
            self.turn_started_at.set(Some(now_ms()));
        }
        let steering = connection.steer(input);
        boxed(async move { steering.await.unwrap_or(SteerOutcome::Idle) })
    }

    pub fn cancel(&self) {
        if let Some(connection) = self.connected().filter(|_| self.has_session_id()) {
            connection.cancel();
        }
    }

    fn withdraw_pending(&self) {
        for (_, decision) in self.decisions.take() {
            decision.resolve(PermissionDecision::Cancelled);
        }
        for (_, response) in self.forms.take() {
            response.resolve(cancelled_form());
        }
    }

    pub fn respond(&self, request_id: &str, decision: PermissionDecision) -> bool {
        let Some(waiting) = self.decisions.borrow_mut().shift_remove(request_id) else { return false };
        waiting.resolve(decision.clone());
        let withdrawn = self.withdrawn.borrow_mut().shift_remove(request_id);
        self.emit(SessionEvent::Answered {
            request_id: request_id.to_owned(),
            interaction: SessionInteraction::Permission,
            decision: Some(decision),
            response: None,
            withdrawn,
        });
        true
    }

    pub fn answer(&self, request_id: &str, response: Value) -> bool {
        let Some(waiting) = self.forms.borrow_mut().shift_remove(request_id) else { return false };
        waiting.resolve(response.clone());
        let withdrawn = self.withdrawn.borrow_mut().shift_remove(request_id);
        self.emit(SessionEvent::Answered {
            request_id: request_id.to_owned(),
            interaction: SessionInteraction::Elicitation,
            decision: None,
            response: Some(response),
            withdrawn,
        });
        true
    }

    pub fn set_config(self: &Rc<Self>, config_id: &str, value: &str) -> LocalFuture<Result<()>> {
        let Some(connection) = self.connected().filter(|_| self.has_session_id()) else { return ready(Ok(())) };
        let setting = connection.set_config(config_id, value);
        let (session, config_id, value) = (self.clone(), config_id.to_owned(), value.to_owned());
        detached(async move {
            let options = setting.await?.unwrap_or_else(|| {
                let mut options = session.config_options();
                for option in options.iter_mut().filter(|option| option.id == config_id) {
                    option.current_value = value.clone();
                }
                options
            });
            session.receive_update(SessionUpdate::ConfigOptions { options });
            Ok(())
        })
    }

    pub fn list_sessions(&self, cwd: &str) -> LocalFuture<Vec<ListedSession>> {
        let Some(connection) = self.connected().filter(|_| !self.ended.get()) else { return ready(Vec::new()) };
        let listing = connection.list_sessions(cwd);
        boxed(async move { listing.await.unwrap_or_default() })
    }

    pub fn fork(&self, point: Option<ForkPoint>) -> LocalFuture<Result<SessionOpen>> {
        let Some(connection) = self.live() else { return ready(Err(not_running())) };
        if !self.abilities.borrow().fork {
            return ready(Err(AgentError::unsupported(t!("This agent can't fork the conversation."))));
        }
        connection.fork(point)
    }

    fn able<T>(&self, able: impl Fn(&SessionAbilities) -> bool, call: impl FnOnce(&dyn AgentConnection) -> Option<T>) -> Option<T> {
        let able = able(&self.abilities.borrow()) && !self.ended.get();
        self.connected().filter(|_| able).and_then(|connection| call(&*connection))
    }

    pub fn side_question(&self, question: &str) -> LocalFuture<Result<Option<String>>> {
        self.able(|abilities| abilities.side_question, |connection| connection.side_question(question))
            .unwrap_or_else(|| ready(Err(AgentError::unsupported(t!("This session can't take side questions.")))))
    }

    pub fn stop_task(&self, task_id: &str) -> LocalFuture<Result<()>> {
        self.able(|abilities| abilities.stop_task, |connection| connection.stop_task(task_id))
            .unwrap_or_else(|| ready(Err(AgentError::unsupported(t!("This session can't stop tasks one by one.")))))
    }

    pub fn task_output(&self, task_id: &str) -> LocalFuture<Result<Option<TaskOutput>>> {
        self.able(|abilities| abilities.task_output, |connection| connection.task_output(task_id)).unwrap_or_else(|| ready(Ok(None)))
    }

    pub fn rewind_files(&self, point: ForkPoint, dry_run: bool) -> LocalFuture<Result<FileRewind>> {
        self.able(|abilities| abilities.file_rewind, |connection| connection.rewind_files(point, dry_run))
            .unwrap_or_else(|| ready(Err(AgentError::unsupported(t!("This session can't rewind files to the agent's checkpoints.")))))
    }

    pub fn reload(&self) -> LocalFuture<Result<ReloadOutcome>> {
        self.able(|abilities| abilities.reload, |connection| connection.reload())
            .unwrap_or_else(|| ready(Err(AgentError::unsupported(t!("This session can't reload mid-session. Changes load in new sessions.")))))
    }

    pub fn inspect(&self, topic: AgentInspectTopic) -> LocalFuture<Vec<InspectSection>> {
        match self.able(|abilities| abilities.inspect, |connection| connection.inspect(topic)) {
            Some(inspecting) => boxed(async move { inspecting.await.unwrap_or_default() }),
            None => ready(Vec::new()),
        }
    }

    pub fn send_to_background(&self, tool_use_id: Option<&str>) -> LocalFuture<Result<()>> {
        self.able(|abilities| abilities.background, |connection| connection.send_to_background(tool_use_id))
            .unwrap_or_else(|| ready(Err(AgentError::unsupported(t!("This session can't send running work to the background.")))))
    }

    pub fn rename(&self, title: &str) -> LocalFuture<Result<()>> {
        self.able(|abilities| abilities.rename, |connection| connection.rename(title))
            .unwrap_or_else(|| ready(Err(AgentError::unsupported(t!("This session can't save the title to the agent's history.")))))
    }

    pub fn mcp(&self) -> Option<Rc<dyn AgentMcpControl>> {
        self.able(|abilities| abilities.mcp_control, |connection| connection.mcp())
    }

    pub fn subagents(&self) -> Option<Rc<dyn AgentSubagents>> {
        self.connected().filter(|_| !self.ended.get()).and_then(|connection| connection.subagents())
    }

    fn running(&self) -> Option<Rc<dyn AgentConnection>> {
        self.connected().filter(|connection| connection.is_running())
    }

    pub fn close(self: &Rc<Self>, options: SessionClose) -> LocalFuture<()> {
        if self.running().is_none() {
            return ready(());
        }
        if !self.turn_active() {
            return self.shutdown(options);
        }
        self.withdraw_pending();
        self.cancel();
        let session = self.clone();
        detached(async move {
            rt::sleep(300).await;
            session.shutdown(options).await;
        })
    }

    pub fn close_conversation(&self, options: SessionClose) -> LocalFuture<()> {
        let Some(connection) = self.running() else { return ready(()) };
        let closing = connection.close(options);
        detached(async move {
            let _ = rt::caught(closing).await;
        })
    }

    pub fn shutdown(self: &Rc<Self>, options: SessionClose) -> LocalFuture<()> {
        let Some(connection) = self.running() else { return ready(()) };
        let closing = connection.close(options);
        let session = self.clone();
        detached(async move {
            let _ = rt::caught(closing).await;
            connection.close_input();
            stop(&connection).await;
            if !connection.is_running() {
                session.claims.release_all(&session.id);
            }
        })
    }

    pub fn dismiss(&self) -> LocalFuture<()> {
        let Some(connection) = self.connected() else { return ready(()) };
        let closing = self.has_session_id().then(|| connection.close(SessionClose::default()));
        let end = move || {
            connection.close_input();
            connection.signal(libc::SIGTERM);
        };
        let Some(closing) = closing else {
            end();
            return ready(());
        };
        detached(async move {
            let _ = rt::caught(closing).await;
            end();
        })
    }

    pub fn terminate_now(&self) {
        if let Some(connection) = self.connected() {
            connection.close_input();
            connection.signal(libc::SIGTERM);
        }
    }
}

async fn stop(connection: &Rc<dyn AgentConnection>) {
    if wait_for_exit(connection, GRACE_SECONDS).await {
        return;
    }
    connection.signal(libc::SIGTERM);
    if wait_for_exit(connection, GRACE_SECONDS).await {
        return;
    }
    connection.signal(libc::SIGKILL);
    wait_for_exit(connection, 1).await;
}

async fn wait_for_exit(connection: &Rc<dyn AgentConnection>, seconds: i64) -> bool {
    let deadline = now_ms() + seconds * 1000;
    while connection.is_running() && now_ms() < deadline {
        rt::sleep(100).await;
    }
    !connection.is_running()
}
