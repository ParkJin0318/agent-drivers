use std::cell::Cell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use agent_core::{AgentError, AgentErrorCode};
use agent_protocol::{JsonObject, jget, jstr, jstring, parse_json, t};
use futures::StreamExt;
use futures::stream::LocalBoxStream;
use httpkit::{BodyStream, FetchRequest, fetch};
use jskit::json::stringify;
use jskit::regex::RegexExt;
use jskit::rt::{self, AbortSignal, LocalFuture};
use jskit::time::now_ms;
use jskit::{Error, Result, re, text};
use serde_json::Value;

use crate::connection::AgyServer;
use crate::flow::FlowServer;

const SERVICE: &str = "exa.language_server_pb.LanguageServerService";
const LOG_PREFIX: &str = "acp-server-";

pub const AGY_CSRF_ENV: &str = "ANTIGRAVITY_SERVER_CSRF_TOKEN";

pub struct AgyLanguageServerInit {
    pub csrf: String,
    pub home: String,
    pub pid: Rc<dyn Fn() -> Option<u32>>,
    pub data_root: Option<String>,
}

struct Inner {
    init: AgyLanguageServerInit,
    port: Cell<Option<u32>>,
}

#[derive(Clone)]
pub struct AgyLanguageServer(Rc<Inner>);

impl AgyLanguageServer {
    pub fn new(init: AgyLanguageServerInit) -> Self {
        AgyLanguageServer(Rc::new(Inner { init, port: Cell::new(None) }))
    }

    fn log_file(&self) -> Option<PathBuf> {
        let init = &self.0.init;
        let suffix = format!("-{}.log", (init.pid)()?);
        let root = init.data_root.as_ref().map_or_else(|| Path::new(&init.home).join(".gemini").join("antigravity-cli"), PathBuf::from);
        let directory = root.join("log");
        fs::read_dir(&directory)
            .ok()?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .find(|name| name.starts_with(LOG_PREFIX) && name.ends_with(&suffix))
            .map(|name| directory.join(name))
    }

    fn read_port(&self) -> Option<u32> {
        let bytes = fs::read(self.log_file()?).ok()?;
        let log = String::from_utf8_lossy(&bytes);
        re!(r"(?m)listening on random port at ([0-9]+) for HTTP\s*$").group(text::slice(&log, 0, 64 * 1024), 1)?.parse().ok()
    }

    async fn wait_available(&self, timeout_ms: u64) -> bool {
        if self.0.port.get().is_some() {
            return true;
        }
        let deadline = now_ms() + timeout_ms as i64;
        loop {
            self.0.port.set(self.read_port());
            if self.0.port.get().is_some() {
                return true;
            }
            if (self.0.init.pid)().is_none() || now_ms() >= deadline {
                return false;
            }
            rt::sleep(100).await;
        }
    }

    async fn url(&self, method: &str) -> Result<String> {
        match self.0.port.get() {
            Some(port) => Ok(port),
            None if self.wait_available(0).await => Ok(self.0.port.get().unwrap_or_default()),
            None => Err(AgentError::unsupported(t!("Couldn't connect to the agy server."))),
        }
        .map(|port| format!("http://127.0.0.1:{port}/{SERVICE}/{method}"))
    }

    fn post(&self, url: &str, content_type: &str) -> FetchRequest {
        FetchRequest::post(url).header("content-type", content_type).header("connect-protocol-version", "1").header("x-codeium-csrf-token", &self.0.init.csrf)
    }

    async fn unary(&self, method: &str, body: &Value, timeout_ms: u64) -> Result<Value> {
        let url = self.url(method).await?;
        let response = fetch(self.post(&url, "application/json").body(stringify(body)).timeout(timeout_ms)).await?;
        let ok = response.ok();
        let text = response.text().await?;
        let parsed = if text.is_empty() { Value::Object(JsonObject::new()) } else { parse_json(&text).unwrap_or_else(|| Value::String(text.clone())) };
        if !ok {
            let message = jstring(jget(&parsed, &["message"])).unwrap_or(text);
            let message = re!(r"\s*\(error ID: [0-9a-f]+\)\s*$").replace(&message, "");
            let message = re!(r"^[a-z_]+: ").replace(&message, "");
            return Err(AgentError::new(AgentErrorCode::Rejected, message.as_ref()));
        }
        Ok(parsed)
    }

    async fn open(&self, method: &str, body: &Value, signal: &AbortSignal) -> Result<Option<BodyStream>> {
        let url = self.url(method).await?;
        let json = stringify(body);
        let mut envelope = Vec::with_capacity(ENVELOPE_HEAD + json.len());
        envelope.push(0);
        envelope.extend_from_slice(&(json.len() as u32).to_be_bytes());
        envelope.extend_from_slice(json.as_bytes());
        let response = match fetch(self.post(&url, "application/connect+json").body(envelope).signal(signal.clone())).await {
            Ok(response) => response,
            Err(_) if signal.aborted() => return Ok(None),
            Err(error) => return Err(error),
        };
        if !response.ok() {
            let message = t!("The agy server rejected {method} ({status}).", method = method, status = response.status);
            return Err(AgentError::new(AgentErrorCode::Rejected, message));
        }
        response.stream().map(Some)
    }
}

impl FlowServer for AgyLanguageServer {
    fn call(&self, method: &str, body: Value, timeout_ms: Option<u64>) -> LocalFuture<Result<Value>> {
        let (server, method) = (self.clone(), method.to_owned());
        rt::boxed(async move { server.unary(&method, &body, timeout_ms.unwrap_or(30_000)).await })
    }

    fn stream(&self, method: &str, body: Value, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>> {
        let (server, method, opening) = (self.clone(), method.to_owned(), signal.clone());
        futures::stream::once(async move { server.open(&method, &body, &opening).await })
            .flat_map(move |opened| match opened {
                Ok(Some(body)) => messages(body, signal.clone()),
                Ok(None) => futures::stream::empty().boxed_local(),
                Err(error) => futures::stream::iter([Err(error)]).boxed_local(),
            })
            .boxed_local()
    }
}

impl AgyServer for AgyLanguageServer {
    fn available(&self, timeout_ms: Option<u64>) -> LocalFuture<bool> {
        let server = self.clone();
        rt::boxed(async move { server.wait_available(timeout_ms.unwrap_or(3_000)).await })
    }
}

struct Reading {
    body: BodyStream,
    signal: AbortSignal,
    reader: EnvelopeReader,
    frames: VecDeque<Envelope>,
    done: bool,
}

fn messages(body: BodyStream, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>> {
    let reading = Reading { body, signal, reader: EnvelopeReader::default(), frames: VecDeque::new(), done: false };
    futures::stream::unfold(reading, |mut reading| async move {
        let failed = |mut reading: Reading, error: Error| {
            reading.done = true;
            (!reading.signal.aborted()).then_some((Err(error), reading))
        };
        loop {
            if reading.done {
                return None;
            }
            match reading.frames.pop_front() {
                Some(frame) if !frame.end => return Some((Ok(frame.message), reading)),
                Some(frame) => {
                    let error = jget(&frame.message, &["error"]).filter(|error| !error.is_null())?;
                    let text = jstr(jget(error, &["message"])).map_or_else(|| stringify(error), str::to_owned);
                    return failed(reading, AgentError::new(AgentErrorCode::Rejected, text));
                }
                None => match reading.body.next().await? {
                    Ok(chunk) => {
                        let frames = reading.reader.push(&chunk);
                        reading.frames.extend(frames);
                    }
                    Err(error) => return failed(reading, error),
                },
            }
        }
    })
    .boxed_local()
}

const ENVELOPE_HEAD: usize = 5;
const END_STREAM: u8 = 0x02;

#[derive(Clone, Debug, PartialEq)]
pub struct Envelope {
    pub end: bool,
    pub message: Value,
}

#[derive(Default)]
pub struct EnvelopeReader {
    buffered: Vec<u8>,
}

impl EnvelopeReader {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Envelope> {
        self.buffered.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut at = 0;
        while let Some((flags, length)) = head(&self.buffered[at..])
            && let Some(body) = self.buffered.get(at + ENVELOPE_HEAD..at + ENVELOPE_HEAD + length)
        {
            let text = String::from_utf8_lossy(body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body));
            let message = parse_json(&text).unwrap_or_else(|| Value::Object(JsonObject::new()));
            frames.push(Envelope { end: flags & END_STREAM != 0, message });
            at += ENVELOPE_HEAD + length;
        }
        self.buffered.drain(..at);
        frames
    }
}

fn head(bytes: &[u8]) -> Option<(u8, usize)> {
    let [flags, length @ ..] = bytes.first_chunk::<ENVELOPE_HEAD>()?;
    Some((*flags, u32::from_be_bytes(*length) as usize))
}
