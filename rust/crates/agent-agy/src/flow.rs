use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_core::promise::{promise, run_now};
use agent_core::uri::decode_uri;
use agent_protocol::{
    BackgroundTaskState, BackgroundTaskUpdate, CompactionStatus, ContextUsage, ContextUsageCategory, ContextUsageKind, JsonObject, SessionUpdate, jarr, jbool,
    jget, jint, jnum, jobj, jstr, jstring, t,
};
use futures::StreamExt;
use futures::stream::LocalBoxStream;
use indexmap::{IndexMap, IndexSet};
use jskit::rt::{self, AbortController, AbortSignal, Deferred, LocalFuture, Timer};
use jskit::{Result, text};
use serde_json::{Value, json};
use uuid::Uuid;

const STREAM_METHOD: &str = "StreamAgentStateUpdates";
const VERBOSITY: &str = "CLIENT_TRAJECTORY_VERBOSITY_PROD_UI";
const STEP_CHECKPOINT: &str = "CORTEX_STEP_TYPE_CHECKPOINT";
const STATUS_DONE: &str = "CORTEX_STEP_STATUS_DONE";
const STATUS_ERROR: &str = "CORTEX_STEP_STATUS_ERROR";
const STATUS_CANCELED: &str = "CORTEX_STEP_STATUS_CANCELED";
const RUN_RUNNING: &str = "CASCADE_RUN_STATUS_RUNNING";

const MAX_CHILD_WATCHES: usize = 16;
const MAX_RETRIES: u64 = 3;
const CHILD_IDLE_GRACE_MS: u64 = 15_000;

fn tool_task_id(tool_call_id: &str) -> String {
    format!("tool:{tool_call_id}")
}

fn token_group_name(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "TOKEN_TYPE_SYSTEM_PROMPT" => "System prompt",
        "TOKEN_TYPE_TOOLS" => "System tools",
        "TOKEN_TYPE_MCP_TOOLS" => "MCP tools",
        "TOKEN_TYPE_RULES" => "Memory files",
        "TOKEN_TYPE_SKILLS" => "Skills",
        "TOKEN_TYPE_SUBAGENTS" => "Custom agents",
        "TOKEN_TYPE_CHAT_MESSAGES" => "Messages",
        _ => return None,
    })
}

pub fn context_usage_from_flow(usage: Option<&Value>) -> Option<ContextUsage> {
    let used = jint(jget(usage, &["estimatedTokensUsed"]))?;
    let max = jint(jget(usage, &["maxContextTokens"])).filter(|max| *max > 0)?;
    let mut categories: Vec<ContextUsageCategory> = jarr(jget(usage, &["tokenGroups"]))
        .into_iter()
        .flatten()
        .filter_map(|group| {
            let name = token_group_name(jstr(jget(group, &["type"])).unwrap_or("")).or_else(|| jstr(jget(group, &["name"])))?;
            Some(ContextUsageCategory { name: name.to_owned(), tokens: jint(jget(group, &["numTokens"]))?, kind: ContextUsageKind::Used })
        })
        .collect();
    if max > used {
        categories.push(ContextUsageCategory { name: "Free space".to_owned(), tokens: max - used, kind: ContextUsageKind::Free });
    }
    Some(ContextUsage { categories, total_tokens: used, max_tokens: max, auto_compact_threshold: None, is_auto_compact_enabled: false })
}

fn file_path(uri: Option<&str>) -> Option<String> {
    decode_uri(uri?.strip_prefix("file://")?).ok()
}

fn finished_state(step: &Value) -> Option<BackgroundTaskState> {
    match jstr(jget(step, &["status"]))? {
        STATUS_DONE => Some(match jnum(jget(step, &["runCommand", "exitCode"])) {
            Some(code) if code != 0.0 => BackgroundTaskState::Failed,
            _ => BackgroundTaskState::Completed,
        }),
        STATUS_ERROR => Some(BackgroundTaskState::Failed),
        STATUS_CANCELED => Some(BackgroundTaskState::Stopped),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowChild {
    pub conversation_id: String,
    pub step_index: i64,
    pub tool_call_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlowEvents {
    pub children: Vec<FlowChild>,
    pub tasks: Vec<BackgroundTaskUpdate>,
    pub updates: Vec<SessionUpdate>,
    pub running: bool,
    pub idle: bool,
    pub first: bool,
}

pub struct FlowReader {
    main: bool,
    past: bool,
    tool_calls: IndexMap<i64, String>,
    children: IndexSet<String>,
    checkpoints: IndexSet<i64>,
    tasks: IndexMap<String, String>,
    primed: bool,
}

impl FlowReader {
    pub fn new(main: bool, past: bool) -> Self {
        FlowReader { main, past, tool_calls: IndexMap::new(), children: IndexSet::new(), checkpoints: IndexSet::new(), tasks: IndexMap::new(), primed: false }
    }

    pub fn step_index(&self, tool_call_id: &str) -> Option<i64> {
        self.tool_calls.iter().find(|(_, id)| *id == tool_call_id).map(|(index, _)| *index)
    }

    pub fn tool_call_at(&self, step_index: i64) -> Option<&str> {
        self.tool_calls.get(&step_index).map(String::as_str)
    }

    pub fn learn(&mut self, step_index: i64, tool_call_id: &str) {
        self.tool_calls.insert(step_index, tool_call_id.to_owned());
    }

    pub fn read(&mut self, frame: &Value) -> FlowEvents {
        let update = jget(frame, &["update"]).filter(|update| !update.is_null()).unwrap_or(frame);
        let first = !self.primed;
        self.primed = true;
        let mut events = FlowEvents {
            running: jstr(jget(update, &["status"])) == Some(RUN_RUNNING),
            idle: jbool(jget(update, &["fullyIdle"])) == Some(true),
            first,
            ..FlowEvents::default()
        };
        let steps_update = jget(update, &["mainTrajectoryUpdate", "stepsUpdate"]);
        let indices = jarr(jget(steps_update, &["indices"])).into_iter().flatten();
        let steps = jarr(jget(steps_update, &["steps"])).into_iter().flatten();
        for (index, step) in indices.zip(steps) {
            if let Some(index) = jint(index) {
                self.step(index, step, &mut events);
            }
        }
        if !self.main {
            return events;
        }
        if let Some(background) = jobj(jget(update, &["backgroundTasksUpdate"])) {
            self.background(background, &mut events);
        }
        if let Some(usage) = context_usage_from_flow(jget(update, &["contextWindowUsage"])) {
            events.updates.push(SessionUpdate::Usage {
                used: usage.total_tokens,
                size: usage.max_tokens,
                cost: None,
                rate_limit: None,
                breakdown: Some(usage),
            });
        }
        events
    }

    fn step(&mut self, index: i64, step: &Value, events: &mut FlowEvents) {
        if let Some(tool_call_id) = jstr(jget(step, &["metadata", "toolCall", "id"])) {
            self.learn(index, tool_call_id);
        }
        for result in jarr(jget(step, &["invokeSubagent", "results"])).into_iter().flatten() {
            let Some(conversation_id) = jstring(jget(result, &["conversationId"])) else { continue };
            if !self.children.insert(conversation_id.clone()) || (events.first && !self.past) {
                continue;
            }
            events.children.push(FlowChild { conversation_id, step_index: index, tool_call_id: self.tool_calls.get(&index).cloned() });
        }
        if !self.main {
            return;
        }
        let status = jstr(jget(step, &["status"]));
        if jstr(jget(step, &["type"])) == Some(STEP_CHECKPOINT) && status == Some(STATUS_DONE) && self.checkpoints.insert(index) && !events.first {
            events.updates.push(SessionUpdate::Compaction {
                id: format!("checkpoint-{index}"),
                status: CompactionStatus::Completed,
                summary: None,
                error: None,
            });
        }
        if let Some(task_id) = jstr(jget(step, &["taskDetails", "id"]))
            && self.tasks.contains_key(task_id)
            && let Some(state) = finished_state(step)
            && let Some(id) = self.tasks.shift_remove(task_id)
        {
            events.tasks.push(BackgroundTaskUpdate { id, state: Some(state), ..BackgroundTaskUpdate::default() });
        }
    }

    fn background(&mut self, update: &JsonObject, events: &mut FlowEvents) {
        let Some(listed) = jarr(update.get("backgroundTasks")).filter(|listed| !listed.is_empty()) else {
            for (_, id) in self.tasks.drain(..) {
                events.tasks.push(BackgroundTaskUpdate { id, state: Some(BackgroundTaskState::Completed), ..BackgroundTaskUpdate::default() });
            }
            return;
        };
        for entry in listed {
            let snapshot = jget(entry, &["taskSnapshot"]);
            let tool_call_id =
                jstring(jget(entry, &["step", "metadata", "toolCall", "id"])).or_else(|| self.tool_calls.get(&jint(jget(snapshot, &["stepIndex"]))?).cloned());
            let (Some(task_id), Some(tool_call_id)) = (jstring(jget(snapshot, &["taskId"])), tool_call_id) else { continue };
            let id = tool_task_id(&tool_call_id);
            self.tasks.insert(task_id, id.clone());
            let title =
                jstring(jget(snapshot, &["description"])).or_else(|| jstring(jget(snapshot, &["toolSummary"]))).unwrap_or_else(|| t!("Background task"));
            events.tasks.push(BackgroundTaskUpdate {
                id,
                title: Some(text::slice(title.split('\n').next().unwrap_or(""), 0, 200).to_owned()),
                state: Some(BackgroundTaskState::Running),
                backgrounded: Some(true),
                tool_use_id: Some(tool_call_id),
                output_file: file_path(jstr(jget(snapshot, &["logUri"]))),
                summary: None,
            });
        }
    }
}

pub trait FlowServer {
    fn call(&self, method: &str, body: Value, timeout_ms: Option<u64>) -> LocalFuture<Result<Value>>;
    fn stream(&self, method: &str, body: Value, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>>;
}

pub trait AgyFlowSink {
    fn child(&self, conversation_id: &str, parent_tool_call_id: &str, historical: bool);
    fn background_task(&self, update: BackgroundTaskUpdate);
    fn update(&self, update: SessionUpdate);
    fn down(&self);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AgyFlowOptions {
    pub past: bool,
    pub retry_delay_ms: Option<u64>,
    pub child_idle_grace_ms: Option<u64>,
}

type SharedReader = Rc<RefCell<FlowReader>>;

pub struct AgyFlow {
    server: Rc<dyn FlowServer>,
    sink: Rc<dyn AgyFlowSink>,
    options: AgyFlowOptions,
    abort: AbortController,
    readers: RefCell<IndexMap<String, SharedReader>>,
    child_watches: Cell<usize>,
    alive: Cell<bool>,
    stopped: Cell<bool>,
    received: Deferred<bool>,
    delivered: Deferred<bool>,
}

impl AgyFlow {
    pub fn new(server: Rc<dyn FlowServer>, sink: Rc<dyn AgyFlowSink>, options: AgyFlowOptions) -> Rc<Self> {
        Rc::new(AgyFlow {
            server,
            sink,
            options,
            abort: AbortController::new(),
            readers: RefCell::default(),
            child_watches: Cell::new(0),
            alive: Cell::new(false),
            stopped: Cell::new(false),
            received: Deferred::new(),
            delivered: Deferred::new(),
        })
    }

    pub fn live(&self) -> bool {
        self.alive.get()
    }

    pub fn start(self: &Rc<Self>, conversation_id: &str, timeout_ms: u64) -> LocalFuture<bool> {
        let (watching, conversation_id) = (self.clone(), conversation_id.to_owned());
        run_now(async move {
            if rt::caught(watching.clone().watch_main(conversation_id)).await.is_err() {
                watching.fall();
            }
        });
        let flow = self.clone();
        promise(async move {
            if rt::within(timeout_ms, flow.received.wait()).await != Some(true) {
                flow.stop();
                return false;
            }
            flow.delivered.wait().await
        })
    }

    pub fn watch_child(self: &Rc<Self>, conversation_id: &str, historical: bool) {
        if self.stopped.get() || self.readers.borrow().contains_key(conversation_id) || self.child_watches.get() >= MAX_CHILD_WATCHES {
            return;
        }
        self.child_watches.set(self.child_watches.get() + 1);
        let (flow, conversation_id) = (self.clone(), conversation_id.to_owned());
        run_now(async move {
            let _watched = rt::finally(|| flow.child_watches.set(flow.child_watches.get() - 1));
            flow.watch_once(&conversation_id, historical).await;
        });
    }

    pub fn step_index(&self, conversation_id: &str, tool_call_id: &str) -> Option<i64> {
        let reader = self.readers.borrow().get(conversation_id).cloned()?;
        reader.borrow().step_index(tool_call_id)
    }

    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.alive.set(false);
        self.received.resolve(false);
        self.delivered.resolve(false);
        self.abort.abort();
    }

    fn request(&self, conversation_id: &str) -> Value {
        json!({ "conversationId": conversation_id, "subscriberId": Uuid::new_v4().to_string(), "trajectoryVerbosity": VERBOSITY })
    }

    fn reader(&self, conversation_id: &str, reader: FlowReader) -> SharedReader {
        let reader = Rc::new(RefCell::new(reader));
        self.readers.borrow_mut().insert(conversation_id.to_owned(), reader.clone());
        reader
    }

    async fn watch_main(self: Rc<Self>, conversation_id: String) {
        let reader = self.reader(&conversation_id, FlowReader::new(true, self.options.past));
        let mut failures = 0;
        while !self.stopped.get() {
            let mut frames = self.server.stream(STREAM_METHOD, self.request(&conversation_id), self.abort.signal.clone());
            while let Some(Ok(frame)) = frames.next().await {
                if self.stopped.get() {
                    return;
                }
                failures = 0;
                if !self.alive.replace(true) {
                    self.received.resolve(true);
                }
                self.deliver(&conversation_id, &reader, &frame).await;
                self.delivered.resolve(true);
            }
            drop(frames);
            if self.stopped.get() {
                return;
            }
            if !self.alive.get() {
                break;
            }
            failures += 1;
            if failures > MAX_RETRIES {
                break;
            }
            rt::sleep(self.options.retry_delay_ms.unwrap_or(500) * failures).await;
        }
        self.fall();
    }

    fn fall(&self) {
        if self.stopped.get() {
            return;
        }
        let was_live = self.alive.get();
        self.stop();
        if was_live {
            self.sink.down();
        }
    }

    async fn watch_once(&self, conversation_id: &str, historical: bool) {
        let reader = self.reader(conversation_id, FlowReader::new(false, true));
        let abort = AbortController::new();
        let outer = {
            let abort = abort.clone();
            self.abort.signal.on_abort(move || abort.abort())
        };
        let mut ran = false;
        let mut grace: Option<Timer> = None;
        let mut frames = self.server.stream(STREAM_METHOD, self.request(conversation_id), abort.signal.clone());
        while let Some(Ok(frame)) = frames.next().await {
            if self.stopped.get() {
                break;
            }
            let events = self.deliver(conversation_id, &reader, &frame).await;
            ran = ran || events.running;
            if historical || (ran && events.idle) {
                break;
            }
            if ran {
                if let Some(grace) = grace.take() {
                    grace.clear();
                }
            } else if events.idle && grace.is_none() {
                let abort = abort.clone();
                grace = Some(rt::set_timeout(self.options.child_idle_grace_ms.unwrap_or(CHILD_IDLE_GRACE_MS), move || abort.abort()));
            }
        }
        drop(frames);
        if let Some(grace) = grace {
            grace.clear();
        }
        abort.abort();
        outer();
    }

    async fn deliver(&self, conversation_id: &str, reader: &SharedReader, frame: &Value) -> FlowEvents {
        let events = reader.borrow_mut().read(frame);
        if events.children.iter().any(|child| child.tool_call_id.is_none()) {
            self.resolve(conversation_id, reader, &events.children).await;
        }
        for child in &events.children {
            let parent = child.tool_call_id.clone().or_else(|| reader.borrow().tool_call_at(child.step_index).map(str::to_owned));
            if let Some(parent) = parent {
                self.sink.child(&child.conversation_id, &parent, events.first);
            }
        }
        for task in &events.tasks {
            self.sink.background_task(task.clone());
        }
        for update in &events.updates {
            self.sink.update(update.clone());
        }
        events
    }

    async fn resolve(&self, conversation_id: &str, reader: &SharedReader, children: &[FlowChild]) {
        let unresolved = || children.iter().filter(|child| child.tool_call_id.is_none()).map(|child| child.step_index);
        let Some(from) = unresolved().min() else { return };
        let Ok(reply) = self.server.call("GetCascadeTrajectorySteps", json!({ "cascadeId": conversation_id, "stepOffset": from }), Some(60_000)).await else {
            return;
        };
        let steps = jarr(jget(&reply, &["steps"])).map(Vec::as_slice).unwrap_or_default();
        for step_index in unresolved() {
            let step = usize::try_from(step_index - from).ok().and_then(|at| steps.get(at));
            if let Some(tool_call_id) = jstr(jget(step, &["metadata", "toolCall", "id"])) {
                reader.borrow_mut().learn(step_index, tool_call_id);
            }
        }
    }
}
