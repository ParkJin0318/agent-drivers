use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::{Rc, Weak};

use agent_core::promise::{promise, run_now};
use agent_core::uri::encode_uri;
use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentError, AgentErrorCode, AgentGateDialect, AgentInspectTopic, AgentLaunchCommand, AgentMcpControl, AgentOptions,
    AgentProcess, AgentSessionSpec, AgentTransport, AgentTurnEvent, FileRewind, ForkPoint, GateDecision, InspectSection, ListedSession, McpSignIn, OpenedModes,
    PromptFile, PromptInput, ReloadOutcome, SessionAbilities, SessionClose, SessionOpen, SessionOpened, SteerOutcome, TaskOutput, TurnResult,
};
use agent_protocol::{
    BackgroundTaskUpdate, JsonObject, McpAction, McpServerState, PlanUsage, PlanUsageLimit, PromptOrigin, SessionConfigOption, SessionUpdate, TurnUsage,
    context_usage_from_response, jarr, jget, jnum, jobj, jstr, jstring, plan_reset_label, t,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jskit::regex::RegexExt;
use jskit::rt::{self, AbortSignal, Deferred, LocalFuture, ready};
use jskit::text::trim;
use jskit::time::now_ms;
use jskit::{Num, Result, err, json as js, re};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent::{CLAUDE_GATED_TOOLS, ClaudeGate, ClaudeLaunchSession, is_root};
use crate::history::title_of_file;
use crate::inspect::{hook_sections, permission_sections, status_sections};
use crate::messages::{ClaudeStream, ClaudeStreamSink, decode_commands, decode_mcp_servers};
use crate::options::{ClaudeChoices, available_modes, change_requests, config_options, current_model, decode_models};
use crate::permissions::{ask_user_question, claude_permission, mcp_elicitation};
use crate::transcript::{
    claude_fork_target, claude_human_turn, claude_transcript_path, list_claude_sessions, read_claude_chain, read_claude_subagents, read_claude_transcript,
};
use crate::wire::{ClaudeWire, ClaudeWireHandlers};

pub struct ClaudeConnectionInit {
    pub spec: AgentSessionSpec,
    pub open: SessionOpen,
    pub command: Box<dyn Fn(&ClaudeLaunchSession) -> AgentLaunchCommand>,
    pub transport: Option<Rc<dyn AgentTransport>>,
}

const GATE_CALLBACK: &str = "drivers_gate";
const SKILL_SHELL_GATE_CALLBACK: &str = "drivers_gate_skill_shell";
const GATE_TIMEOUT_SECONDS: u64 = 60;

fn gate_event(callback: Option<&str>) -> Option<&'static str> {
    match callback? {
        GATE_CALLBACK => Some("PreToolUse"),
        SKILL_SHELL_GATE_CALLBACK => Some("PreSkillShellCommand"),
        _ => None,
    }
}

fn usage_windows() -> [(&'static str, String); 4] {
    [
        ("five_hour", t!("5-hour limit")),
        ("seven_day", t!("Weekly · All models")),
        ("seven_day_opus", t!("Weekly · Opus")),
        ("seven_day_sonnet", t!("Weekly · Sonnet")),
    ]
}

fn file_link(file: &PromptFile) -> String {
    let name = file.path.split('/').rfind(|part| !part.is_empty()).unwrap_or(&file.path);
    format!("[@{name}{}](file://{})", if file.directory { "/" } else { "" }, encode_uri(&file.path))
}

pub fn claude_content(input: &PromptInput) -> Vec<Value> {
    let mut blocks: Vec<Value> = Vec::new();
    for image in &input.images {
        blocks.push(json!({ "type": "image", "source": { "type": "base64", "media_type": image.media_type, "data": STANDARD.encode(&image.data) } }));
    }
    if !trim(&input.text).is_empty() {
        blocks.push(json!({ "type": "text", "text": input.text }));
    }
    for file in &input.files {
        blocks.push(json!({ "type": "text", "text": file_link(file) }));
    }
    if blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": "" }));
    }
    blocks
}

fn logged_out(account: Option<&Value>) -> bool {
    if jobj(account).is_none() {
        return false;
    }
    let source = |key: &str| jstr(jget(account, &[key])).is_some_and(|value| value != "none");
    jstr(jget(account, &["email"])).is_none()
        && !source("tokenSource")
        && !source("apiKeySource")
        && jstr(jget(account, &["apiProvider"])).is_none_or(|provider| provider == "firstParty")
}

fn gate_answer(event: &str, decision: Option<&GateDecision>) -> Value {
    let output = ClaudeGate.output(decision);
    match jobj(output.get("hookSpecificOutput")).cloned() {
        None => output,
        Some(mut specific) => {
            specific.insert("hookEventName".to_owned(), json!(event));
            json!({ "hookSpecificOutput": specific })
        }
    }
}

struct OpenPrompt {
    id: String,
    answer: Deferred<Result<TurnResult>>,
    ran: Cell<bool>,
}

fn turn_usage(usage: Option<&Value>) -> Option<TurnUsage> {
    jobj(usage)?;
    let count = |key: &str| jnum(jget(usage, &[key])).map(|count| count as i64);
    let input = count("input_tokens");
    let output = count("output_tokens");
    let cached = count("cache_read_input_tokens");
    let created = count("cache_creation_input_tokens");
    Some(TurnUsage {
        input_tokens: input,
        output_tokens: output,
        cached_read_tokens: cached,
        total_tokens: Some([input, output, cached, created].into_iter().flatten().sum()),
    })
}

fn strings(value: Option<&Value>) -> Vec<String> {
    jarr(value).into_iter().flatten().filter_map(|item| item.as_str().map(str::to_owned)).collect()
}

struct Handshake {
    choices: ClaudeChoices,
    initialized: Value,
}

pub struct ClaudeConnection {
    this: Weak<ClaudeConnection>,
    init: ClaudeConnectionInit,
    wire: RefCell<Option<Rc<ClaudeWire>>>,
    events: RefCell<Option<Rc<dyn AgentConnectionEvents>>>,
    stream: RefCell<Option<Rc<ClaudeStream>>>,
    session_id: String,
    current_session_id: RefCell<String>,
    home: String,
    choices: RefCell<Option<ClaudeChoices>>,
    prompts: RefCell<Vec<Rc<OpenPrompt>>>,
    last_result: RefCell<TurnResult>,
    own_turn: Cell<bool>,
    cancelling: Cell<bool>,
    title: RefCell<Option<String>>,
    opened: Cell<bool>,
    initialized: Cell<bool>,
    version: RefCell<Option<String>>,
}

struct StreamSink {
    connection: Weak<ClaudeConnection>,
    events: Rc<dyn AgentConnectionEvents>,
}

impl ClaudeStreamSink for StreamSink {
    fn update(&self, update: SessionUpdate) {
        let Some(connection) = self.connection.upgrade() else { return };
        if let SessionUpdate::ConversationReset { session_id } = &update {
            *connection.current_session_id.borrow_mut() = session_id.clone();
        }
        if let SessionUpdate::Mode { mode_id } = &update {
            let options = match connection.choices.borrow_mut().as_mut() {
                Some(choices) if choices.mode == *mode_id => return,
                Some(choices) => {
                    choices.mode = mode_id.clone();
                    Some(config_options(choices))
                }
                None => None,
            };
            if let Some(options) = options {
                return self.events.update(SessionUpdate::ConfigOptions { options });
            }
        }
        self.events.update(update);
    }

    fn background_task(&self, update: BackgroundTaskUpdate) {
        self.events.background_task(update);
    }

    fn mcp_servers(&self, servers: Vec<McpServerState>) {
        self.events.mcp_servers(servers);
    }
}

struct WireHandlers {
    connection: Rc<ClaudeConnection>,
    events: Rc<dyn AgentConnectionEvents>,
}

impl ClaudeWireHandlers for WireHandlers {
    fn message(&self, message: &JsonObject) {
        self.connection.receive(message);
    }

    fn request(&self, request: JsonObject, signal: AbortSignal) -> LocalFuture<Result<Value>> {
        self.connection.answer(&request, signal, &self.events)
    }

    fn exited(&self, code: i32, stderr_tail: String) {
        let failed = std::mem::take(&mut *self.connection.prompts.borrow_mut());
        for prompt in failed {
            prompt.answer.resolve(Err(AgentError::closed(t!("The Claude process ended."))));
        }
        self.events.exited(code, stderr_tail);
    }
}

impl ClaudeConnection {
    pub fn new(init: ClaudeConnectionInit) -> Rc<Self> {
        let session_id = match &init.open {
            SessionOpen::Resume { session_id, .. } => session_id.clone(),
            _ => Uuid::new_v4().to_string(),
        };
        let home = init.spec.env.get("HOME").filter(|home| !home.is_empty()).cloned();
        let home = home.or_else(|| std::env::home_dir().map(|home| home.to_string_lossy().into_owned())).unwrap_or_default();
        Rc::new_cyclic(|this| ClaudeConnection {
            this: this.clone(),
            init,
            wire: RefCell::default(),
            events: RefCell::default(),
            stream: RefCell::default(),
            current_session_id: RefCell::new(session_id.clone()),
            session_id,
            home,
            choices: RefCell::default(),
            prompts: RefCell::default(),
            last_result: RefCell::new(TurnResult::stopped("end_turn")),
            own_turn: Cell::new(false),
            cancelling: Cell::new(false),
            title: RefCell::default(),
            opened: Cell::new(false),
            initialized: Cell::new(false),
            version: RefCell::default(),
        })
    }

    fn strong(&self) -> Rc<Self> {
        self.this.upgrade().expect("a connection is only reached through its Rc")
    }

    fn wire(&self) -> Option<Rc<ClaudeWire>> {
        self.wire.borrow().clone()
    }

    fn events(&self) -> Option<Rc<dyn AgentConnectionEvents>> {
        self.events.borrow().clone()
    }

    fn stream(&self) -> Option<Rc<ClaudeStream>> {
        self.stream.borrow().clone()
    }

    fn require_wire(&self) -> Result<Rc<ClaudeWire>> {
        self.wire().ok_or_else(|| AgentError::closed(t!("The agent hasn't been started.")))
    }

    fn ask(&self, request: Value, timeout_ms: u64) -> LocalFuture<Result<Value>> {
        match self.require_wire() {
            Ok(wire) => wire.request(request, timeout_ms),
            Err(error) => ready(Err(error)),
        }
    }

    fn transcript(&self) -> Option<String> {
        claude_transcript_path(&self.home, &self.init.spec.cwd, &self.current_session_id.borrow())
    }

    async fn handshake(&self) -> Result<Handshake> {
        let wire = self.require_wire()?;
        let spec = &self.init.spec;
        self.initialized.set(true);
        let mut request = JsonObject::new();
        request.insert("subtype".to_owned(), json!("initialize"));
        if !spec.bare {
            request.insert("promptSuggestions".to_owned(), json!(true));
            request.insert("perTaskStopAffordance".to_owned(), json!(true));
            if let Some(append) = spec.system_prompt_append.as_ref().filter(|append| !append.is_empty()) {
                request.insert("appendSystemPrompt".to_owned(), json!(append));
            }
            if spec.gate.is_some() {
                let hooks = json!({
                    "PreToolUse": [{ "matcher": CLAUDE_GATED_TOOLS, "hookCallbackIds": [GATE_CALLBACK], "timeout": GATE_TIMEOUT_SECONDS }],
                    "PreSkillShellCommand": [{ "hookCallbackIds": [SKILL_SHELL_GATE_CALLBACK], "timeout": GATE_TIMEOUT_SECONDS }],
                });
                request.insert("hooks".to_owned(), hooks);
            }
        }
        let initialized = wire.request(Value::Object(request), 120_000).await?;
        let settings = wire.request(json!({ "subtype": "get_settings" }), 30_000);
        let binary = if spec.bare { ready(Ok(Value::Null)) } else { wire.request(json!({ "subtype": "get_binary_version" }), 10_000) };
        let (settings, binary) = futures::join!(settings, binary);
        let settings = settings.unwrap_or_else(|_| json!({}));
        let binary = binary.unwrap_or(Value::Null);
        *self.version.borrow_mut() = jstring(jget(&binary, &["version"]));
        let applied = |key: &str| jget(&settings, &["applied", key]);
        let effective = |key: &str| jstr(jget(&settings, &["effective", key]));
        let first = |key: &str| jstr(jget(&initialized, &[key]));
        let models = decode_models(jget(&initialized, &["models"]));
        let model = current_model(&models, jstr(applied("model")), effective("model"));
        let effort = jstr(applied("effort")).filter(|_| effective("effortLevel").is_some()).unwrap_or("default");
        let styles: Vec<String> = strings(jget(&initialized, &["available_output_styles"])).into_iter().filter(|style| !style.is_empty()).collect();
        let style = styles.first().map(|style| effective("outputStyle").or_else(|| first("output_style")).unwrap_or(style).to_owned());
        let choices = ClaudeChoices {
            model,
            effort: effort.to_owned(),
            fast: first("fast_mode_state") == Some("on"),
            ultracode: applied("ultracode") == Some(&Value::Bool(true)),
            ultracode_available: applied("ultracodeAvailable") == Some(&Value::Bool(true)),
            mode: first("current_permission_mode").unwrap_or("default").to_owned(),
            allow_bypass: !is_root(),
            output_styles: (!styles.is_empty()).then_some(styles),
            output_style: style,
            models,
        };
        Ok(Handshake { choices, initialized })
    }

    async fn open_session(&self) -> Result<SessionOpened> {
        let Handshake { choices, initialized } = self.handshake().await?;
        if logged_out(jget(&initialized, &["account"])) {
            return Err(AgentError::auth_required());
        }
        *self.choices.borrow_mut() = Some(choices.clone());
        let (Some(events), Some(stream)) = (self.events(), self.stream()) else {
            return Err(AgentError::closed(t!("The agent hasn't been started.")));
        };
        let ClaudeConnectionInit { open, spec, .. } = &self.init;
        events.update(SessionUpdate::Commands { commands: decode_commands(jget(&initialized, &["commands"])) });
        let replayed = match open {
            SessionOpen::Resume { session_id, replay: true } => Some((session_id, None)),
            SessionOpen::Fork { session_id, at } => Some((session_id, at.as_deref())),
            _ => None,
        };
        let replayed = replayed.and_then(|(id, at)| Some((claude_transcript_path(&self.home, &spec.cwd, id)?, at)));
        if let Some((path, at)) = replayed {
            for entry in read_claude_transcript(&path, at) {
                stream.receive(&entry, true);
            }
            for subagent in read_claude_subagents(&path) {
                for entry in &subagent.entries {
                    stream.receive(entry, true);
                }
            }
            stream.replayed();
            if matches!(open, SessionOpen::Resume { .. }) {
                self.announce_title(Some(path));
            }
        }
        self.opened.set(true);
        self.refresh_context();
        let servers = self.ask(json!({ "subtype": "mcp_status" }), 30_000);
        run_now(async move {
            if let Ok(status) = servers.await {
                events.mcp_servers(decode_mcp_servers(jget(&status, &["mcpServers"])));
            }
        });
        Ok(SessionOpened {
            session_id: self.session_id.clone(),
            agent_version: self.version.borrow().clone(),
            modes: Some(OpenedModes { current: Some(choices.mode.clone()), modes: available_modes(&choices) }),
            config_options: Some(config_options(&choices)),
            abilities: SessionAbilities {
                fork: true,
                steering: true,
                deny_feedback: true,
                side_question: true,
                stop_task: true,
                mcp_control: true,
                task_output: true,
                reload: true,
                inspect: true,
                background: true,
                rename: true,
                file_rewind: !spec.bare,
            },
        })
    }

    fn refresh_context(&self) {
        let (own, asked) = (self.strong(), self.ask(json!({ "subtype": "get_context_usage" }), 30_000));
        run_now(async move {
            let Ok(usage) = asked.await else { return };
            if let Some(stream) = own.stream() {
                stream.set_context(jnum(jget(&usage, &["totalTokens"])), jnum(jget(&usage, &["maxTokens"])), context_usage_from_response(&usage));
            }
        });
    }

    fn announce_title(&self, path: Option<String>) {
        let Some(title) = path.or_else(|| self.transcript()).and_then(|file| title_of_file(file.as_ref())) else { return };
        if self.title.borrow().as_ref() == Some(&title) {
            return;
        }
        *self.title.borrow_mut() = Some(title.clone());
        if let Some(events) = self.events() {
            events.update(SessionUpdate::SessionInfo { title: Some(title) });
        }
    }

    fn receive(&self, message: &JsonObject) {
        let r#type = jstr(message.get("type"));
        if r#type == Some("system") && jstr(message.get("subtype")) == Some("session_state_changed") {
            match jstr(message.get("state")) {
                Some("running") => self.running(),
                Some("idle") => self.settle_idle(),
                _ => {}
            }
            return;
        }
        if let Some(stream) = self.stream() {
            stream.receive(message, false);
        }
        if r#type == Some("result") {
            self.turn_ended(message);
        }
    }

    fn agent_turn(&self, event: AgentTurnEvent) {
        if let Some(events) = self.events() {
            events.agent_turn(event);
        }
    }

    fn running(&self) {
        for prompt in self.prompts.borrow().iter() {
            prompt.ran.set(true);
        }
        if !self.opened.get() || self.own_turn.get() || !self.prompts.borrow().is_empty() {
            return;
        }
        self.own_turn.set(true);
        self.agent_turn(AgentTurnEvent::Began);
    }

    fn owners(&self, message: &JsonObject) -> Vec<Rc<OpenPrompt>> {
        let prompts = self.prompts.borrow();
        let ids: HashSet<String> = strings(message.get("user_message_uuids")).into_iter().collect();
        if !ids.is_empty() {
            return prompts.iter().filter(|prompt| ids.contains(&prompt.id)).cloned().collect();
        }
        match jstr(jget(message.get("origin"), &["kind"])) {
            None | Some("human") => prompts.first().cloned().into_iter().collect(),
            Some(_) => Vec::new(),
        }
    }

    fn turn_ended(&self, message: &JsonObject) {
        let usage = turn_usage(message.get("usage"));
        let subtype = jstr(message.get("subtype")).unwrap_or("success");
        let cancelled = self.cancelling.replace(false);
        let owners = self.owners(message);
        self.prompts.borrow_mut().retain(|prompt| !owners.iter().any(|owner| Rc::ptr_eq(owner, prompt)));
        for waiting in self.prompts.borrow().iter() {
            waiting.ran.set(true);
        }
        let mut failure: Option<String> = None;
        let mut stop_reason = jstr(message.get("stop_reason")).unwrap_or("end_turn");
        if cancelled {
            stop_reason = "cancelled";
        } else if subtype == "error_max_turns" {
            stop_reason = "max_turn_requests";
        } else if subtype == "error_max_budget_usd" {
            stop_reason = "max_budget";
        } else if subtype != "success" || message.get("is_error") == Some(&Value::Bool(true)) {
            let errors = strings(message.get("errors"));
            failure = Some(match jstr(message.get("result")) {
                Some(result) => result.to_owned(),
                None if !errors.is_empty() => errors.join("\n"),
                None => t!("The turn ended with {subtype}.", subtype = subtype),
            });
        }
        let result = TurnResult { stop_reason: stop_reason.to_owned(), usage };
        *self.last_result.borrow_mut() = result.clone();
        for prompt in &owners {
            prompt.answer.resolve(match &failure {
                Some(failure) => Err(err!("{failure}")),
                None => Ok(result.clone()),
            });
        }
        self.own_turn.set(false);
        if owners.is_empty() {
            self.agent_turn(AgentTurnEvent::Ended { result, failure });
        }
        self.announce_title(None);
        self.refresh_context();
    }

    fn settle_idle(&self) {
        let (merged, waiting): (Vec<_>, Vec<_>) = self.prompts.take().into_iter().partition(|prompt| prompt.ran.get());
        if waiting.is_empty() {
            self.cancelling.set(false);
        }
        *self.prompts.borrow_mut() = waiting;
        let result = self.last_result.borrow().clone();
        for prompt in merged {
            prompt.answer.resolve(Ok(result.clone()));
        }
        if self.own_turn.replace(false) {
            self.agent_turn(AgentTurnEvent::Ended { result: TurnResult::stopped("end_turn"), failure: None });
        }
    }

    fn answer(&self, request: &JsonObject, withdrawn: AbortSignal, events: &Rc<dyn AgentConnectionEvents>) -> LocalFuture<Result<Value>> {
        match jstr(request.get("subtype")) {
            Some("can_use_tool") => {
                let tool_use_id = jstring(request.get("tool_use_id"));
                let stamp = move |mut result: Value| {
                    if let (Some(id), Some(result)) = (tool_use_id, result.as_object_mut()) {
                        result.insert("toolUseID".to_owned(), json!(id));
                    }
                    result
                };
                if jstr(request.get("tool_name")) == Some("AskUserQuestion") {
                    let Some(question) = ask_user_question(request) else {
                        let input = jobj(request.get("input")).cloned().unwrap_or_default();
                        return ready(Ok(stamp(json!({ "behavior": "allow", "updatedInput": input }))));
                    };
                    let asked = events.elicitation(question.elicitation.clone(), Some(withdrawn));
                    return rt::boxed(async move { Ok(stamp(question.answer(&asked.await?))) });
                }
                let modes: HashSet<String> = self.choices.borrow().iter().flat_map(available_modes).map(|mode| mode.id).collect();
                let permission = claude_permission(request, &self.init.spec.cwd, &modes);
                let asked = events.permission(permission.request.clone(), Some(withdrawn));
                rt::boxed(async move { Ok(stamp(permission.answer(&asked.await?).result)) })
            }
            Some("hook_callback") => ready(Ok(self.judge(request))),
            Some("elicitation") => events.elicitation(mcp_elicitation(request), Some(withdrawn)),
            _ => {
                let subtype = request.get("subtype").map_or_else(|| "undefined".to_owned(), js::display);
                ready(Err(AgentError::unsupported(format!("이 앱은 {subtype} 요청을 받지 않습니다."))))
            }
        }
    }

    fn judge(&self, request: &JsonObject) -> Value {
        let (Some(event), Some(gate)) = (gate_event(jstr(request.get("callback_id"))), &self.init.spec.gate) else { return json!({}) };
        let decision = match ClaudeGate.call(request.get("input").unwrap_or(&Value::Null)) {
            None => Some(GateDecision::ask(t!("Couldn't read the tool call, so asking."))),
            Some(call) => {
                catch_unwind(AssertUnwindSafe(|| gate(&call))).unwrap_or_else(|_| Some(GateDecision::ask(t!("The gate couldn't judge this call, so asking."))))
            }
        };
        gate_answer(event, decision.as_ref())
    }

    fn user_message(&self, input: &PromptInput, id: &str, priority: Option<&str>) -> Value {
        let mut message = json!({
            "type": "user", "uuid": id, "session_id": *self.current_session_id.borrow(), "parent_tool_use_id": null,
            "message": { "role": "user", "content": claude_content(input) },
        });
        if input.origin == Some(PromptOrigin::Human) {
            message["origin"] = json!({ "kind": "human" });
        }
        if let Some(priority) = priority {
            message["priority"] = json!(priority);
        }
        message
    }

    async fn read_plan_usage(&self) -> Result<PlanUsage> {
        let wire = self.require_wire()?;
        if !self.opened.get() && !self.initialized.get() {
            self.initialized.set(true);
            wire.request(json!({ "subtype": "initialize" }), 60_000).await?;
        }
        let usage = wire.request(json!({ "subtype": "get_usage", "skip_behaviors": true }), 60_000).await?;
        let mut limits: Vec<PlanUsageLimit> = Vec::new();
        for (window, label) in usage_windows() {
            let Some(utilization) = jnum(jget(&usage, &["rate_limits", window, "utilization"])) else { continue };
            let resets_at = jstr(jget(&usage, &["rate_limits", window, "resets_at"])).map(plan_reset_label);
            limits.push(PlanUsageLimit { label, utilization: Num(utilization), resets_at });
        }
        let note = limits.is_empty().then(|| {
            if jget(&usage, &["rate_limits_available"]) == Some(&Value::Bool(false)) {
                t!("This plan doesn't report limits.")
            } else {
                t!("No limits apply right now.")
            }
        });
        Ok(PlanUsage { subscription: jstring(jget(&usage, &["subscription_type"])), limits, note, fetched_at: now_ms() })
    }

    async fn rewind(&self, point: ForkPoint, dry_run: bool) -> Result<FileRewind> {
        let wire = self.require_wire()?;
        let path = if matches!(point, ForkPoint::Turn(_)) { self.transcript() } else { None };
        let chain = path.map(|path| read_claude_transcript(&path, None)).unwrap_or_default();
        let Some(id) = claude_human_turn(&chain, &point) else {
            return Ok(FileRewind { error: Some(t!("Couldn't find the point to rewind to.")), ..Default::default() });
        };
        let decode = |answer: Value| FileRewind {
            can_rewind: jget(&answer, &["canRewind"]) == Some(&Value::Bool(true)),
            files: strings(jget(&answer, &["filesChanged"])),
            insertions: jnum(jget(&answer, &["insertions"])).map(|count| count as i64),
            deletions: jnum(jget(&answer, &["deletions"])).map(|count| count as i64),
            error: jstring(jget(&answer, &["error"]))
                .map(|error| if re!(r"(?i)no file checkpoint").test(&error) { t!("The agent left no file checkpoint for this message.") } else { error }),
            ..Default::default()
        };
        let preview = decode(wire.request(json!({ "subtype": "rewind_files", "user_message_id": id, "dry_run": true }), 60_000).await?);
        if dry_run || !preview.can_rewind {
            return Ok(preview);
        }
        let done = decode(wire.request(json!({ "subtype": "rewind_files", "user_message_id": id }), 120_000).await?);
        Ok(if done.can_rewind { FileRewind { can_rewind: true, ..preview } } else { done })
    }

    async fn reload_all(&self) -> Result<ReloadOutcome> {
        let wire = self.require_wire()?;
        if !self.prompts.borrow().is_empty() || self.own_turn.get() {
            return Err(AgentError::new(AgentErrorCode::Busy, t!("Can't reload while a turn is running. Try again after the turn ends.")));
        }
        let loaded = wire.request(json!({ "subtype": "reload_skills" }), 60_000).await.unwrap_or_else(|_| json!({}));
        let _ = wire.request(json!({ "subtype": "reload_output_styles" }), 60_000).await;
        let reloaded = wire.request(json!({ "subtype": "reload_plugins", "refuse_if_busy": true }), 120_000).await?;
        let listed = jget(&reloaded, &["commands"]);
        let events = self.events();
        if let (Some(_), Some(events)) = (jarr(listed), &events) {
            events.update(SessionUpdate::Commands { commands: decode_commands(listed) });
        }
        let servers = jget(&reloaded, &["mcpServers"]);
        if let (Some(_), Some(events)) = (jarr(servers), &events) {
            events.mcp_servers(decode_mcp_servers(servers));
        }
        let count = |value: Option<&Value>| jarr(value).map_or(0, |items| items.len());
        let errors = jnum(jget(&reloaded, &["error_count"])).unwrap_or(0.0);
        let (plugins, skills, commands) = (count(jget(&reloaded, &["plugins"])), count(jget(&loaded, &["skills"])), count(listed));
        let parts = [format!("플러그인 {plugins}개"), format!("스킬 {skills}개"), format!("명령 {commands}개")].join(" · ");
        let summary = if errors > 0.0 {
            t!(
                "Reloaded {plugins, plural, one {# plugin} other {# plugins}} · {skills, plural, one {# skill} other {# skills}} · {commands, plural, one {# command} other {# commands}} · {errors, plural, one {# error} other {# errors}}",
                plugins = plugins,
                skills = skills,
                commands = commands,
                errors = errors,
                parts = parts
            )
        } else {
            t!(
                "Reloaded {plugins, plural, one {# plugin} other {# plugins}} · {skills, plural, one {# skill} other {# skills}} · {commands, plural, one {# command} other {# commands}}",
                plugins = plugins,
                skills = skills,
                commands = commands,
                parts = parts
            )
        };
        Ok(ReloadOutcome { summary })
    }

    async fn inspected(&self, topic: AgentInspectTopic) -> Result<Vec<InspectSection>> {
        let wire = self.require_wire()?;
        let ask = |subtype: &str| wire.request(json!({ "subtype": subtype }), 30_000);
        Ok(match topic {
            AgentInspectTopic::Status => {
                let (status, version) = (ask("get_status"), ask("get_binary_version"));
                let (status, version) = futures::join!(status, version);
                status_sections(status.ok().as_ref(), version.ok().as_ref())
            }
            AgentInspectTopic::Permissions => permission_sections(ask("list_permission_rules").await.ok().as_ref(), &self.init.spec.cwd),
            AgentInspectTopic::Hooks => hook_sections(ask("get_hooks_listing").await.ok().as_ref()),
        })
    }
}

struct ClaudeMcpControl {
    connection: Rc<ClaudeConnection>,
    wire: Rc<ClaudeWire>,
}

async fn mcp_status(wire: &Rc<ClaudeWire>) -> Result<Vec<McpServerState>> {
    let status = wire.request(json!({ "subtype": "mcp_status" }), 30_000).await?;
    Ok(decode_mcp_servers(jget(&status, &["mcpServers"])))
}

impl AgentMcpControl for ClaudeMcpControl {
    fn status(&self) -> LocalFuture<Result<Vec<McpServerState>>> {
        let wire = self.wire.clone();
        promise(async move { mcp_status(&wire).await })
    }

    fn act(&self, action: McpAction, server: &str) -> LocalFuture<Result<()>> {
        let (connection, wire, server) = (self.connection.clone(), self.wire.clone(), server.to_owned());
        promise(async move {
            if action == McpAction::Reconnect {
                let reconnected = wire.request(json!({ "subtype": "mcp_reconnect", "serverName": server }), 60_000).await;
                if let Err(error) = reconnected {
                    let needs_auth = error.downcast_ref::<AgentError>().is_some() && error.message().contains("needs-auth");
                    return Err(if needs_auth {
                        AgentError::new(AgentErrorCode::Rejected, t!("This server needs authentication. Sign in, then reconnect."))
                    } else {
                        error
                    });
                }
            } else {
                let enabled = action == McpAction::Enable;
                wire.request(json!({ "subtype": "mcp_toggle", "serverName": server, "enabled": enabled }), 60_000).await?;
            }
            if let Some(events) = connection.events() {
                events.mcp_servers(mcp_status(&wire).await?);
            }
            Ok(())
        })
    }

    fn sign_in(&self, server: &str) -> Option<LocalFuture<Result<McpSignIn>>> {
        let asked = self.wire.request(json!({ "subtype": "mcp_authenticate", "serverName": server }), 60_000);
        Some(rt::boxed(async move {
            let answer = asked.await?;
            let url = jstring(jget(&answer, &["authUrl"]));
            Ok(McpSignIn { reconnects: url.is_none() || jget(&answer, &["callbackExpected"]) == Some(&Value::Bool(true)), url })
        }))
    }

    fn can_sign_in(&self) -> bool {
        true
    }
}

impl AgentConnection for ClaudeConnection {
    fn is_running(&self) -> bool {
        self.wire().is_some_and(|wire| wire.is_running())
    }

    fn start(&self, events: Rc<dyn AgentConnectionEvents>) -> Result<Option<u32>> {
        *self.events.borrow_mut() = Some(events.clone());
        let sink = Rc::new(StreamSink { connection: self.this.clone(), events: events.clone() });
        *self.stream.borrow_mut() = Some(Rc::new(ClaudeStream::new(sink, &self.init.spec.cwd)));
        let transport = self.init.transport.clone().unwrap_or_else(|| {
            Rc::new(AgentProcess::new((self.init.command)(&ClaudeLaunchSession { session_id: self.session_id.clone(), open: self.init.open.clone() })))
        });
        let wire = ClaudeWire::new(transport, Rc::new(WireHandlers { connection: self.strong(), events }));
        *self.wire.borrow_mut() = Some(wire.clone());
        wire.start()
    }

    fn open(&self) -> LocalFuture<Result<SessionOpened>> {
        let own = self.strong();
        promise(async move { own.open_session().await })
    }

    fn options(&self) -> LocalFuture<Result<AgentOptions>> {
        let own = self.strong();
        promise(async move {
            let Handshake { choices, .. } = own.handshake().await?;
            Ok(AgentOptions { modes: available_modes(&choices), config_options: config_options(&choices) })
        })
    }

    fn prompt(&self, input: PromptInput) -> LocalFuture<Result<TurnResult>> {
        let Some(wire) = self.wire().filter(|_| self.opened.get()) else {
            return ready(Err(AgentError::closed(t!("The session isn't running."))));
        };
        let (id, answer) = (Uuid::new_v4().to_string(), Deferred::new());
        self.prompts.borrow_mut().push(Rc::new(OpenPrompt { id: id.clone(), answer: answer.clone(), ran: Cell::new(false) }));
        wire.send(&self.user_message(&input, &id, None));
        rt::boxed(async move { answer.wait().await })
    }

    fn steer(&self, input: PromptInput) -> LocalFuture<Result<SteerOutcome>> {
        let Some(wire) = self.wire().filter(|_| !self.prompts.borrow().is_empty()) else { return ready(Ok(SteerOutcome::Idle)) };
        wire.send(&self.user_message(&input, &Uuid::new_v4().to_string(), Some("next")));
        ready(Ok(SteerOutcome::Injected))
    }

    fn cancel(&self) {
        let Some(wire) = self.wire().filter(|_| !self.prompts.borrow().is_empty() || self.own_turn.get()) else { return };
        self.cancelling.set(true);
        drop(wire.request(json!({ "subtype": "interrupt" }), 15_000));
    }

    fn set_config(&self, config_id: &str, value: &str) -> LocalFuture<Result<Option<Vec<SessionConfigOption>>>> {
        let (own, config_id, value) = (self.strong(), config_id.to_owned(), value.to_owned());
        promise(async move {
            let choices = own.choices.borrow().clone().ok_or_else(|| AgentError::closed(t!("The session isn't running.")))?;
            let change = change_requests(&choices, &config_id, &value)
                .ok_or_else(|| AgentError::new(AgentErrorCode::NotFound, t!("This agent doesn't have that setting or value.")))?;
            let wire = own.require_wire()?;
            for request in change.requests {
                wire.request(request, 30_000).await?;
            }
            let options = config_options(&change.next);
            *own.choices.borrow_mut() = Some(change.next);
            Ok(Some(options))
        })
    }

    fn list_sessions(&self, cwd: &str) -> LocalFuture<Result<Vec<ListedSession>>> {
        ready(Ok(list_claude_sessions(&self.home, cwd, None)))
    }

    fn fork(&self, point: Option<ForkPoint>) -> LocalFuture<Result<SessionOpen>> {
        let session_id = self.current_session_id.borrow().clone();
        let Some(point) = point else { return ready(Ok(SessionOpen::Fork { session_id, at: None })) };
        let at = self.transcript().and_then(|path| claude_fork_target(&read_claude_chain(&path, None), &point));
        ready(match at {
            Some(at) => Ok(SessionOpen::Fork { session_id, at: Some(at) }),
            None => Err(AgentError::new(AgentErrorCode::NotFound, t!("Couldn't find the point to fork from."))),
        })
    }

    fn side_question(&self, question: &str) -> Option<LocalFuture<Result<Option<String>>>> {
        let asked = self.ask(json!({ "subtype": "side_question", "question": question }), 180_000);
        Some(rt::boxed(async move { Ok(jstring(jget(&asked.await?, &["response"])).filter(|text| !trim(text).is_empty())) }))
    }

    fn plan_usage(&self) -> Option<LocalFuture<Result<PlanUsage>>> {
        let own = self.strong();
        Some(promise(async move { own.read_plan_usage().await }))
    }

    fn stop_task(&self, task_id: &str) -> Option<LocalFuture<Result<()>>> {
        if task_id.starts_with("tool:") {
            return Some(ready(Err(AgentError::new(AgentErrorCode::NotFound, t!("This isn't a task the agent reported.")))));
        }
        let asked = self.ask(json!({ "subtype": "stop_task", "task_id": task_id }), 30_000);
        Some(rt::boxed(async move { asked.await.map(drop) }))
    }

    fn task_output(&self, task_id: &str) -> Option<LocalFuture<Result<Option<TaskOutput>>>> {
        let asked = self.ask(json!({ "subtype": "get_task_output", "task_id": task_id }), 15_000);
        Some(rt::boxed(async move {
            Ok(asked.await.ok().and_then(|answer| {
                Some(TaskOutput { text: jstring(jget(&answer, &["output"]))?, truncated: jget(&answer, &["truncated"]) == Some(&Value::Bool(true)) })
            }))
        }))
    }

    fn rewind_files(&self, point: ForkPoint, dry_run: bool) -> Option<LocalFuture<Result<FileRewind>>> {
        let own = self.strong();
        Some(promise(async move { own.rewind(point, dry_run).await }))
    }

    fn reload(&self) -> Option<LocalFuture<Result<ReloadOutcome>>> {
        let own = self.strong();
        Some(promise(async move { own.reload_all().await }))
    }

    fn send_to_background(&self, tool_use_id: Option<&str>) -> Option<LocalFuture<Result<()>>> {
        let mut request = json!({ "subtype": "background_tasks" });
        if let Some(id) = tool_use_id {
            request["tool_use_id"] = json!(id);
        }
        let asked = self.ask(request, 30_000);
        Some(rt::boxed(async move { asked.await.map(drop) }))
    }

    fn rename(&self, title: &str) -> Option<LocalFuture<Result<()>>> {
        let session_id = self.current_session_id.borrow().clone();
        let asked = self.ask(json!({ "subtype": "rename_session", "title": title, "source": "host", "session_id": session_id }), 30_000);
        let (own, title) = (self.strong(), title.to_owned());
        Some(promise(async move {
            asked.await?;
            *own.title.borrow_mut() = Some(title);
            Ok(())
        }))
    }

    fn inspect(&self, topic: AgentInspectTopic) -> Option<LocalFuture<Result<Vec<InspectSection>>>> {
        let own = self.strong();
        Some(promise(async move { own.inspected(topic).await }))
    }

    fn mcp(&self) -> Option<Rc<dyn AgentMcpControl>> {
        Some(Rc::new(ClaudeMcpControl { connection: self.strong(), wire: self.wire()? }))
    }

    fn close(&self, _options: SessionClose) -> LocalFuture<Result<()>> {
        ready(Ok(()))
    }

    fn close_input(&self) {
        if let Some(wire) = self.wire() {
            wire.close_input();
        }
    }

    fn signal(&self, signal: i32) {
        if let Some(wire) = self.wire() {
            wire.signal(signal);
        }
    }
}
