use std::collections::BTreeMap;
use std::fmt;

use agent_core::{AgentError, AgentErrorCode};
use agent_protocol::{JsonObject, jarr, jget, jint, jobj, jstr, jstring, parse_json, t};
use futures::StreamExt;
use httpkit::{BodyStream, Fetch, FetchRequest, FetchResponse, default_fetch};
use jskit::lines::LineBuffer;
use jskit::regex::RegexExt;
use jskit::rt::AbortSignal;
use jskit::{Error, Result, json, re, string_enum, text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json as value};

pub const DEFAULT_LOCAL_MODEL_URL: &str = "http://127.0.0.1:8181/v1";
pub const DEFAULT_CONTEXT_SIZE: i64 = 32_768;
pub const LOCAL_TESTED_BUILD: &str = "b13145";

string_enum! {
    pub enum ChatToolType {
        Function = "function",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatToolCall {
    pub id: String,
    pub r#type: ChatToolType,
    pub function: ChatToolCallFunction,
}

impl ChatToolCall {
    pub fn new(id: impl Into<String>, name: impl Into<String>, arguments: impl Into<String>) -> Self {
        ChatToolCall { id: id.into(), r#type: ChatToolType::Function, function: ChatToolCallFunction { name: name.into(), arguments: arguments.into() } }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatImageURL {
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatContentPart {
    Text { text: String },
    ImageUrl { image_url: ChatImageURL },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChatContent {
    Text(String),
    Parts(Vec<ChatContentPart>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum ChatMessage {
    System {
        content: String,
    },
    User {
        content: ChatContent,
    },
    Assistant {
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_calls: Option<Vec<ChatToolCall>>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: JsonObject,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatTool {
    pub r#type: ChatToolType,
    pub function: ChatToolFunction,
}

impl ChatTool {
    pub fn new(name: impl Into<String>, description: impl Into<String>, parameters: JsonObject) -> Self {
        ChatTool { r#type: ChatToolType::Function, function: ChatToolFunction { name: name.into(), description: description.into(), parameters } }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ChatTool>,
    pub thinking: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatDelta {
    Reasoning { text: String },
    Text { text: String },
    ToolCall { id: String, name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatUsage {
    pub prompt: i64,
    pub completion: i64,
    pub cached: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatOutcome {
    pub text: String,
    pub reasoning: String,
    pub tool_calls: Vec<ChatToolCall>,
    pub finish_reason: String,
    pub usage: Option<ChatUsage>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerFacts {
    pub context_size: Option<i64>,
    pub build: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextOverflow {
    pub error: AgentError,
    pub prompt_tokens: Option<i64>,
    pub context_size: Option<i64>,
}

impl ContextOverflow {
    pub fn new(message: impl Into<String>, prompt_tokens: Option<i64>, context_size: Option<i64>) -> Self {
        ContextOverflow { error: AgentError { code: AgentErrorCode::Rejected, message: message.into() }, prompt_tokens, context_size }
    }
}

impl fmt::Display for ContextOverflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for ContextOverflow {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

pub fn normalize_base_url(url: Option<&str>) -> String {
    let trimmed = text::trim(url.unwrap_or_default()).trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_LOCAL_MODEL_URL.to_owned();
    }
    if re!(r"/v[0-9]+$").test(trimmed) { trimmed.to_owned() } else { format!("{trimmed}/v1") }
}

pub fn model_display_name(id: &str) -> String {
    let base = id.rsplit('/').next().unwrap_or(id);
    let base = match base.len().checked_sub(5) {
        Some(at) if base.is_char_boundary(at) && base[at..].eq_ignore_ascii_case(".gguf") => &base[..at],
        _ => base,
    };
    let name = re!(r"-[0-9]{5}-of-[0-9]{5}$").replace(base, "").into_owned();
    if name.is_empty() { id.to_owned() } else { name }
}

struct Failure {
    message: String,
    body: Option<Value>,
}

async fn error_text(response: &FetchResponse) -> Failure {
    let raw = response.text().await.unwrap_or_default();
    let body = parse_json(&raw);
    let message = jstring(jget(&body, &["error", "message"])).or_else(|| jstring(jget(&body, &["message"]))).unwrap_or_else(|| {
        let raw = text::trim(&raw);
        if raw.is_empty() { format!("HTTP {}", response.status) } else { raw.to_owned() }
    });
    Failure { message, body }
}

fn failure_from(message: String, error: Option<&Value>) -> Error {
    let kind = jstr(jget(error, &["type"])).unwrap_or_default();
    if kind == "exceed_context_size_error" || re!(r"(?i)context (size|length|window)").test(&message) {
        return ContextOverflow::new(message, jint(jget(error, &["n_prompt_tokens"])), jint(jget(error, &["n_ctx"]))).into();
    }
    AgentError::new(AgentErrorCode::Rejected, t!("The local model server answered with an error: {message}", message = message))
}

fn call_id(index: i64) -> String {
    format!("call-{}-{index}", &uuid::Uuid::new_v4().to_string()[..8])
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Clone)]
pub struct ModelEndpoint {
    pub base_url: String,
    fetcher: Fetch,
}

impl ModelEndpoint {
    pub fn new(url: Option<&str>, fetcher: Option<Fetch>) -> Self {
        ModelEndpoint { base_url: normalize_base_url(url), fetcher: fetcher.unwrap_or_else(default_fetch) }
    }

    pub fn origin(&self) -> String {
        re!(r"/v[0-9]+$").replace(&self.base_url, "").into_owned()
    }

    pub async fn models(&self) -> Result<Vec<String>> {
        self.models_within(3_000).await
    }

    async fn models_within(&self, timeout_ms: u64) -> Result<Vec<String>> {
        let response = (self.fetcher)(FetchRequest::get(format!("{}/models", self.base_url)).timeout(timeout_ms)).await?;
        if !response.ok() {
            return Err(AgentError::new(AgentErrorCode::Rejected, error_text(&response).await.message));
        }
        let body = parse_json(&response.text().await?);
        let entries = jarr(jget(&body, &["data"])).into_iter().flatten();
        Ok(entries.filter_map(|entry| jstring(jget(entry, &["id"]))).filter(|id| !id.is_empty()).collect())
    }

    pub async fn reachable(&self, timeout_ms: Option<u64>) -> bool {
        self.models_within(timeout_ms.unwrap_or(1_500)).await.is_ok()
    }

    pub async fn facts(&self) -> ServerFacts {
        self.read_facts().await.unwrap_or_default()
    }

    async fn read_facts(&self) -> Result<ServerFacts> {
        let response = (self.fetcher)(FetchRequest::get(format!("{}/props", self.origin())).timeout(3_000)).await?;
        if !response.ok() {
            return Ok(ServerFacts::default());
        }
        let body = parse_json(&response.text().await?);
        let context_size = jint(jget(&body, &["default_generation_settings", "n_ctx"])).or_else(|| jint(jget(&body, &["n_ctx"])));
        Ok(ServerFacts { context_size: context_size.filter(|size| *size > 0), build: jstring(jget(&body, &["build_info"])).filter(|build| !build.is_empty()) })
    }

    pub async fn chat(&self, request: &ChatRequest, on_delta: &dyn Fn(ChatDelta), signal: Option<&AbortSignal>) -> Result<ChatOutcome> {
        let mut body = value!({
            "model": request.model,
            "messages": request.messages,
            "stream": true,
            "stream_options": { "include_usage": true },
            "chat_template_kwargs": { "enable_thinking": request.thinking },
        });
        if !request.tools.is_empty() {
            body["tools"] = json::to_value(&request.tools);
        }
        let mut post = FetchRequest::post(format!("{}/chat/completions", self.base_url)).header("accept", "text/event-stream").json(&body);
        if let Some(signal) = signal {
            post = post.signal(signal.clone());
        }
        let response = match (self.fetcher)(post).await {
            Ok(response) => response,
            Err(error) if signal.is_some_and(AbortSignal::aborted) => return Err(error),
            Err(_) => return Err(AgentError::closed(t!("Couldn't reach the local model server at {url}.", url = &self.base_url))),
        };
        if !response.ok() {
            let Failure { message, body } = error_text(&response).await;
            return Err(failure_from(message, jget(&body, &["error"])));
        }
        if matches!(response.status, 204 | 205) {
            return Err(AgentError::new(AgentErrorCode::Rejected, t!("The local model server sent an empty answer.")));
        }
        let mut reader =
            ChatReader { on_delta, calls: BTreeMap::new(), text: String::new(), reasoning: String::new(), finish_reason: String::new(), usage: None };
        reader.read(response.stream()?).await?;
        Ok(reader.outcome())
    }
}

struct ChatReader<'a> {
    on_delta: &'a dyn Fn(ChatDelta),
    calls: BTreeMap<i64, PartialCall>,
    text: String,
    reasoning: String,
    finish_reason: String,
    usage: Option<ChatUsage>,
}

fn data_of(line: &str) -> Option<&str> {
    text::trim(line).strip_prefix("data:").map(text::trim)
}

impl ChatReader<'_> {
    async fn read(&mut self, mut stream: BodyStream) -> Result<()> {
        let mut lines = LineBuffer::new();
        while let Some(chunk) = stream.next().await {
            let mut done = false;
            for line in lines.push(&chunk?) {
                if let Some(data) = data_of(&line) {
                    done |= self.take(data)?;
                }
            }
            if done {
                return Ok(());
            }
        }
        if let Some(data) = data_of(&lines.rest()) {
            self.take(data)?;
        }
        Ok(())
    }

    fn take(&mut self, data: &str) -> Result<bool> {
        if data == "[DONE]" {
            return Ok(true);
        }
        let chunk = parse_json(data);
        if let Some(failure) = jget(&chunk, &["error"]).filter(|failure| !failure.is_null()) {
            let message = jstring(jget(failure, &["message"])).unwrap_or_else(|| json::stringify(failure));
            return Err(failure_from(message, Some(failure)));
        }
        if let Some(counted) = jobj(jget(&chunk, &["usage"])) {
            self.usage = Some(ChatUsage {
                prompt: jint(counted.get("prompt_tokens")).unwrap_or(0),
                completion: jint(counted.get("completion_tokens")).unwrap_or(0),
                cached: jint(jget(counted.get("prompt_tokens_details"), &["cached_tokens"])),
            });
        }
        for choice in jarr(jget(&chunk, &["choices"])).into_iter().flatten() {
            let delta = jget(choice, &["delta"]);
            if let Some(thought) = jstr(jget(delta, &["reasoning_content"])).or_else(|| jstr(jget(delta, &["reasoning"]))).filter(|text| !text.is_empty()) {
                self.reasoning.push_str(thought);
                (self.on_delta)(ChatDelta::Reasoning { text: thought.to_owned() });
            }
            if let Some(content) = jstr(jget(delta, &["content"])).filter(|text| !text.is_empty()) {
                self.text.push_str(content);
                (self.on_delta)(ChatDelta::Text { text: content.to_owned() });
            }
            for call in jarr(jget(delta, &["tool_calls"])).into_iter().flatten() {
                self.take_call(call);
            }
            if let Some(finish) = jstr(jget(choice, &["finish_reason"])).filter(|text| !text.is_empty()) {
                self.finish_reason = finish.to_owned();
            }
        }
        Ok(false)
    }

    fn take_call(&mut self, call: &Value) {
        let index = jint(jget(call, &["index"])).unwrap_or_else(|| self.calls.last_key_value().map_or(0, |(last, _)| last + 1));
        let partial = self.calls.entry(index).or_default();
        if let Some(id) = jstr(jget(call, &["id"]))
            && partial.id.is_empty()
        {
            partial.id = id.to_owned();
        }
        if let Some(name) = jstr(jget(call, &["function", "name"])).filter(|name| !name.is_empty())
            && partial.name.is_empty()
        {
            partial.name = name.to_owned();
            if partial.id.is_empty() {
                partial.id = call_id(index);
            }
            (self.on_delta)(ChatDelta::ToolCall { id: partial.id.clone(), name: name.to_owned() });
        }
        partial.arguments.push_str(jstr(jget(call, &["function", "arguments"])).unwrap_or_default());
    }

    fn outcome(self) -> ChatOutcome {
        let tool_calls: Vec<ChatToolCall> = self
            .calls
            .into_values()
            .filter(|call| !call.name.is_empty())
            .map(|call| ChatToolCall::new(call.id, call.name, if call.arguments.is_empty() { "{}".to_owned() } else { call.arguments }))
            .collect();
        let finish_reason = match self.finish_reason {
            reason if !reason.is_empty() => reason,
            _ if tool_calls.is_empty() => "stop".to_owned(),
            _ => "tool_calls".to_owned(),
        };
        ChatOutcome { text: self.text, reasoning: self.reasoning, tool_calls, finish_reason, usage: self.usage }
    }
}
