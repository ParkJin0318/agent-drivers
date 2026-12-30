use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use agent_protocol::{
    BackgroundTaskState, BackgroundTaskUpdate, CompactionStatus, ContextUsage, JsonObject, McpServerState, NoticeSeverity, PlanEntry, RateLimit,
    RateLimitStatus, SessionCommand, SessionCost, SessionUpdate, ToolCallUpdate, ToolProgress, ToolStatus, canonical_tool_name, jarr, jbool, jget, jint, jnum,
    jobj, jstr, jstring, parse_json, t,
};
use indexmap::IndexMap;
use jskit::regex::RegexExt;
use jskit::text::{self, trim};
use jskit::{Num, re};
use serde_json::{Value, json};

pub use crate::tools::content_text;

use crate::human_turn::{ClaudeUserLine, block_type, claude_user_line};
use crate::tools::{ClaudePlan, PLAN_TOOLS, input_object, tool_facts, tool_result_images, tool_result_text, without_image_body};
use crate::transcript::queued_turn;
use agent_core::uri::decode_uri;

fn denial_source(kind: Option<&str>) -> String {
    match kind {
        Some("classifier") => t!("Auto mode's classifier"),
        Some("rule") => t!("A deny rule"),
        Some("mode") => t!("The current permission mode"),
        Some("asyncAgent") => t!("The background agent's permissions"),
        Some("safetyCheck") => t!("A safety check"),
        Some("workingDir") => t!("The working folder scope"),
        Some("sandboxOverride") => t!("The sandbox"),
        _ => t!("Permission settings"),
    }
}

pub trait ClaudeStreamSink {
    fn update(&self, update: SessionUpdate);
    fn background_task(&self, update: BackgroundTaskUpdate);
    fn mcp_servers(&self, servers: Vec<McpServerState>);
}

struct OpenBlock {
    tool: Option<(String, String)>,
    json: String,
    units: usize,
    drawn: usize,
}

struct OpenMessage {
    id: String,
    blocks: HashMap<u64, OpenBlock>,
}

fn task_state(status: Option<&str>) -> Option<BackgroundTaskState> {
    match status? {
        "running" | "pending" | "paused" => Some(BackgroundTaskState::Running),
        "completed" => Some(BackgroundTaskState::Completed),
        "failed" => Some(BackgroundTaskState::Failed),
        "killed" | "stopped" => Some(BackgroundTaskState::Stopped),
        _ => None,
    }
}

const PARTIAL_STEP: usize = 160;

pub fn parse_partial_json(text: &str) -> Option<Value> {
    let mut closers: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for c in text.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => closers.push('}'),
            '[' => closers.push(']'),
            '}' | ']' => {
                closers.pop();
            }
            _ => {}
        }
    }
    let closing: String = closers.iter().rev().collect();
    let mut body = text.to_owned();
    if in_string {
        body.push_str(if escaped { "\\\"" } else { "\"" });
    }
    for _ in 0..3 {
        if let Some(value) = parse_json(&format!("{body}{closing}")) {
            return Some(value);
        }
        let trimmed = re!(r"[,:]\s*$").replace(&body, "").into_owned();
        let trimmed = re!(r#",?\s*"(?:[^"\\]|\\.)*"\s*$"#).replace(&trimmed, "").into_owned();
        if trimmed == body {
            return None;
        }
        body = trimmed;
    }
    None
}

struct AttachedFile {
    path: String,
    directory: bool,
}

fn attached_file(text: &str) -> Option<AttachedFile> {
    let link = re!(r"^\[@([^\]\n]+)\]\(file://([^)\s]+)\)$").groups(trim(text))?;
    let path = decode_uri(link[2].as_deref()?).ok()?;
    let bare = path.trim_end_matches('/');
    Some(AttachedFile {
        path: if bare.is_empty() { "/".to_owned() } else { bare.to_owned() },
        directory: link[1].as_deref().is_some_and(|name| name.ends_with('/')) || path.ends_with('/'),
    })
}

fn strip_local_command(text: &str) -> String {
    trim(&re!(r"</?local-command-(stdout|stderr)>").replace_all(text, "")).to_owned()
}

const NO_RESPONSE: &str = "No response requested.";

fn filled(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

fn said(text: Option<&str>) -> Option<&str> {
    filled(text.map(trim))
}

pub fn decode_commands(json: Option<&Value>) -> Vec<SessionCommand> {
    jarr(json)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = filled(jstr(jget(entry, &["name"])))?;
            Some(SessionCommand {
                name: name.strip_prefix('/').unwrap_or(name).to_owned(),
                description: jstring(jget(entry, &["description"])).unwrap_or_default(),
                hint: filled(jstr(jget(entry, &["argumentHint"]))).map(str::to_owned),
            })
        })
        .collect()
}

pub fn decode_rate_limit(json: Option<&Value>) -> Option<RateLimit> {
    let status = RateLimitStatus::parse(jstr(jget(json, &["status"]))?)?;
    let window = jstr(jget(json, &["rateLimitType"]));
    let utilization = jnum(jget(json, &["utilization"])).or_else(|| jnum(jget(json, &["unifiedWindows", window?, "utilization"])));
    Some(RateLimit {
        status,
        resets_at: jnum(jget(json, &["resetsAt"])).map(Num),
        window: window.map(str::to_owned),
        utilization: utilization.map(Num),
        using_overage: (jget(json, &["isUsingOverage"]) == Some(&Value::Bool(true))).then_some(true),
    })
}

pub fn decode_mcp_servers(json: Option<&Value>) -> Vec<McpServerState> {
    jarr(json)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = jstring(jget(entry, &["name"]))?;
            let detail = jstr(jget(entry, &["source"])).or_else(|| jstr(jget(entry, &["scope"])));
            let parts: Vec<&str> = [detail, jstr(jget(entry, &["error"]))].into_iter().filter_map(filled).collect();
            Some(McpServerState {
                name,
                status: jstring(jget(entry, &["status"])).unwrap_or_default(),
                detail: if parts.is_empty() { None } else { Some(parts.join(" · ")) },
            })
        })
        .collect()
}

enum Shown {
    Update(SessionUpdate),
    BackgroundTask(BackgroundTaskUpdate),
    McpServers(Vec<McpServerState>),
}

struct Launched {
    tool_id: String,
    settled: bool,
}

#[derive(Default)]
struct StreamState {
    cwd: String,
    out: Vec<Shown>,
    open: HashMap<String, OpenMessage>,
    streamed: HashSet<String>,
    tools: HashMap<String, String>,
    composing: IndexMap<String, Option<String>>,
    launched: IndexMap<String, Launched>,
    agent_tasks: HashMap<String, String>,
    plan: ClaudePlan,
    used: f64,
    size: f64,
    breakdown: Option<ContextUsage>,
    retrying: bool,
    cost: Option<f64>,
    rate_limit: Option<RateLimit>,
    compaction: usize,
    compacting: bool,
    pending_boundary: bool,
}

pub struct ClaudeStream {
    sink: Rc<dyn ClaudeStreamSink>,
    state: RefCell<StreamState>,
}

impl ClaudeStream {
    pub fn new(sink: Rc<dyn ClaudeStreamSink>, cwd: &str) -> Self {
        ClaudeStream { sink, state: RefCell::new(StreamState { cwd: cwd.to_owned(), ..Default::default() }) }
    }

    fn apply(&self, change: impl FnOnce(&mut StreamState)) {
        let out = {
            let mut state = self.state.borrow_mut();
            change(&mut state);
            std::mem::take(&mut state.out)
        };
        for shown in out {
            match shown {
                Shown::Update(update) => self.sink.update(update),
                Shown::BackgroundTask(update) => self.sink.background_task(update),
                Shown::McpServers(servers) => self.sink.mcp_servers(servers),
            }
        }
    }

    pub fn replayed(&self) {
        self.apply(|state| {
            state.settle_boundary();
            state.open.clear();
        });
    }

    pub fn set_context(&self, used: Option<f64>, size: Option<f64>, breakdown: Option<ContextUsage>) {
        self.apply(|state| {
            state.used = used.unwrap_or(state.used);
            state.size = size.filter(|size| *size > 0.0).unwrap_or(state.size);
            state.breakdown = breakdown;
            state.emit_usage();
        });
    }

    pub fn receive(&self, message: &JsonObject, replay: bool) {
        self.apply(|state| state.receive(message, replay));
    }
}

fn parent_of(message: &JsonObject) -> Option<String> {
    jstring(message.get("parent_tool_use_id")).filter(|parent| !parent.is_empty())
}

fn notice(severity: NoticeSeverity, title: String, description: Option<&str>) -> SessionUpdate {
    SessionUpdate::Notice { severity, title, description: description.map(str::to_owned) }
}

fn block_index(event: Option<&Value>) -> Option<u64> {
    jnum(jget(event, &["index"])).map(|index| (index + 0.0).to_bits())
}

impl StreamState {
    fn send(&mut self, update: SessionUpdate) {
        self.out.push(Shown::Update(update));
    }

    fn show(&mut self, update: SessionUpdate) {
        self.settle_boundary();
        self.send(update);
    }

    fn show_tool(&mut self, update: ToolCallUpdate, created: bool) {
        self.show(SessionUpdate::ToolCall { update: Box::new(update), created });
    }

    fn compaction(&mut self, status: CompactionStatus, error: Option<&str>) {
        let id = format!("compaction-{}", self.compaction);
        self.send(SessionUpdate::Compaction { id, status, summary: None, error: error.map(str::to_owned) });
    }

    fn settle_boundary(&mut self) {
        if self.pending_boundary {
            self.pending_boundary = false;
            self.compaction += 1;
            self.compaction(CompactionStatus::Completed, None);
        }
    }

    fn emit_usage(&mut self) {
        if self.size <= 0.0 {
            return;
        }
        let breakdown = self.breakdown.take();
        self.send(SessionUpdate::Usage {
            used: self.used as i64,
            size: self.size as i64,
            cost: self.cost.map(|amount| SessionCost { amount: Num(amount), currency: "USD".to_owned() }),
            rate_limit: self.rate_limit.clone(),
            breakdown,
        });
    }

    fn receive(&mut self, message: &JsonObject, replay: bool) {
        match jstr(message.get("type")) {
            Some("stream_event") => {
                self.retrying = false;
                self.stream_event(message);
            }
            Some("assistant") => {
                self.retrying = false;
                self.assistant(message);
            }
            Some("auth_status") => {
                if let Some(error) = said(jstr(message.get("error"))) {
                    self.show(notice(NoticeSeverity::Error, t!("Couldn't check your login"), Some(error)));
                }
            }
            Some("user") => self.user(message, replay),
            Some("attachment") if replay => {
                if let Some(queued) = queued_turn(message) {
                    self.user(&queued, true);
                }
            }
            Some("system") => self.system(message, replay),
            Some("rate_limit_event") => {
                if let Some(rate_limit) = decode_rate_limit(message.get("rate_limit_info")) {
                    self.rate_limit = Some(rate_limit);
                    self.emit_usage();
                }
            }
            Some("prompt_suggestion") => {
                let prompts = said(jstr(message.get("suggestion"))).map(str::to_owned).into_iter().collect();
                self.send(SessionUpdate::Suggestions { prompts });
            }
            Some("conversation_reset") => {
                if let Some(session_id) = jstring(message.get("new_conversation_id")).filter(|_| !replay) {
                    self.send(SessionUpdate::ConversationReset { session_id });
                }
            }
            Some("result") => self.result(message),
            _ => {}
        }
    }

    fn tool_update(&self, id: &str, name: &str, input: Option<&Value>, status: ToolStatus, parent: Option<&String>) -> ToolCallUpdate {
        let facts = tool_facts(name, input, &self.cwd);
        ToolCallUpdate {
            tool_call_id: id.to_owned(),
            name: Some(canonical_tool_name(name)),
            kind: Some(facts.kind),
            title: Some(facts.title),
            status: Some(status),
            raw_input: input.map(|input| input_object(Some(input))),
            locations: facts.locations,
            diffs: facts.diffs,
            subagent: facts.subagent,
            parent_tool_use_id: parent.cloned(),
            ..Default::default()
        }
    }

    fn stream_event(&mut self, message: &JsonObject) {
        let event = message.get("event");
        let parent = parent_of(message);
        let key = parent.clone().unwrap_or_default();
        match jstr(jget(event, &["type"])) {
            Some("message_start") => {
                if let Some(id) = jstring(jget(event, &["message", "id"])) {
                    self.open.insert(key, OpenMessage { id, blocks: HashMap::new() });
                }
            }
            Some("content_block_start") => {
                let block = jget(event, &["content_block"]);
                let (Some(index), Some(kind), true) = (block_index(event), jstr(jget(block, &["type"])), self.open.contains_key(&key)) else { return };
                let mut tool = None;
                if let (true, Some(id), Some(name)) = (kind == "tool_use", jstring(jget(block, &["id"])), jstring(jget(block, &["name"]))) {
                    self.tools.insert(id.clone(), name.clone());
                    if !PLAN_TOOLS.contains(&name.as_str()) {
                        self.composing.insert(id.clone(), parent.clone());
                        let update = self.tool_update(&id, &name, None, ToolStatus::Pending, parent.as_ref());
                        self.show_tool(update, true);
                    }
                    tool = Some((id, name));
                }
                if let Some(current) = self.open.get_mut(&key) {
                    current.blocks.insert(index, OpenBlock { tool, json: String::new(), units: 0, drawn: 0 });
                }
            }
            Some("content_block_delta") => self.block_delta(event, &key, parent),
            _ => {}
        }
    }

    fn block_delta(&mut self, event: Option<&Value>, key: &str, parent: Option<String>) {
        let delta = jget(event, &["delta"]);
        let (Some(current), Some(index)) = (self.open.get_mut(key), block_index(event)) else { return };
        match jstr(jget(delta, &["type"])) {
            Some("text_delta") => {
                let Some(text) = filled(jstr(jget(delta, &["text"]))) else { return };
                let id = current.id.clone();
                self.streamed.insert(id.clone());
                self.show(SessionUpdate::AgentText { text: text.to_owned(), message_id: Some(id), parent_tool_use_id: parent });
            }
            Some("thinking_delta") => {
                let Some(text) = filled(jstr(jget(delta, &["thinking"]))) else { return };
                self.streamed.insert(current.id.clone());
                self.show(SessionUpdate::Thought { text: text.to_owned(), parent_tool_use_id: parent });
            }
            Some("input_json_delta") => {
                let Some(block) = current.blocks.get_mut(&index) else { return };
                let Some((tool_id, name)) = block.tool.clone().filter(|(_, name)| !PLAN_TOOLS.contains(&name.as_str())) else { return };
                let piece = jstr(jget(delta, &["partial_json"])).unwrap_or("");
                block.json.push_str(piece);
                block.units += text::len(piece);
                if block.units - block.drawn < PARTIAL_STEP {
                    return;
                }
                block.drawn = block.units;
                if let Some(partial) = parse_partial_json(&block.json).filter(Value::is_object) {
                    let update = self.tool_update(&tool_id, &name, Some(&partial), ToolStatus::Pending, parent.as_ref());
                    self.show_tool(update, false);
                }
            }
            _ => {}
        }
    }

    fn assistant(&mut self, message: &JsonObject) {
        let parent = parent_of(message);
        let body = message.get("message");
        let id = jstring(jget(body, &["id"]));
        let streamed = id.as_ref().is_some_and(|id| self.streamed.contains(id));
        let synthetic = jstr(jget(body, &["model"])) == Some("<synthetic>");
        for block in jarr(jget(body, &["content"])).into_iter().flatten() {
            match block_type(block) {
                Some("text") => {
                    let Some(text) = filled(jstr(jget(block, &["text"]))) else { continue };
                    if streamed || (synthetic && trim(text) == NO_RESPONSE) {
                        continue;
                    }
                    self.show(SessionUpdate::AgentText { text: text.to_owned(), message_id: id.clone(), parent_tool_use_id: parent.clone() });
                }
                Some("thinking") => {
                    let Some(text) = filled(jstr(jget(block, &["thinking"]))).filter(|_| !streamed) else { continue };
                    self.show(SessionUpdate::Thought { text: text.to_owned(), parent_tool_use_id: parent.clone() });
                }
                Some("tool_use") => self.tool_use(block, parent.as_ref()),
                _ => {}
            }
        }
        if parent.is_none() && !synthetic {
            let usage = jget(body, &["usage"]);
            let used: f64 = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"]
                .iter()
                .map(|key| jnum(jget(usage, &[key])).unwrap_or(0.0))
                .sum();
            if used > 0.0 {
                self.used = used;
                self.emit_usage();
            }
        }
    }

    fn tool_use(&mut self, block: &Value, parent: Option<&String>) {
        let (Some(tool_id), Some(name)) = (jstr(jget(block, &["id"])), jstr(jget(block, &["name"]))) else { return };
        let known = self.tools.insert(tool_id.to_owned(), name.to_owned()).is_some();
        self.composing.shift_remove(tool_id);
        let input = jget(block, &["input"]);
        if PLAN_TOOLS.contains(&name) {
            let entries = if parent.is_none() { self.plan.tool_use(name, tool_id, input) } else { None };
            self.send_plan(entries);
            return;
        }
        let update = self.tool_update(tool_id, name, input, ToolStatus::InProgress, parent);
        self.show_tool(update, !known);
    }

    fn send_plan(&mut self, entries: Option<Vec<PlanEntry>>) {
        if let Some(entries) = entries {
            self.send(SessionUpdate::Plan { entries });
        }
    }

    fn user(&mut self, message: &JsonObject, replay: bool) {
        let parent = parent_of(message);
        let content = jget(message.get("message"), &["content"]);
        let plain = jstr(content).map(|text| vec![json!({ "type": "text", "text": text })]);
        let blocks: &[Value] = plain.as_deref().or_else(|| jarr(content).map(Vec::as_slice)).unwrap_or_default();
        if blocks.iter().any(|block| block_type(block) == Some("tool_result")) {
            let present = |key: &str| message.get(key).filter(|value| !value.is_null());
            let structured = present("tool_use_result").or_else(|| message.get("toolUseResult"));
            for block in blocks.iter().filter(|block| block_type(block) == Some("tool_result")) {
                self.tool_result(block, structured, parent.as_ref(), replay);
            }
            return;
        }
        if parent.is_some() {
            return;
        }
        let uuid = jstring(message.get("uuid"));
        let line = claude_user_line(message);
        if !replay {
            if let (Some(&Value::Bool(true)), Some(message_id), ClaudeUserLine::Human | ClaudeUserLine::Command { .. }) = (message.get("isReplay"), uuid, line)
            {
                self.send(SessionUpdate::UserRecorded { message_id });
            }
            return;
        }
        match line {
            ClaudeUserLine::Hidden => {}
            ClaudeUserLine::Interrupted => self.show(SessionUpdate::Interrupted),
            ClaudeUserLine::Command { text } => {
                let after = self.pending_boundary && re!(r"^/compact(\s|$)").test(&text);
                let said = SessionUpdate::UserText { text, message_id: uuid };
                if after {
                    self.send(said);
                    self.settle_boundary();
                } else {
                    self.show(said);
                }
            }
            ClaudeUserLine::Human => self.human(blocks, uuid),
        }
    }

    fn human(&mut self, blocks: &[Value], uuid: Option<String>) {
        let mut first = true;
        for block in blocks {
            match block_type(block) {
                Some("text") => {
                    let Some(text) = filled(jstr(jget(block, &["text"]))) else { continue };
                    if let Some(AttachedFile { path, directory }) = attached_file(text) {
                        self.show(SessionUpdate::UserFile { path, directory });
                        continue;
                    }
                    let text = if first { text.to_owned() } else { format!("\n{text}") };
                    self.show(SessionUpdate::UserText { text, message_id: uuid.clone() });
                    first = false;
                }
                Some("image") => {
                    if let (Some(data), Some(media_type)) = (jstring(jget(block, &["source", "data"])), jstring(jget(block, &["source", "media_type"]))) {
                        self.show(SessionUpdate::UserImage { media_type, data });
                    }
                }
                _ => {}
            }
        }
    }

    fn tool_result(&mut self, block: &Value, structured: Option<&Value>, parent: Option<&String>, replay: bool) {
        let Some(tool_id) = jstr(jget(block, &["tool_use_id"])) else { return };
        let name = self.tools.get(tool_id).cloned().unwrap_or_default();
        let content = jget(block, &["content"]);
        if PLAN_TOOLS.contains(&name.as_str()) {
            let entries = if parent.is_none() { self.plan.tool_result(tool_id, content, structured) } else { None };
            self.send_plan(entries);
            return;
        }
        if !replay && self.launched_in_background(tool_id, structured) {
            return;
        }
        let failed = jbool(jget(block, &["is_error"])) == Some(true);
        let update = ToolCallUpdate {
            tool_call_id: tool_id.to_owned(),
            status: Some(if failed { ToolStatus::Failed } else { ToolStatus::Completed }),
            text: tool_result_text(&name, content, structured),
            images: Some(tool_result_images(content)).filter(|images| !images.is_empty()),
            raw_output: jobj(structured).and_then(|_| without_image_body(structured)),
            parent_tool_use_id: parent.cloned(),
            ..Default::default()
        };
        self.show_tool(update, false);
    }

    fn system(&mut self, message: &JsonObject, replay: bool) {
        let field = |key: &str| jstr(message.get(key));
        match field("subtype") {
            Some("init") => {
                self.out.push(Shown::McpServers(decode_mcp_servers(message.get("mcp_servers"))));
                self.mode(message);
            }
            Some("status") => {
                self.mode(message);
                if field("status") == Some("compacting") {
                    if !self.compacting {
                        self.compacting = true;
                        self.compaction += 1;
                        self.compaction(CompactionStatus::InProgress, None);
                    }
                    return;
                }
                if let Some(result) = field("compact_result").filter(|_| self.compacting) {
                    self.compacting = false;
                    let status = if result == "success" { CompactionStatus::Completed } else { CompactionStatus::Failed };
                    self.compaction(status, filled(field("compact_error")));
                }
            }
            Some("compact_boundary") => {
                self.compacting = false;
                if replay {
                    self.settle_boundary();
                    self.pending_boundary = true;
                    return;
                }
                self.compaction += 1;
                self.compaction(CompactionStatus::Completed, None);
            }
            Some("commands_changed") => self.send(SessionUpdate::Commands { commands: decode_commands(message.get("commands")) }),
            Some(subtype @ ("local_command" | "local_command_output")) => {
                if subtype == "local_command" && !replay {
                    return;
                }
                let text = strip_local_command(field("content").unwrap_or(""));
                if !text.is_empty() {
                    self.show(SessionUpdate::AgentText { text: format!("{text}\n"), message_id: None, parent_tool_use_id: None });
                }
            }
            Some("informational") => {
                let severity = match field("level") {
                    Some("warning") => NoticeSeverity::Warning,
                    Some("notice") => NoticeSeverity::Info,
                    _ => return,
                };
                if let Some(text) = said(field("content")) {
                    self.show(notice(severity, text.to_owned(), None));
                }
            }
            Some("model_refusal_fallback") => {
                if let (Some(original), Some(fallback)) = (field("original_model"), field("fallback_model")) {
                    let title = t!("{original} declined this request, so retrying with {fallback}.", original = original, fallback = fallback);
                    self.show(notice(NoticeSeverity::Warning, title, None));
                }
            }
            Some("model_refusal_no_fallback") => {
                let title = match field("original_model") {
                    None => t!("The model declined this request."),
                    Some(original) => t!("{original} declined this request.", original = original),
                };
                self.show(notice(NoticeSeverity::Warning, title, said(field("content"))));
            }
            Some("memory_recall") => {
                let Some(memories) = jarr(message.get("memories")).filter(|memories| !memories.is_empty()) else { return };
                let names: Vec<&str> = memories
                    .iter()
                    .filter_map(|memory| jstr(jget(memory, &["path"])))
                    .filter(|path| !path.starts_with('<'))
                    .map(|path| path.rsplit('/').next().unwrap_or(path))
                    .collect();
                let title = t!("Loaded {memoriesCount, plural, one {# memory} other {# memories}}.", memoriesCount = memories.len());
                let description = names.iter().take(8).copied().collect::<Vec<_>>().join(" · ");
                self.show(notice(NoticeSeverity::Info, title, (!names.is_empty()).then_some(description.as_str())));
            }
            Some("notification") => {
                let priority = field("priority");
                let Some(text) = said(field("text")).filter(|_| priority != Some("low")) else { return };
                let severity = if priority == Some("immediate") { NoticeSeverity::Warning } else { NoticeSeverity::Info };
                self.show(notice(severity, text.to_owned(), None));
            }
            Some("plugin_install") => {
                if field("status") != Some("failed") {
                    return;
                }
                let title = match field("name") {
                    None => t!("Couldn't install a plugin."),
                    Some(name) => t!("Couldn't install the plugin · {name}", name = name),
                };
                self.show(notice(NoticeSeverity::Warning, title, said(field("error"))));
            }
            Some("session_writes_lost") => {
                let history = jarr(message.get("lost")).into_iter().flatten().any(|item| item.as_str() == Some("transcript"));
                let what = if history { t!("conversation history") } else { t!("settings") };
                let title = t!("The disk is full, so the {what} couldn't be saved.", what = what);
                let description = if history {
                    t!("Part of this conversation may be missing when you reopen it. Free up disk space and try again.")
                } else {
                    t!("Free up disk space and try again.")
                };
                self.show(notice(NoticeSeverity::Error, title, Some(&description)));
            }
            Some("api_retry") => self.api_retry(message),
            Some("permission_denied") => self.permission_denied(message),
            Some("session_title_changed") => {
                if let Some(title) = field("title") {
                    self.send(SessionUpdate::SessionInfo { title: Some(title.to_owned()) });
                }
            }
            Some("task_started" | "task_updated" | "task_notification") => {
                self.agent_task(message);
                if let Some(update) = decode_task(message) {
                    self.out.push(Shown::BackgroundTask(update));
                }
            }
            Some("background_tasks_changed") => self.background_tasks_changed(message),
            Some("task_progress") => self.task_progress(message),
            _ => {}
        }
    }

    fn mode(&mut self, message: &JsonObject) {
        if let Some(mode_id) = jstring(message.get("permissionMode")) {
            self.send(SessionUpdate::Mode { mode_id });
        }
    }

    fn launched_in_background(&mut self, tool_id: &str, structured: Option<&Value>) -> bool {
        if jstr(jget(structured, &["status"])) != Some("async_launched") {
            return false;
        }
        let Some(task_id) = jstring(jget(structured, &["agentId"])).or_else(|| self.agent_tasks.get(tool_id).cloned()) else { return false };
        self.launched.insert(task_id, Launched { tool_id: tool_id.to_owned(), settled: false });
        true
    }

    fn agent_task(&mut self, message: &JsonObject) {
        let Some(task_id) = jstr(message.get("task_id")) else { return };
        let subtype = jstr(message.get("subtype"));
        if subtype == Some("task_started") {
            if let Some(tool_id) = jstring(message.get("tool_use_id")).filter(|_| is_agent_task(message)) {
                self.agent_tasks.insert(tool_id, task_id.to_owned());
            }
            return;
        }
        let Some(launched) = self.launched.get_mut(task_id) else { return };
        let notified = subtype == Some("task_notification");
        let status = if notified { jstr(message.get("status")) } else { jstr(jget(message.get("patch"), &["status"])) };
        let Some(state) = task_state(status).filter(|state| *state != BackgroundTaskState::Running) else { return };
        let tool_call_id = launched.tool_id.clone();
        if notified {
            self.launched.shift_remove(task_id);
        } else {
            launched.settled = true;
        }
        let report = if notified { said(jstr(message.get("summary"))) } else { None };
        let update = ToolCallUpdate {
            tool_call_id,
            status: Some(if state == BackgroundTaskState::Completed { ToolStatus::Completed } else { ToolStatus::Failed }),
            text: report.map(str::to_owned),
            ..Default::default()
        };
        self.show_tool(update, false);
    }

    fn background_tasks_changed(&mut self, message: &JsonObject) {
        let alive: HashSet<&str> = jarr(message.get("tasks")).into_iter().flatten().filter_map(|task| jstr(jget(task, &["task_id"]))).collect();
        let (kept, gone): (IndexMap<_, _>, IndexMap<_, _>) = std::mem::take(&mut self.launched).into_iter().partition(|(id, _)| alive.contains(id.as_str()));
        self.launched = kept;
        for launched in gone.into_values().filter(|launched| !launched.settled) {
            let update = ToolCallUpdate { tool_call_id: launched.tool_id, status: Some(ToolStatus::Completed), ..Default::default() };
            self.show_tool(update, false);
        }
    }

    fn task_progress(&mut self, message: &JsonObject) {
        let Some(tool_id) = jstr(message.get("tool_use_id")).filter(|id| self.tools.contains_key(*id)) else { return };
        let activity = jstr(message.get("summary")).or_else(|| jstr(message.get("description")));
        let usage = message.get("usage");
        let update = ToolCallUpdate {
            tool_call_id: tool_id.to_owned(),
            progress: Some(ToolProgress {
                activity: said(activity).map(str::to_owned),
                tool_uses: jint(jget(usage, &["tool_uses"])),
                tokens: jint(jget(usage, &["total_tokens"])),
            }),
            ..Default::default()
        };
        self.send(SessionUpdate::ToolCall { update: Box::new(update), created: false });
    }

    fn api_retry(&mut self, message: &JsonObject) {
        let attempt = jnum(message.get("attempt")).unwrap_or(0.0);
        let silent = jobj(message.get("no_response")).is_some();
        if self.retrying || (attempt < 2.0 && !silent) {
            return;
        }
        self.retrying = true;
        let cause = match jnum(message.get("error_status")) {
            _ if silent => t!("because it isn't responding"),
            Some(529.0) => t!("because the server is busy"),
            Some(429.0) => t!("after hitting the rate limit"),
            Some(status) => t!("after an error ({status})", status = status),
            None => t!("after a connection error"),
        };
        let description =
            jnum(message.get("max_retries")).filter(|limit| *limit > 0.0).map(|limit| t!("Attempt {attempt}/{limit}", attempt = attempt, limit = limit));
        self.show(notice(NoticeSeverity::Warning, t!("Retrying the API {cause}", cause = cause), description.as_deref()));
    }

    fn permission_denied(&mut self, message: &JsonObject) {
        let kind = jstr(message.get("decision_reason_type"));
        let Some(tool) = jstr(message.get("tool_name")).filter(|_| kind != Some("hook")) else { return };
        let reason = jstr(message.get("decision_reason")).or_else(|| jstr(message.get("message")));
        let title = t!("{source} denied the {tool} call", source = denial_source(kind), tool = canonical_tool_name(tool));
        self.show(notice(NoticeSeverity::Warning, title, said(reason).map(|reason| text::slice(first_line(reason), 0, 300))));
    }

    fn result(&mut self, message: &JsonObject) {
        self.retrying = false;
        self.cost = jnum(message.get("total_cost_usd")).or(self.cost);
        let window = jobj(message.get("modelUsage"))
            .into_iter()
            .flat_map(|usage| usage.values())
            .filter_map(|usage| jnum(jget(usage, &["contextWindow"])))
            .fold(0.0, f64::max);
        if window > 0.0 {
            self.size = window;
        }
        self.open.clear();
        let (kept, dropped): (IndexMap<_, _>, IndexMap<_, _>) = std::mem::take(&mut self.composing).into_iter().partition(|(_, parent)| parent.is_some());
        self.composing = kept;
        for tool_call_id in dropped.into_keys() {
            let update = ToolCallUpdate { tool_call_id, status: Some(ToolStatus::Failed), ..Default::default() };
            self.send(SessionUpdate::ToolCall { update: Box::new(update), created: false });
        }
        self.emit_usage();
    }
}

fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or(text)
}

fn is_agent_task(message: &JsonObject) -> bool {
    jstr(message.get("task_type")).is_some_and(|kind| kind.contains("agent")) || message.contains_key("subagent_type")
}

pub fn decode_task(message: &JsonObject) -> Option<BackgroundTaskUpdate> {
    let id = jstring(message.get("task_id"))?;
    let short = |text: &str| text::slice(text, 0, 200).to_owned();
    match jstr(message.get("subtype"))? {
        "task_started" => {
            if is_agent_task(message) || message.get("skip_transcript") == Some(&Value::Bool(true)) {
                return None;
            }
            let title = jstring(message.get("description")).unwrap_or_else(|| t!("Background task"));
            Some(BackgroundTaskUpdate {
                id,
                title: Some(short(first_line(&title))),
                state: Some(BackgroundTaskState::Running),
                backgrounded: Some(message.get("is_backgrounded") != Some(&Value::Bool(false))),
                tool_use_id: jstring(message.get("tool_use_id")),
                ..Default::default()
            })
        }
        "task_updated" => {
            let patch = message.get("patch");
            let state = task_state(jstr(jget(patch, &["status"])));
            let backgrounded = jbool(jget(patch, &["is_backgrounded"]));
            let error = jstr(jget(patch, &["error"]));
            if state.is_none() && backgrounded.is_none() && error.is_none() {
                return None;
            }
            Some(BackgroundTaskUpdate { id, state, backgrounded, summary: error.map(short), ..Default::default() })
        }
        "task_notification" => Some(BackgroundTaskUpdate {
            id,
            state: Some(task_state(jstr(message.get("status")))?),
            output_file: filled(jstr(message.get("output_file"))).map(str::to_owned),
            summary: filled(jstr(message.get("summary"))).map(short),
            ..Default::default()
        }),
        _ => None,
    }
}
