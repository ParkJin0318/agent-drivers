#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use httpkit::{BodySender, Fetch, FetchRequest, FetchResponse, Request, Response, Url, body_channel};
use jskit::rt::{self, Deferred, DomError, LocalFuture, boxed};
use jskit::{Result, json, text};
use serde::Deserialize;
use serde_json::{Value, json as value};

#[derive(Clone, Debug, Default, Deserialize)]
pub struct FakeCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

pub fn call(id: &str, name: &str, args: Value) -> FakeCall {
    FakeCall { id: id.to_owned(), name: name.to_owned(), args }
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct FakeUsage {
    pub prompt: i64,
    pub completion: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct FakeError {
    pub status: u16,
    pub body: Value,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct FakeTurn {
    pub reasoning: Option<String>,
    pub text: Option<String>,
    pub calls: Vec<FakeCall>,
    pub finish: Option<String>,
    pub usage: Option<FakeUsage>,
    pub error: Option<FakeError>,
    #[serde(skip)]
    pub hold: Option<Deferred<()>>,
}

impl FakeTurn {
    pub fn text(text: &str) -> Self {
        FakeTurn { text: Some(text.to_owned()), ..Default::default() }
    }

    pub fn calls(calls: Vec<FakeCall>) -> Self {
        FakeTurn { calls, ..Default::default() }
    }
}

type RouteHandler = Rc<dyn Fn(Request) -> LocalFuture<Response>>;

pub struct FakeOpenAI {
    pub base: String,
    pub requests: RefCell<Vec<Value>>,
    pub turns: RefCell<VecDeque<FakeTurn>>,
    pub models: RefCell<Vec<String>>,
    pub context_size: Cell<i64>,
    pub build: RefCell<String>,
    routes: RefCell<Vec<(String, RouteHandler)>>,
}

fn event(data: &Value) -> String {
    format!("data: {}\n\n", json::stringify(data))
}

fn chunk(delta: Value, finish: Option<&str>) -> String {
    event(&value!({ "object": "chat.completion.chunk", "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] }))
}

fn halves(whole: Option<&str>) -> Vec<String> {
    let whole = whole.unwrap_or_default();
    let middle = (text::len(whole) as i64 + 1) / 2;
    [text::slice(whole, 0, middle), text::slice_from(whole, middle)].into_iter().map(|part| part.to_string()).filter(|part| !part.is_empty()).collect()
}

async fn play(sender: BodySender, turn: FakeTurn) {
    sender.send(chunk(value!({ "role": "assistant", "content": null }), None));
    for part in halves(turn.reasoning.as_deref()) {
        sender.send(chunk(value!({ "reasoning_content": part }), None));
    }
    let mut parts = halves(turn.text.as_deref()).into_iter();
    if let Some(part) = parts.next() {
        sender.send(chunk(value!({ "content": part }), None));
    }
    if let Some(hold) = &turn.hold {
        hold.wait().await;
    }
    for part in parts {
        sender.send(chunk(value!({ "content": part }), None));
    }
    for (index, call) in turn.calls.iter().enumerate() {
        let args = call.args.as_str().map_or_else(|| json::stringify(&call.args), str::to_owned);
        let (head, tail) = (text::slice(&args, 0, 3).to_string(), text::slice_from(&args, 3).to_string());
        sender.send(chunk(
            value!({ "tool_calls": [{ "index": index, "id": call.id, "type": "function", "function": { "name": call.name, "arguments": head } }] }),
            None,
        ));
        if !tail.is_empty() {
            sender.send(chunk(value!({ "tool_calls": [{ "index": index, "function": { "arguments": tail } }] }), None));
        }
    }
    let finish = turn.finish.as_deref().unwrap_or(if turn.calls.is_empty() { "stop" } else { "tool_calls" });
    sender.send(chunk(value!({}), Some(finish)));
    let usage = turn.usage.unwrap_or(FakeUsage { prompt: 100, completion: 10 });
    sender.send(event(&value!({
        "choices": [],
        "usage": { "prompt_tokens": usage.prompt, "completion_tokens": usage.completion, "total_tokens": usage.prompt + usage.completion },
    })));
    sender.send("data: [DONE]\n\n");
    sender.close();
}

impl FakeOpenAI {
    pub fn new() -> Rc<Self> {
        Rc::new(FakeOpenAI {
            base: "http://fake-llm.invalid/v1".to_owned(),
            requests: RefCell::default(),
            turns: RefCell::default(),
            models: RefCell::new(vec!["/models/Fake-7B-Q4-00001-of-00002.gguf".to_owned()]),
            context_size: Cell::new(32_768),
            build: RefCell::new("b13145-test".to_owned()),
            routes: RefCell::default(),
        })
    }

    pub fn script(&self, turns: Vec<FakeTurn>) {
        *self.turns.borrow_mut() = turns.into();
    }

    pub fn route<Done: Future<Output = Response> + 'static>(&self, prefix: &str, handle: impl Fn(Request) -> Done + 'static) {
        self.routes.borrow_mut().push((prefix.to_owned(), Rc::new(move |request| boxed(handle(request)))));
    }

    pub fn fetcher(self: &Rc<Self>) -> Fetch {
        let fake = self.clone();
        Rc::new(move |request| boxed(fake.clone().handle(request)))
    }

    pub fn request(&self, index: usize) -> Value {
        self.requests.borrow()[index].clone()
    }

    pub fn last_messages(&self) -> Vec<Value> {
        self.requests.borrow().last().and_then(|request| request["messages"].as_array().cloned()).unwrap_or_default()
    }

    async fn handle(self: Rc<Self>, request: FetchRequest) -> Result<FetchResponse> {
        let route = self.routes.borrow().iter().find(|(prefix, _)| request.url.starts_with(prefix)).map(|(_, handle)| handle.clone());
        if let Some(handle) = route {
            let answer = handle(Request::new(request.method, &request.url, request.headers, request.body.unwrap_or_default())?).await;
            return Ok(FetchResponse::new(answer.status, answer.headers.clone(), request.url, answer.into_stream()));
        }
        match Url::parse(&request.url)?.path() {
            "/v1/models" => {
                let data: Vec<Value> = self.models.borrow().iter().map(|id| value!({ "id": id, "object": "model" })).collect();
                return Ok(FetchResponse::of_json(200, &value!({ "object": "list", "data": data })));
            }
            "/props" => {
                let props = value!({ "default_generation_settings": { "n_ctx": self.context_size.get() }, "build_info": *self.build.borrow() });
                return Ok(FetchResponse::of_json(200, &props));
            }
            "/v1/chat/completions" => {}
            _ => return Ok(FetchResponse::of(404, "not found")),
        }
        self.requests.borrow_mut().push(serde_json::from_slice(&request.body.unwrap_or_default())?);
        let turn = self.turns.borrow_mut().pop_front().unwrap_or_else(|| FakeTurn::text("(대본 없음)"));
        if let Some(error) = &turn.error {
            return Ok(FetchResponse::of_json(error.status, &error.body));
        }
        let (sender, stream) = body_channel();
        let headers = Response::empty(200).with("content-type", "text/event-stream").headers.clone();
        let aborted = || DomError::aborted("The operation was aborted.");
        match &request.signal {
            Some(signal) if signal.aborted() => sender.fail(aborted()),
            signal => {
                if let Some(signal) = signal {
                    let sender = sender.clone();
                    signal.on_abort(move || sender.fail(aborted()));
                }
                rt::spawn(play(sender, turn));
            }
        }
        Ok(FetchResponse::new(200, headers, request.url, stream))
    }
}
