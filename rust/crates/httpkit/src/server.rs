use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::task::Poll;

use http::{HeaderValue, Method, StatusCode, Version, header};
use hyper::body::{Body as _, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use jskit::rt::{self, AbortController, LocalFuture, Task, boxed};
use jskit::{Result, err};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use url::Url;

use crate::request::{Body, MAX_BODY, Request};
use crate::response::{Hangup, Response, ResponseBody, WireBody};
use crate::socket::{GOODBYE_MS, WebSocket};

pub type Handler = Rc<dyn Fn(Request) -> LocalFuture<Response>>;

pub fn handler<Done: Future<Output = Response> + 'static>(serve: impl Fn(Request) -> Done + 'static) -> Handler {
    Rc::new(move |request| boxed(serve(request)))
}

#[derive(Clone, Debug)]
pub enum Address {
    Tcp { host: String, port: u16 },
    Unix(PathBuf),
}

impl Address {
    pub fn loopback(port: u16) -> Self {
        Address::Tcp { host: "127.0.0.1".to_owned(), port }
    }
}

pub struct Server {
    port: u16,
    path: Option<PathBuf>,
    listener: Rc<RefCell<Option<Listener>>>,
    accepting: Task,
    connections: Rc<Connections>,
}

#[derive(Default)]
pub(crate) struct Connections {
    tasks: RefCell<Vec<Task>>,
    sockets: RefCell<Vec<Weak<WebSocket>>>,
}

impl Connections {
    fn add(&self, task: Task) {
        let mut tasks = self.tasks.borrow_mut();
        tasks.retain(|task| !task.finished());
        tasks.push(task);
    }

    pub(crate) fn add_socket(&self, socket: &Rc<WebSocket>) {
        let mut sockets = self.sockets.borrow_mut();
        sockets.retain(|socket| socket.strong_count() > 0);
        sockets.push(Rc::downgrade(socket));
    }

    fn cut(&self) {
        for socket in self.sockets.take().iter().filter_map(Weak::upgrade) {
            socket.close(1001, "Server closed");
            rt::set_timeout(GOODBYE_MS, move || socket.terminate());
        }
        for task in self.tasks.take() {
            task.cancel();
        }
    }
}

impl Server {
    /// Zero on a Unix socket.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop listening. `force` also cuts open requests and sockets.
    pub fn stop(&self, force: bool) {
        if self.accepting.finished() {
            return;
        }
        self.accepting.cancel();
        self.listener.take();
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
        if force {
            self.connections.cut();
        }
    }
}

enum Listener {
    Tcp(TcpListener),
    Unix(UnixListener),
}

enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

/// Listens before it returns, so the port is ready to hand out.
pub fn bind(address: Address, serve: Handler) -> Result<Server> {
    let (listener, port) = match &address {
        Address::Tcp { host, port } => {
            let listener = std::net::TcpListener::bind((host.as_str(), *port)).map_err(|error| match error.kind() {
                ErrorKind::AddrInUse => err!("Failed to start server. Is port {port} in use?"),
                _ => error.into(),
            })?;
            listener.set_nonblocking(true)?;
            let port = listener.local_addr()?.port();
            (Listener::Tcp(TcpListener::from_std(listener)?), port)
        }
        Address::Unix(path) => {
            let listener = UnixListener::bind(path).map_err(|error| match error.kind() {
                ErrorKind::AddrInUse => err!("EADDRINUSE: address already in use, listen '{}'", path.display()),
                _ => error.into(),
            })?;
            (Listener::Unix(listener), 0)
        }
    };
    let base = match &address {
        Address::Tcp { host, .. } => format!("http://{host}:{port}"),
        Address::Unix(_) => "http://localhost".to_owned(),
    };
    let base: Rc<str> = base.into();
    let path = match address {
        Address::Unix(path) => Some(path),
        Address::Tcp { .. } => None,
    };
    let connections = Rc::<Connections>::default();
    let open = connections.clone();
    let listener = Rc::new(RefCell::new(Some(listener)));
    let listening = listener.clone();
    let accepting = rt::spawn(async move {
        loop {
            let accepted = poll_fn(|cx| match &*listening.borrow() {
                Some(Listener::Tcp(listener)) => listener.poll_accept(cx).map_ok(|(stream, _)| Stream::Tcp(stream)),
                Some(Listener::Unix(listener)) => listener.poll_accept(cx).map_ok(|(stream, _)| Stream::Unix(stream)),
                None => Poll::Pending,
            });
            let task = match accepted.await {
                Ok(Stream::Tcp(stream)) => {
                    let _ = stream.set_nodelay(true);
                    rt::spawn(serve_connection(stream, base.clone(), serve.clone(), open.clone()))
                }
                Ok(Stream::Unix(stream)) => rt::spawn(serve_connection(stream, base.clone(), serve.clone(), open.clone())),
                Err(_) => {
                    rt::sleep(10).await;
                    continue;
                }
            };
            open.add(task);
        }
    });
    Ok(Server { port, path, listener, accepting, connections })
}

async fn serve_connection(stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, base: Rc<str>, serve: Handler, open: Rc<Connections>) {
    let service = service_fn(move |request: hyper::Request<Incoming>| {
        let (base, serve, open) = (base.clone(), serve.clone(), open.clone());
        async move { Ok::<_, Infallible>(answer(request, &base, &serve, open).await) }
    });
    let _ = hyper::server::conn::http1::Builder::new().timer(TokioTimer::new()).serve_connection(TokioIo::new(stream), service).with_upgrades().await;
}

fn wire(response: Response, hangup: Hangup) -> hyper::Response<WireBody> {
    let mut out = hyper::Response::new(WireBody { body: response.body, hangup });
    *out.status_mut() = StatusCode::from_u16(response.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    *out.headers_mut() = response.headers;
    if matches!(&out.body().body, ResponseBody::Full(bytes) if !bytes.is_empty()) {
        out.headers_mut().entry(header::CONTENT_TYPE).or_insert(HeaderValue::from_static("application/octet-stream"));
    }
    out
}

fn refused(status: u16) -> hyper::Response<WireBody> {
    let hangup = Hangup { controller: AbortController::new(), done: true };
    wire(Response::empty(status).with(header::CONNECTION, "close"), hangup)
}

async fn answer(mut request: hyper::Request<Incoming>, base: &str, serve: &Handler, open: Rc<Connections>) -> hyper::Response<WireBody> {
    let upgrade = hyper::upgrade::on(&mut request);
    let (parts, body) = request.into_parts();
    let host = crate::header_text(&parts.headers, "host").filter(|host| !host.is_empty());
    let target = parts.uri.path_and_query().map_or("/", |target| target.as_str());
    let base = match host {
        Some(host) => format!("http://{host}"),
        None if parts.version == Version::HTTP_11 => return refused(400),
        None => base.to_owned(),
    };
    let Ok(url) = Url::parse(&format!("{base}{target}")) else { return refused(400) };
    if crate::header_text(&parts.headers, "content-length").and_then(|size| size.parse::<usize>().ok()).is_some_and(|size| size > MAX_BODY) {
        return refused(413);
    }
    let controller = AbortController::new();
    let mut hangup = Hangup { controller: controller.clone(), done: false };
    let head_only = parts.method == Method::HEAD;
    let oversized = Rc::new(Cell::new(false));
    let request = Request {
        method: parts.method,
        url,
        headers: parts.headers,
        signal: controller.signal.clone(),
        body: RefCell::new(Some(Body::Incoming(body))),
        upgrade: RefCell::new(Some(upgrade)),
        connections: open,
        oversized: oversized.clone(),
    };
    let response = match rt::attempt(|| serve(request)) {
        Ok(answering) => {
            let (settle, settled) = futures::channel::oneshot::channel();
            rt::spawn(async move {
                let _ = settle.send(answering.await);
            });
            settled.await.ok()
        }
        Err(_) => None,
    }
    .unwrap_or_else(|| Response::empty(500));
    if oversized.get() {
        hangup.done = true;
        return refused(413);
    }
    hangup.done = head_only || !response.is_stream();
    let mut out = wire(response, hangup);
    if head_only && out.body().is_end_stream() && !matches!(out.status().as_u16(), 100..200 | 204 | 304) {
        out.headers_mut().entry(header::CONTENT_LENGTH).or_insert(HeaderValue::from_static("0"));
    }
    out
}
