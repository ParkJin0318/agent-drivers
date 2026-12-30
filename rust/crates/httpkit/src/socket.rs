use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use http::{HeaderMap, HeaderValue, Method, header};
use hyper_util::rt::TokioIo;
use jskit::rt::{self, Deferred};
use jskit::{Error, Result, bail, err};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WireError, Message as Wire};
use url::Url;

use crate::request::Request;
use crate::response::Response;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Bytes),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendStatus {
    Sent,
    /// The peer reads slowly and the queue is over its limit: the message is gone. `drain` tells when to send again.
    Dropped,
}

/// The callbacks of one socket. A callback may call back into the socket.
pub trait SocketHandler {
    fn open(&self, _socket: &Rc<WebSocket>) {}
    fn message(&self, _socket: &Rc<WebSocket>, _message: Message) {}
    fn drain(&self, _socket: &Rc<WebSocket>) {}
    fn close(&self, _socket: &Rc<WebSocket>, _code: u16, _reason: &str) {}
}

#[derive(Clone, Debug)]
pub struct SocketOptions {
    pub backpressure_limit: usize,
    pub max_message: usize,
    pub idle_timeout_ms: u64,
    pub headers: HeaderMap,
}

impl Default for SocketOptions {
    fn default() -> Self {
        SocketOptions { backpressure_limit: 16 * 1024 * 1024, max_message: 16 * 1024 * 1024, idle_timeout_ms: 120_000, headers: HeaderMap::new() }
    }
}

enum Out {
    Message(Wire, usize),
    Ping,
    Close(u16, String),
}

/// Sixteen bytes in base64.
const KEY_LENGTH: usize = 24;

/// How long a peer may take to answer a goodbye.
pub(crate) const GOODBYE_MS: u64 = 1_000;

pub struct WebSocket {
    id: u64,
    queue: RefCell<VecDeque<Out>>,
    buffered: Cell<usize>,
    pressured: Cell<bool>,
    limit: usize,
    closing: Cell<bool>,
    closed: Cell<bool>,
    cut: Deferred<()>,
    wake: Notify,
}

thread_local!(static NEXT: Cell<u64> = const { Cell::new(1) });

impl WebSocket {
    fn new(limit: usize) -> Rc<Self> {
        Rc::new(WebSocket {
            id: NEXT.replace(NEXT.get() + 1),
            queue: RefCell::default(),
            buffered: Cell::new(0),
            pressured: Cell::new(false),
            limit,
            closing: Cell::new(false),
            closed: Cell::new(false),
            cut: Deferred::new(),
            wake: Notify::new(),
        })
    }

    /// Unique in the process, for keeping sockets in a map.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_open(&self) -> bool {
        !self.closing.get() && !self.closed.get()
    }

    /// Bytes not yet handed to the network.
    pub fn buffered(&self) -> usize {
        if self.buffered.get() > 0 {
            self.pressured.set(true);
        }
        self.buffered.get()
    }

    pub fn send_text(&self, text: impl Into<String>) -> SendStatus {
        let text = text.into();
        let size = text.len();
        self.push(Wire::Text(text.into()), size)
    }

    pub fn send(&self, data: impl Into<Bytes>) -> SendStatus {
        let data = data.into();
        let size = data.len();
        self.push(Wire::Binary(data), size)
    }

    fn push(&self, message: Wire, size: usize) -> SendStatus {
        if !self.is_open() {
            return SendStatus::Dropped;
        }
        if self.buffered.get() > self.limit {
            self.pressured.set(true);
            return SendStatus::Dropped;
        }
        if self.buffered.get() > 0 {
            self.pressured.set(true);
        }
        self.buffered.set(self.buffered.get() + size);
        self.queue.borrow_mut().push_back(Out::Message(message, size));
        self.wake.notify_one();
        SendStatus::Sent
    }

    /// Say goodbye after what is queued. The reason is cut to the 123 bytes a close frame holds.
    pub fn close(&self, code: u16, reason: &str) {
        if self.closing.replace(true) {
            return;
        }
        let mut end = reason.len().min(123);
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        self.queue.borrow_mut().push_back(Out::Close(code, reason[..end].to_owned()));
        self.wake.notify_one();
    }

    /// Drop the connection without a goodbye.
    pub fn terminate(&self) {
        self.closing.set(true);
        self.cut.resolve(());
    }
}

struct Guarded(Rc<dyn SocketHandler>);

impl SocketHandler for Guarded {
    fn open(&self, socket: &Rc<WebSocket>) {
        let _ = rt::attempt(|| self.0.open(socket));
    }

    fn message(&self, socket: &Rc<WebSocket>, message: Message) {
        let _ = rt::attempt(|| self.0.message(socket, message));
    }

    fn drain(&self, socket: &Rc<WebSocket>) {
        let _ = rt::attempt(|| self.0.drain(socket));
    }

    fn close(&self, socket: &Rc<WebSocket>, code: u16, reason: &str) {
        let _ = rt::attempt(|| self.0.close(socket, code, reason));
    }
}

struct Ending {
    socket: Rc<WebSocket>,
    handler: Rc<dyn SocketHandler>,
}

impl Ending {
    fn close(&self, code: u16, reason: &str) {
        self.socket.closing.set(true);
        if !self.socket.closed.replace(true) {
            self.socket.queue.take();
            self.socket.buffered.set(0);
            self.handler.close(&self.socket, code, reason);
        }
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.close(1006, "");
    }
}

enum End {
    Said(u16, String),
    Heard(u16, String),
    Refused(u16, &'static str),
    Cut(&'static str),
}

fn refusal(error: &WireError) -> End {
    match error {
        WireError::Capacity(_) => End::Refused(1009, "Received too big message"),
        WireError::Utf8(_) => End::Refused(1007, "Received invalid UTF-8"),
        WireError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => End::Cut(""),
        WireError::Protocol(ProtocolError::UnmaskedFrameFromClient) => End::Refused(1002, "Received an incorrectly masked frame"),
        WireError::Protocol(_) => End::Refused(1002, "Received invalid WebSocket frame"),
        _ => End::Cut(""),
    }
}

fn goodbye(code: u16, reason: String) -> Wire {
    Wire::Close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.into() }))
}

async fn first<T>(left: impl Future<Output = T>, right: impl Future<Output = T>) -> T {
    futures::future::select(std::pin::pin!(left), std::pin::pin!(right)).await.factor_first().0
}

async fn drive<S: AsyncRead + AsyncWrite + Unpin>(stream: WebSocketStream<S>, socket: Rc<WebSocket>, handler: Rc<dyn SocketHandler>, idle_ms: u64, role: Role) {
    let ending = Ending { socket: socket.clone(), handler: handler.clone() };
    let (mut sink, mut source) = stream.split();
    let heard = Cell::new(Instant::now());
    let end = {
        let writer = async {
            loop {
                let next = socket.queue.borrow_mut().pop_front();
                match next {
                    Some(Out::Message(message, size)) => {
                        let sent = sink.send(message).await;
                        socket.buffered.set(socket.buffered.get().saturating_sub(size));
                        if sent.is_err() {
                            return End::Cut("");
                        }
                        if socket.queue.borrow().is_empty() && socket.pressured.replace(false) && socket.is_open() {
                            handler.drain(&socket);
                        }
                    }
                    Some(Out::Ping) => {
                        if sink.send(Wire::Ping(Bytes::new())).await.is_err() {
                            return End::Cut("");
                        }
                    }
                    Some(Out::Close(code, reason)) => {
                        let _ = sink.send(goodbye(code, reason.clone())).await;
                        if role == Role::Server {
                            return End::Said(code, reason);
                        }
                        rt::sleep(GOODBYE_MS).await;
                        return End::Cut("");
                    }
                    None => socket.wake.notified().await,
                }
            }
        };
        let reader = async {
            while let Some(message) = source.next().await {
                heard.set(Instant::now());
                let message = match message {
                    Ok(Wire::Text(text)) => Message::Text(text.as_str().to_owned()),
                    Ok(Wire::Binary(data)) => Message::Binary(data),
                    Ok(Wire::Close(frame)) => {
                        return frame.map_or(End::Heard(1005, String::new()), |frame| End::Heard(frame.code.into(), frame.reason.as_str().to_owned()));
                    }
                    Ok(_) => continue,
                    Err(error) => return refusal(&error),
                };
                if socket.is_open() {
                    handler.message(&socket, message);
                }
            }
            End::Cut("")
        };
        let watch = async {
            if idle_ms == 0 {
                std::future::pending::<()>().await;
            }
            loop {
                rt::sleep((idle_ms / 4).max(1)).await;
                let quiet = heard.get().elapsed().as_millis() as u64;
                if quiet >= idle_ms {
                    return End::Cut("WebSocket timed out from inactivity");
                }
                if quiet >= idle_ms / 2 && socket.queue.borrow().is_empty() {
                    socket.queue.borrow_mut().push_back(Out::Ping);
                    socket.wake.notify_one();
                }
            }
        };
        let cut = async {
            socket.cut.wait().await;
            End::Cut("")
        };
        first(first(writer, reader), first(watch, cut)).await
    };
    match end {
        End::Said(code, reason) => ending.close(code, &reason),
        End::Heard(code, reason) => ending.close(code, &reason),
        End::Cut(reason) => return ending.close(1006, reason),
        End::Refused(code, reason) => {
            let _ = rt::within(GOODBYE_MS, sink.send(goodbye(code, reason.to_owned()))).await;
            ending.close(1006, reason);
        }
    }
    rt::within(GOODBYE_MS, async { while let Some(Ok(_)) = source.next().await {} }).await;
}

fn config(options: &SocketOptions) -> WebSocketConfig {
    WebSocketConfig::default().max_message_size(Some(options.max_message)).max_frame_size(Some(options.max_message))
}

impl Request {
    pub fn wants_upgrade(&self) -> bool {
        self.method == Method::GET
            && self.header("upgrade").is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
            && self.header("sec-websocket-key").is_some_and(|key| key.len() == KEY_LENGTH)
    }

    /// Turn the request into a WebSocket and give back its `101` answer; `None` when it does not ask for one. An unknown protocol version is answered with `426`.
    pub fn upgrade(&self, handler: Rc<dyn SocketHandler>, options: SocketOptions) -> Option<Response> {
        if !self.wants_upgrade() {
            return None;
        }
        if self.header("sec-websocket-version") != Some("13") {
            return Some(Response::empty(426).with(header::SEC_WEBSOCKET_VERSION, "13").with(header::CONNECTION, "close"));
        }
        let upgrade = self.upgrade.borrow_mut().take()?;
        let accept = derive_accept_key(self.headers.get("sec-websocket-key")?.as_bytes());
        let mut response =
            Response::empty(101).with(header::UPGRADE, "websocket").with(header::CONNECTION, "Upgrade").with(header::SEC_WEBSOCKET_ACCEPT, &accept);
        if let Some(protocol) = self.header("sec-websocket-protocol").and_then(|all| all.split(',').next()) {
            response.set(header::SEC_WEBSOCKET_PROTOCOL, protocol.trim());
        }
        response.headers.extend(options.headers.clone());
        let socket = WebSocket::new(options.backpressure_limit);
        self.connections.add_socket(&socket);
        let handler = Rc::new(Guarded(handler));
        rt::spawn(async move {
            let Ok(upgraded) = upgrade.await else { return };
            let stream = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config(&options))).await;
            handler.open(&socket);
            drive(stream, socket, handler, options.idle_timeout_ms, Role::Server).await;
        });
        Some(response)
    }
}

fn unopened(url: &str, cause: &str) -> Error {
    err!("WebSocket connection to '{url}' failed: {cause}")
}

/// Resolves once the socket is open. The handler's `open` runs before it returns.
pub async fn connect_socket(url: &str, handler: Rc<dyn SocketHandler>, options: SocketOptions) -> Result<Rc<WebSocket>> {
    let target = Url::parse(url)?;
    if target.scheme() != "ws" {
        bail!("Unsupported WebSocket address: {url}");
    }
    let host = target.host_str().ok_or_else(|| err!("Unsupported WebSocket address: {url}"))?;
    let stream = tokio::net::TcpStream::connect((host.trim_matches(['[', ']']), target.port_or_known_default().unwrap_or(80)))
        .await
        .map_err(|_| unopened(url, "Failed to connect"))?;
    stream.set_nodelay(true)?;
    let mut request = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(url)?;
    for (name, value) in &options.headers {
        request.headers_mut().insert(name.clone(), HeaderValue::from_bytes(value.as_bytes())?);
    }
    let (stream, _) = tokio_tungstenite::client_async_with_config(request, stream, Some(config(&options))).await.map_err(|error| match error {
        WireError::Http(response) => unopened(url, &format!("Expected 101 status code: {}", response.status().as_u16())),
        error => unopened(url, &error.to_string()),
    })?;
    let socket = WebSocket::new(options.backpressure_limit);
    let handler = Rc::new(Guarded(handler));
    handler.open(&socket);
    rt::spawn(drive(stream, socket.clone(), handler, options.idle_timeout_ms, Role::Client));
    Ok(socket)
}
