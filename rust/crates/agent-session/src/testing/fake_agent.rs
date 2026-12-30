use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use agent_agy::stdio_decode::{decode_config_options, decode_elicitation, decode_modes, decode_permission_request, decode_session_update, permission_outcome};
use agent_core::{
    AgentConnection, AgentConnectionEvents, AgentError, AgentInspectTopic, AgentMcpControl, AgentOptions, AgentSessionSpec, AgentSubagents, AgentTurnEvent,
    FileRewind, ForkPoint, InspectSection, ListedSession, McpSignIn, OpenedModes, PromptInput, ReloadOutcome, SessionAbilities, SessionClose, SessionOpen,
    SessionOpened, SteerOutcome, TaskOutput, TurnResult,
};
use agent_protocol::{
    BackgroundTaskUpdate, McpAction, McpServerState, PermissionDecision, PlanUsage, SessionConfigOption, SessionUpdate, TurnUsage, jget, jstr, jstring,
};
use indexmap::IndexMap;
use jskit::rt::{self, AbortSignal, LocalFuture, boxed, ready};
use jskit::{Error, Result, Value, bail, err, value};

use crate::detached::detached;

#[derive(Clone, Debug)]
pub enum FakeUpdate {
    Raw(Value),
    Neutral(SessionUpdate),
}

impl From<Value> for FakeUpdate {
    fn from(update: Value) -> Self {
        FakeUpdate::Raw(update)
    }
}

impl From<SessionUpdate> for FakeUpdate {
    fn from(update: SessionUpdate) -> Self {
        FakeUpdate::Neutral(update)
    }
}

impl FakeUpdate {
    fn neutral(&self) -> SessionUpdate {
        match self {
            FakeUpdate::Raw(update) => decode_session_update(Some(update)),
            FakeUpdate::Neutral(update) => update.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct FakeModes {
    pub current: String,
    pub ids: Vec<String>,
}

impl FakeModes {
    pub fn new(current: &str, ids: &[&str]) -> Self {
        FakeModes { current: current.into(), ids: ids.iter().map(|id| id.to_string()).collect() }
    }
}

impl Default for FakeModes {
    fn default() -> Self {
        FakeModes::new("default", &["default", "acceptEdits", "plan", "bypassPermissions"])
    }
}

#[derive(Clone, Debug)]
pub struct FakeSessionError {
    pub code: i64,
    pub message: String,
}

#[derive(Clone, Default)]
pub struct FakeAgentInit {
    pub session_id: Option<String>,
    pub modes: Option<FakeModes>,
    pub config_options: Option<Vec<Value>>,
    pub new_session_error: Option<FakeSessionError>,
    pub fork: bool,
    pub steering: bool,
    pub abilities: SessionAbilities,
    pub open_delay_ms: Option<u64>,
    pub spec: Option<AgentSessionSpec>,
    pub open: Option<SessionOpen>,
    pub subagent_tool: Option<String>,
    pub agent_version: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FakePromptInput {
    pub session_id: String,
    pub prompt: Vec<Value>,
    pub text: String,
}

pub type PromptScript = Rc<dyn Fn(Rc<FakeAgent>, FakePromptInput) -> LocalFuture<Result<Option<String>>>>;

jskit::string_enum! {
    pub enum FakeOpenKind { New = "new", Load = "load", Resume = "resume", Fork = "fork" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeOpen {
    pub kind: FakeOpenKind,
    pub session_id: Option<String>,
    pub at: Option<String>,
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakePrompt {
    pub session_id: String,
    pub text: String,
    pub input: PromptInput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeConfigChange {
    pub config_id: String,
    pub value: String,
}

#[derive(Clone, Debug)]
pub struct FakeConfigError {
    pub config_id: String,
    pub error: Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeMcpAction {
    pub action: McpAction,
    pub server: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeFileRewind {
    pub point: ForkPoint,
    pub dry_run: bool,
}

fn default_config(modes: &FakeModes) -> Vec<Value> {
    let options: Vec<Value> = modes.ids.iter().map(|id| value!({ "value": id, "name": id })).collect();
    vec![
        value!({
            "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "sonnet",
            "options": [{ "value": "sonnet", "name": "Sonnet" }, { "value": "haiku", "name": "Haiku" }],
        }),
        value!({
            "id": "effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": "medium",
            "options": [{ "value": "low", "name": "Low" }, { "value": "medium", "name": "Medium" }, { "value": "high", "name": "High" }],
        }),
        value!({ "id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": modes.current, "options": options }),
    ]
}

pub struct FakeAgent {
    pub calls: RefCell<Vec<String>>,
    pub opens: RefCell<Vec<FakeOpen>>,
    pub prompts: RefCell<Vec<FakePrompt>>,
    pub config_changes: RefCell<Vec<FakeConfigChange>>,
    pub forks: RefCell<Vec<Option<ForkPoint>>>,
    pub steered: RefCell<Vec<String>>,
    pub discards: RefCell<Vec<bool>>,
    pub asked: RefCell<Vec<String>>,
    pub stopped_tasks: RefCell<Vec<String>>,
    pub stop_task_error: RefCell<Option<Error>>,
    pub backgrounded: RefCell<Vec<Option<String>>>,
    pub renamed: RefCell<Vec<String>>,
    pub config_error: RefCell<Option<FakeConfigError>>,
    pub mcp_actions: RefCell<Vec<FakeMcpAction>>,
    pub subagent_reads: Cell<usize>,
    pub cancelled: Cell<usize>,
    pub replay: RefCell<Vec<FakeUpdate>>,
    pub listed: RefCell<Vec<Value>>,
    pub subagent_transcripts: RefCell<Vec<Vec<FakeUpdate>>>,
    pub mcp_server_states: RefCell<Vec<McpServerState>>,
    pub side_answer: RefCell<Option<String>>,
    pub task_outputs: RefCell<IndexMap<String, String>>,
    pub task_output_truncated: Cell<bool>,
    pub file_rewind: RefCell<Option<FileRewind>>,
    pub file_rewinds: RefCell<Vec<FakeFileRewind>>,
    pub reload_outcome: RefCell<Result<ReloadOutcome>>,
    pub reloads: Cell<usize>,
    pub inspected: RefCell<IndexMap<AgentInspectTopic, Vec<InspectSection>>>,
    pub mcp_failing: RefCell<Option<String>>,
    pub mcp_sign_in: RefCell<Option<McpSignIn>>,
    pub mcp_sign_ins: RefCell<Vec<String>>,
    pub decisions: RefCell<Vec<PermissionDecision>>,
    pub opening: RefCell<SessionOpen>,
    pub plan_usage: RefCell<Option<Result<PlanUsage>>>,
    pub on_start: RefCell<Option<Rc<dyn Fn() -> Result<()>>>>,
    pub on_options: RefCell<Option<Rc<dyn Fn() -> LocalFuture<Result<AgentOptions>>>>>,
    pub on_close: RefCell<Option<Rc<dyn Fn(SessionClose) -> LocalFuture<Result<()>>>>>,
    pub on_close_input: RefCell<Option<Rc<dyn Fn()>>>,
    pub on_signal: RefCell<Option<Rc<dyn Fn(i32)>>>,
    init: FakeAgentInit,
    script: RefCell<Option<PromptScript>>,
    events: RefCell<Option<Rc<dyn AgentConnectionEvents>>>,
    running: Cell<bool>,
    running_turns: Rc<Cell<usize>>,
    config: RefCell<Vec<Value>>,
    fork_count: Cell<usize>,
    opened_id: RefCell<Option<String>>,
    me: Weak<FakeAgent>,
}

struct RunningTurn(Rc<Cell<usize>>);

impl RunningTurn {
    fn begin(count: &Rc<Cell<usize>>) -> Self {
        count.set(count.get() + 1);
        RunningTurn(count.clone())
    }
}

impl Drop for RunningTurn {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl FakeAgent {
    pub fn new(init: FakeAgentInit) -> Rc<Self> {
        let config = init.config_options.clone().unwrap_or_else(|| default_config(&init.modes.clone().unwrap_or_default()));
        let opening = init.open.clone().unwrap_or(SessionOpen::New);
        Rc::new_cyclic(|me| FakeAgent {
            calls: RefCell::default(),
            opens: RefCell::default(),
            prompts: RefCell::default(),
            config_changes: RefCell::default(),
            forks: RefCell::default(),
            steered: RefCell::default(),
            discards: RefCell::default(),
            asked: RefCell::default(),
            stopped_tasks: RefCell::default(),
            stop_task_error: RefCell::default(),
            backgrounded: RefCell::default(),
            renamed: RefCell::default(),
            config_error: RefCell::default(),
            mcp_actions: RefCell::default(),
            subagent_reads: Cell::default(),
            cancelled: Cell::default(),
            replay: RefCell::default(),
            listed: RefCell::default(),
            subagent_transcripts: RefCell::default(),
            mcp_server_states: RefCell::default(),
            side_answer: RefCell::new(Some("곁가지 답".into())),
            task_outputs: RefCell::default(),
            task_output_truncated: Cell::default(),
            file_rewind: RefCell::default(),
            file_rewinds: RefCell::default(),
            reload_outcome: RefCell::new(Ok(ReloadOutcome { summary: "플러그인 1개를 다시 읽었습니다".into() })),
            reloads: Cell::default(),
            inspected: RefCell::default(),
            mcp_failing: RefCell::default(),
            mcp_sign_in: RefCell::default(),
            mcp_sign_ins: RefCell::default(),
            decisions: RefCell::default(),
            opening: RefCell::new(opening),
            plan_usage: RefCell::default(),
            on_start: RefCell::default(),
            on_options: RefCell::default(),
            on_close: RefCell::default(),
            on_close_input: RefCell::default(),
            on_signal: RefCell::default(),
            init,
            script: RefCell::default(),
            events: RefCell::default(),
            running: Cell::default(),
            running_turns: Rc::default(),
            config: RefCell::new(config),
            fork_count: Cell::default(),
            opened_id: RefCell::default(),
            me: me.clone(),
        })
    }

    fn rc(&self) -> Rc<Self> {
        self.me.upgrade().expect("the fake is alive while it is used")
    }

    pub fn spec(&self) -> Option<&AgentSessionSpec> {
        self.init.spec.as_ref()
    }

    pub fn set_script<F>(&self, script: impl Fn(Rc<FakeAgent>, FakePromptInput) -> F + 'static)
    where
        F: Future<Output = Result<Option<String>>> + 'static,
    {
        self.script.replace(Some(Rc::new(move |agent, input| boxed(script(agent, input)))));
    }

    pub fn clear_script(&self) {
        self.script.replace(None);
    }

    fn deliver(&self, send: impl FnOnce(&Rc<dyn AgentConnectionEvents>) + 'static) {
        let Some(events) = self.events.borrow().clone() else { return };
        rt::spawn(async move { send(&events) });
    }

    pub fn exit(&self, code: i32, stderr_tail: &str) {
        if !self.running.replace(false) {
            return;
        }
        let stderr_tail = stderr_tail.to_string();
        self.deliver(move |events| events.exited(code, stderr_tail));
    }

    pub fn emit(&self, update: SessionUpdate) {
        self.deliver(move |events| events.update(update));
    }

    pub fn update(&self, session_id: &str, update: Value) {
        if self.opened_id.borrow().as_deref().is_some_and(|opened| opened != session_id) {
            return;
        }
        self.emit(decode_session_update(Some(&update)));
    }

    pub fn say(&self, session_id: &str, text: &str) {
        self.update(session_id, value!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }));
    }

    pub fn background_task(&self, update: BackgroundTaskUpdate) {
        self.deliver(move |events| events.background_task(update));
    }

    pub fn mcp_servers(&self, servers: Vec<McpServerState>) {
        self.mcp_server_states.replace(servers.clone());
        self.deliver(move |events| events.mcp_servers(servers));
    }

    pub fn agent_turn(&self, event: AgentTurnEvent) {
        self.deliver(move |events| events.agent_turn(event));
    }

    pub fn request(&self, method: &str, params: Value, withdrawn: Option<AbortSignal>) -> LocalFuture<Result<Value>> {
        let Some(events) = self.events.borrow().clone() else { return ready(Err(err!("fake: 띄우지 않았습니다"))) };
        let (this, method) = (self.rc(), method.to_string());
        detached(async move {
            match method.as_str() {
                "session/request_permission" => {
                    let Some(request) = decode_permission_request(Some(&params)) else { return Ok(permission_outcome(&PermissionDecision::Cancelled)) };
                    let decision = events.permission(request, withdrawn).await?;
                    let outcome = permission_outcome(&decision);
                    this.decisions.borrow_mut().push(decision);
                    Ok(outcome)
                }
                "elicitation/create" => events.elicitation(decode_elicitation(Some(&params)), withdrawn).await,
                _ => bail!("fake: {method}"),
            }
        })
    }

    pub fn session_id(&self) -> String {
        self.opened_id.borrow().clone().or_else(|| self.init.session_id.clone()).unwrap_or_else(|| "fake-session-1".into())
    }

    fn abilities(&self) -> SessionAbilities {
        let given = self.init.abilities;
        SessionAbilities { fork: self.init.fork || given.fork, steering: self.init.steering || given.steering, ..given }
    }

    fn agent_options(&self) -> AgentOptions {
        let modes: Vec<Value> = self.init.modes.clone().unwrap_or_default().ids.iter().map(|mode| value!({ "id": mode, "name": mode })).collect();
        AgentOptions { modes: decode_modes(Some(&value!({ "availableModes": modes }))).modes, config_options: self.config_options() }
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        decode_config_options(Some(&Value::Array(self.config.borrow().clone())))
    }

    fn send_replay(&self) {
        let replay: Vec<SessionUpdate> = self.replay.borrow().iter().map(FakeUpdate::neutral).collect();
        let Some(events) = self.events.borrow().clone() else { return };
        for update in replay {
            events.update(update);
        }
    }

    fn finish_open(&self, open: SessionOpen) -> Result<SessionOpened> {
        let cwd = self.init.spec.as_ref().map(|spec| spec.cwd.clone());
        let session_id = match open {
            SessionOpen::New => {
                self.opens.borrow_mut().push(FakeOpen { kind: FakeOpenKind::New, session_id: None, at: None, cwd });
                if let Some(error) = &self.init.new_session_error {
                    return Err(if error.code == -32000 { AgentError::auth_required() } else { Error::msg(&error.message) });
                }
                let session_id = self.init.session_id.clone().unwrap_or_else(|| "fake-session-1".into());
                self.opened_id.replace(Some(session_id.clone()));
                session_id
            }
            SessionOpen::Fork { session_id, at } => {
                self.opens.borrow_mut().push(FakeOpen { kind: FakeOpenKind::Fork, session_id: Some(session_id.clone()), at, cwd });
                let forked = self.init.session_id.clone().unwrap_or_else(|| format!("forked-{session_id}"));
                self.opened_id.replace(Some(forked.clone()));
                self.send_replay();
                forked
            }
            SessionOpen::Resume { session_id, replay } => {
                let kind = if replay { FakeOpenKind::Load } else { FakeOpenKind::Resume };
                self.opens.borrow_mut().push(FakeOpen { kind, session_id: Some(session_id.clone()), at: None, cwd });
                self.opened_id.replace(Some(session_id.clone()));
                if replay {
                    self.send_replay();
                }
                session_id
            }
        };
        let options = self.agent_options();
        Ok(SessionOpened {
            session_id,
            modes: Some(OpenedModes { current: Some(self.init.modes.clone().unwrap_or_default().current), modes: options.modes }),
            config_options: Some(options.config_options),
            abilities: self.abilities(),
            agent_version: self.init.agent_version.clone(),
        })
    }

    fn call(&self, name: &str) {
        self.calls.borrow_mut().push(name.into());
    }
}

struct FakeSubagents {
    agent: Rc<FakeAgent>,
    tool: String,
}

impl AgentSubagents for FakeSubagents {
    fn tool(&self) -> &str {
        &self.tool
    }

    fn transcripts(&self) -> LocalFuture<Result<Vec<Vec<SessionUpdate>>>> {
        self.agent.subagent_reads.set(self.agent.subagent_reads.get() + 1);
        ready(Ok(self.agent.subagent_transcripts.borrow().iter().map(|updates| updates.iter().map(FakeUpdate::neutral).collect()).collect()))
    }
}

struct FakeMcp(Rc<FakeAgent>);

impl AgentMcpControl for FakeMcp {
    fn status(&self) -> LocalFuture<Result<Vec<McpServerState>>> {
        ready(Ok(self.0.mcp_server_states.borrow().clone()))
    }

    fn act(&self, action: McpAction, server: &str) -> LocalFuture<Result<()>> {
        if self.0.mcp_failing.borrow().as_deref() == Some(server) {
            return ready(Err(err!("Server not found")));
        }
        self.0.mcp_actions.borrow_mut().push(FakeMcpAction { action, server: server.into() });
        ready(Ok(()))
    }

    fn sign_in(&self, server: &str) -> Option<LocalFuture<Result<McpSignIn>>> {
        let sign_in = self.0.mcp_sign_in.borrow().clone()?;
        self.0.mcp_sign_ins.borrow_mut().push(server.into());
        Some(ready(Ok(sign_in)))
    }

    fn can_sign_in(&self) -> bool {
        self.0.mcp_sign_in.borrow().is_some()
    }
}

impl AgentConnection for FakeAgent {
    fn is_running(&self) -> bool {
        self.running.get()
    }

    fn start(&self, events: Rc<dyn AgentConnectionEvents>) -> Result<Option<u32>> {
        let on_start = self.on_start.borrow().clone();
        if let Some(on_start) = on_start {
            on_start()?;
        }
        self.events.replace(Some(events));
        self.running.set(true);
        Ok(None)
    }

    fn open(&self) -> LocalFuture<Result<SessionOpened>> {
        let open = self.opening.borrow().clone();
        self.call("open");
        let Some(delay) = self.init.open_delay_ms else { return ready(self.finish_open(open)) };
        let this = self.rc();
        boxed(async move {
            rt::sleep(delay).await;
            this.finish_open(open)
        })
    }

    fn prompt(&self, input: PromptInput) -> LocalFuture<Result<TurnResult>> {
        self.call("prompt");
        let session_id = self.session_id();
        let text = input.text.clone();
        let prompt = if text.is_empty() { Vec::new() } else { vec![value!({ "type": "text", "text": text })] };
        self.prompts.borrow_mut().push(FakePrompt { session_id: session_id.clone(), text: text.clone(), input });
        let turn = RunningTurn::begin(&self.running_turns);
        let script = self.script.borrow().clone();
        let running = script.map(|script| script(self.rc(), FakePromptInput { session_id, prompt, text }));
        boxed(async move {
            let stopped = match running {
                Some(running) => running.await?,
                None => None,
            };
            drop(turn);
            rt::tick().await;
            Ok(TurnResult {
                stop_reason: stopped.unwrap_or_else(|| "end_turn".into()),
                usage: Some(TurnUsage { input_tokens: Some(10), output_tokens: Some(5), total_tokens: Some(15), ..Default::default() }),
            })
        })
    }

    fn steer(&self, input: PromptInput) -> LocalFuture<Result<SteerOutcome>> {
        self.call("steer");
        if !self.init.steering {
            return ready(Err(err!("fake: 끼워 넣기를 받지 않는다")));
        }
        if self.running_turns.get() == 0 {
            return ready(Ok(SteerOutcome::Idle));
        }
        self.steered.borrow_mut().push(input.text);
        ready(Ok(SteerOutcome::Injected))
    }

    fn cancel(&self) {
        self.call("cancel");
        self.cancelled.set(self.cancelled.get() + 1);
    }

    fn set_config(&self, config_id: &str, value: &str) -> LocalFuture<Result<Option<Vec<SessionConfigOption>>>> {
        self.call("config");
        if let Some(failing) = self.config_error.borrow().as_ref().filter(|failing| failing.config_id == config_id) {
            return ready(Err(failing.error.clone()));
        }
        self.config_changes.borrow_mut().push(FakeConfigChange { config_id: config_id.into(), value: value.into() });
        for option in self.config.borrow_mut().iter_mut().filter(|option| jstr(jget(Some(&**option), &["id"])) == Some(config_id)) {
            option["currentValue"] = value.into();
        }
        ready(Ok(Some(self.config_options())))
    }

    fn list_sessions(&self, _cwd: &str) -> LocalFuture<Result<Vec<ListedSession>>> {
        self.call("list");
        let text = |entry: &Value, key: &str| jstring(jget(Some(entry), &[key]));
        ready(Ok(self
            .listed
            .borrow()
            .iter()
            .filter_map(|entry| {
                Some(ListedSession {
                    session_id: text(entry, "sessionId")?,
                    title: text(entry, "title"),
                    updated_at: text(entry, "updatedAt"),
                    cwd: text(entry, "cwd"),
                })
            })
            .collect()))
    }

    fn fork(&self, point: Option<ForkPoint>) -> LocalFuture<Result<SessionOpen>> {
        self.call("fork");
        if !self.init.fork {
            return ready(Err(err!("fake: 가르기를 받지 않는다")));
        }
        self.forks.borrow_mut().push(point);
        self.fork_count.set(self.fork_count.get() + 1);
        ready(Ok(SessionOpen::Resume { session_id: format!("fork-{}", self.fork_count.get()), replay: true }))
    }

    fn options(&self) -> LocalFuture<Result<AgentOptions>> {
        let on_options = self.on_options.borrow().clone();
        if let Some(on_options) = on_options {
            return on_options();
        }
        self.call("options");
        ready(Ok(self.agent_options()))
    }

    fn subagents(&self) -> Option<Rc<dyn AgentSubagents>> {
        Some(Rc::new(FakeSubagents { agent: self.rc(), tool: self.init.subagent_tool.clone()? }))
    }

    fn side_question(&self, question: &str) -> Option<LocalFuture<Result<Option<String>>>> {
        self.asked.borrow_mut().push(question.into());
        Some(ready(Ok(self.side_answer.borrow().clone())))
    }

    fn stop_task(&self, task_id: &str) -> Option<LocalFuture<Result<()>>> {
        if let Some(error) = self.stop_task_error.borrow().clone() {
            return Some(ready(Err(error)));
        }
        self.stopped_tasks.borrow_mut().push(task_id.into());
        Some(ready(Ok(())))
    }

    fn task_output(&self, task_id: &str) -> Option<LocalFuture<Result<Option<TaskOutput>>>> {
        let output = self.task_outputs.borrow().get(task_id).map(|text| TaskOutput { text: text.clone(), truncated: self.task_output_truncated.get() });
        Some(ready(Ok(output)))
    }

    fn rewind_files(&self, point: ForkPoint, dry_run: bool) -> Option<LocalFuture<Result<FileRewind>>> {
        self.file_rewinds.borrow_mut().push(FakeFileRewind { point, dry_run });
        Some(ready(Ok(self.file_rewind.borrow().clone().unwrap_or_else(|| FileRewind { error: Some("지점이 없습니다.".into()), ..Default::default() }))))
    }

    fn reload(&self) -> Option<LocalFuture<Result<ReloadOutcome>>> {
        self.reloads.set(self.reloads.get() + 1);
        Some(ready(self.reload_outcome.borrow().clone()))
    }

    fn inspect(&self, topic: AgentInspectTopic) -> Option<LocalFuture<Result<Vec<InspectSection>>>> {
        Some(ready(Ok(self.inspected.borrow().get(&topic).cloned().unwrap_or_default())))
    }

    fn send_to_background(&self, tool_use_id: Option<&str>) -> Option<LocalFuture<Result<()>>> {
        self.backgrounded.borrow_mut().push(tool_use_id.map(String::from));
        Some(ready(Ok(())))
    }

    fn rename(&self, title: &str) -> Option<LocalFuture<Result<()>>> {
        self.renamed.borrow_mut().push(title.into());
        Some(ready(Ok(())))
    }

    fn plan_usage(&self) -> Option<LocalFuture<Result<PlanUsage>>> {
        self.plan_usage.borrow().clone().map(ready)
    }

    fn mcp(&self) -> Option<Rc<dyn AgentMcpControl>> {
        Some(Rc::new(FakeMcp(self.rc())))
    }

    fn close(&self, options: SessionClose) -> LocalFuture<Result<()>> {
        let on_close = self.on_close.borrow().clone();
        if let Some(on_close) = on_close {
            return on_close(options);
        }
        self.call("close");
        self.discards.borrow_mut().push(options.discard);
        ready(Ok(()))
    }

    fn close_input(&self) {
        let on_close_input = self.on_close_input.borrow().clone();
        match on_close_input {
            Some(on_close_input) => on_close_input(),
            None => self.exit(0, ""),
        }
    }

    fn signal(&self, signal: i32) {
        let on_signal = self.on_signal.borrow().clone();
        match on_signal {
            Some(on_signal) => on_signal(signal),
            None => self.exit(143, ""),
        }
    }
}

pub async fn until(condition: impl Fn() -> bool) -> Result<()> {
    until_within(condition, 3_000).await
}

pub async fn until_within(condition: impl Fn() -> bool, timeout_ms: u64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while !condition() {
        if Instant::now() > deadline {
            bail!("until: 시간 초과");
        }
        rt::sleep(5).await;
    }
    Ok(())
}
