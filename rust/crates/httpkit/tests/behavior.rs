use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::{FutureExt, StreamExt};
use httpkit::*;
use jskit::err;
use jskit::rt::{self, AbortController, Deferred, DomError};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn address(server: &Server, path: &str) -> String {
    format!("http://127.0.0.1:{}{path}", server.port())
}

async fn raw(server: &Server, text: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).await.unwrap();
    stream.write_all(text.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let closed = rt::within(100, stream.read_to_end(&mut out)).await.is_some();
    let text = String::from_utf8_lossy(&out);
    let kept: Vec<&str> = text.split("\r\n").filter(|line| !line.starts_with("date: ")).collect();
    format!("{}{}", kept.join("\n"), if closed { "<closed>" } else { "" })
}

async fn get(server: &Server, method: &str, path: &str) -> String {
    raw(server, &format!("{method} {path} HTTP/1.1\r\nHost: h.example:1\r\n\r\n")).await
}

fn plain_server() -> Server {
    let serve = handler(|request| async move {
        match request.path() {
            "/text" => Response::text(200, "안녕"),
            "/json" => Response::json(200, &json!({ "a": 1 })),
            "/bytes" => Response::bytes(200, vec![b'a', b'b']),
            "/typed" => Response::bytes(200, "x").with(header::CONTENT_TYPE, "text/css"),
            "/empty" => Response::text(200, ""),
            "/204" => Response::empty(204),
            "/404" => Response::empty(404),
            "/404t" => Response::text(404, "Not Found"),
            "/url" => Response::text(200, request.url.as_str()),
            "/panic" => panic!("일부러"),
            "/stream" => {
                let (sender, body) = body_channel();
                sender.send("a");
                rt::set_timeout(20, move || {
                    sender.send("bc");
                    sender.close();
                });
                Response::stream(200, body)
            }
            "/broken" => {
                let (sender, body) = body_channel();
                sender.send("a");
                rt::set_timeout(20, move || sender.fail(err!("깨짐")));
                Response::stream(200, body)
            }
            "/upload" => Response::json(200, &json!({ "size": request.bytes().await.unwrap().len() })),
            "/loop" => Response::empty(302).with(header::LOCATION, "/loop"),
            "/303" => Response::empty(303).with(header::LOCATION, "/echo"),
            "/307" => Response::empty(307).with(header::LOCATION, "/echo"),
            _ => Response::text(200, format!("{}:{}", request.method, request.text().await.unwrap())),
        }
    });
    bind(Address::loopback(0), serve).unwrap()
}

#[test]
fn 답의_갈래와_길이가_몸을_따른다() {
    rt::run(async {
        let server = plain_server();
        assert_eq!(get(&server, "GET", "/text").await, "HTTP/1.1 200 OK\ncontent-type: text/plain;charset=utf-8\ncontent-length: 6\n\n안녕");
        assert_eq!(get(&server, "GET", "/json").await, "HTTP/1.1 200 OK\ncontent-type: application/json;charset=utf-8\ncontent-length: 7\n\n{\"a\":1}");
        assert_eq!(get(&server, "GET", "/bytes").await, "HTTP/1.1 200 OK\ncontent-type: application/octet-stream\ncontent-length: 2\n\nab");
        assert_eq!(get(&server, "GET", "/typed").await, "HTTP/1.1 200 OK\ncontent-type: text/css\ncontent-length: 1\n\nx");
        assert_eq!(get(&server, "GET", "/empty").await, "HTTP/1.1 200 OK\ncontent-length: 0\n\n");
        assert_eq!(get(&server, "GET", "/url").await, "HTTP/1.1 200 OK\ncontent-type: text/plain;charset=utf-8\ncontent-length: 22\n\nhttp://h.example:1/url");
        server.stop(true);
    });
}

#[test]
fn 머리만_묻거나_없으면_몸이_없다() {
    rt::run(async {
        let server = plain_server();
        assert_eq!(get(&server, "GET", "/204").await, "HTTP/1.1 204 No Content\n\n");
        assert_eq!(get(&server, "GET", "/404").await, "HTTP/1.1 404 Not Found\ncontent-length: 0\n\n");
        assert_eq!(get(&server, "GET", "/404t").await, "HTTP/1.1 404 Not Found\ncontent-type: text/plain;charset=utf-8\ncontent-length: 9\n\nNot Found");
        assert_eq!(get(&server, "HEAD", "/404").await, "HTTP/1.1 404 Not Found\ncontent-length: 0\n\n");
        assert_eq!(get(&server, "HEAD", "/json").await, "HTTP/1.1 200 OK\ncontent-type: application/json;charset=utf-8\ncontent-length: 7\n\n");
        assert_eq!(get(&server, "HEAD", "/stream").await, "HTTP/1.1 200 OK\n\n");
        let head = fetch(FetchRequest::new(Method::HEAD, address(&server, "/text"))).await.unwrap();
        assert_eq!((head.status, head.header("content-length"), head.text().await.unwrap().as_str()), (200, Some("6"), ""));
        server.stop(true);
    });
}

#[test]
fn 이상한_요청은_400으로_끊고_죽은_처리는_500이다() {
    rt::run(async {
        let server = plain_server();
        assert_eq!(raw(&server, "GET /url HTTP/1.1\r\n\r\n").await, "HTTP/1.1 400 Bad Request\nconnection: close\ncontent-length: 0\n\n<closed>");
        assert!(raw(&server, "garbage\r\n\r\n").await.starts_with("HTTP/1.1 400 Bad Request\n"));
        assert_eq!(get(&server, "GET", "/panic").await, "HTTP/1.1 500 Internal Server Error\ncontent-length: 0\n\n");
        server.stop(true);
    });
}

#[test]
fn 흐름은_조각으로_가고_깨지면_끝맺지_않고_끊긴다() {
    rt::run(async {
        let server = plain_server();
        assert_eq!(get(&server, "GET", "/stream").await, "HTTP/1.1 200 OK\ntransfer-encoding: chunked\n\n1\na\n2\nbc\n0\n\n");
        assert_eq!(get(&server, "GET", "/broken").await, "HTTP/1.1 200 OK\ntransfer-encoding: chunked\n\n1\na\n<closed>");
        let answer = fetch(FetchRequest::get(address(&server, "/stream"))).await.unwrap();
        let chunks: Vec<Bytes> = answer.stream().unwrap().map(|chunk| chunk.unwrap()).collect().await;
        assert_eq!(chunks, ["a", "bc"]);
        assert_eq!(answer.text().await.unwrap_err().message(), "Body already used");
        server.stop(true);
    });
}

#[test]
fn 큰_몸을_받고_한도를_넘으면_413이다() {
    rt::run(async {
        let server = plain_server();
        let answer = fetch(FetchRequest::post(address(&server, "/upload")).body(vec![7u8; 20 * 1024 * 1024])).await.unwrap();
        assert_eq!(answer.json().await.unwrap(), json!({ "size": 20 * 1024 * 1024 }));
        let refused = raw(&server, "POST /upload HTTP/1.1\r\nHost: h\r\nContent-Length: 134217729\r\n\r\nabc").await;
        assert_eq!(refused, "HTTP/1.1 413 Payload Too Large\nconnection: close\ncontent-length: 0\n\n<closed>");
        server.stop(true);
    });
}

#[test]
fn 돌림은_따라가고_끝이_없으면_그만둔다() {
    rt::run(async {
        let server = plain_server();
        let seen = fetch(FetchRequest::post(address(&server, "/303")).body("x")).await.unwrap();
        assert_eq!((seen.url.clone(), seen.text().await.unwrap()), (address(&server, "/echo"), "GET:".to_owned()));
        assert_eq!(fetch(FetchRequest::post(address(&server, "/307")).body("x")).await.unwrap().text().await.unwrap(), "POST:x");
        let still = WebClient { follow_redirects: false, ..Default::default() }.build().unwrap();
        let answer = still(FetchRequest::get(address(&server, "/303"))).await.unwrap();
        assert_eq!((answer.status, answer.header("location")), (303, Some("/echo")));
        let looped = failed(FetchRequest::get(address(&server, "/loop"))).await;
        assert_eq!(looped, coded("TooManyRedirects", "TooManyRedirects: The response redirected too many times."));
        server.stop(true);
    });
}

fn coded(code: &str, message: &str) -> (Option<String>, String) {
    (Some(code.to_owned()), message.to_owned())
}

fn known(error: jskit::Error) -> (Option<String>, String) {
    let code = error.downcast_ref::<FetchError>().and_then(|error| error.code).or(error.downcast_ref::<DomError>().map(|error| error.name));
    (code.map(String::from), error.message())
}

async fn failed(request: FetchRequest) -> (Option<String>, String) {
    let answer = fetch(request).await;
    known(match answer {
        Err(error) => error,
        Ok(answer) => answer.text().await.unwrap_err(),
    })
}

async fn answering(bytes: &'static str, reset: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    rt::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            rt::spawn(async move {
                let mut request = [0; 1024];
                let _ = stream.read(&mut request).await;
                let _ = stream.write_all(bytes.as_bytes()).await;
                rt::sleep(20).await;
                if reset {
                    stream.set_zero_linger().unwrap();
                }
            });
        }
    });
    format!("http://127.0.0.1:{port}/")
}

async fn silent(bytes: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    rt::spawn(async move {
        let mut kept = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.write_all(bytes.as_bytes()).await;
            kept.push(stream);
        }
    });
    format!("http://127.0.0.1:{port}/")
}

#[test]
fn 닿지_못한_요청은_까닭의_이름과_글로_실패한다() {
    rt::run(async {
        assert_eq!(
            failed(FetchRequest::get("http://127.0.0.1:1/")).await,
            coded("ECONNREFUSED", "ECONNREFUSED: Unable to connect. Is the computer able to access the url?")
        );
        assert_eq!(failed(FetchRequest::get("http://acme.invalid/")).await, coded("ENOTFOUND", "getaddrinfo ENOTFOUND acme.invalid"));
        assert_eq!(failed(FetchRequest::get("nope")).await, coded("ERR_INVALID_URL", "fetch() URL is invalid"));
        assert_eq!(failed(FetchRequest::get("")).await, coded("ERR_INVALID_URL", "fetch() URL must not be a blank string."));
        assert_eq!(failed(FetchRequest::get("ftp://x/y")).await, coded("ERR_INVALID_ARG_VALUE", "protocol must be http: or https:"));
    });
}

#[test]
fn 끊긴_연결은_모두_같은_이름으로_실패한다() {
    rt::run(async {
        let cut = coded("ECONNRESET", "ECONNRESET: The socket connection was closed unexpectedly.");
        for reset in [false, true] {
            assert_eq!(failed(FetchRequest::get(answering("", reset).await)).await, cut);
            assert_eq!(failed(FetchRequest::post(answering("", reset).await).body("x")).await, cut);
            assert_eq!(failed(FetchRequest::get(answering("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc", reset).await)).await, cut);
            assert_eq!(failed(FetchRequest::get(answering("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n", reset).await)).await, cut);
        }
        let open_ended = fetch(FetchRequest::get(answering("HTTP/1.1 200 OK\r\n\r\nabc", false).await)).await.unwrap();
        assert_eq!(open_ended.text().await.unwrap(), "abc");
    });
}

#[test]
fn 시간이_다_되거나_그만두면_그_까닭으로_실패한다() {
    rt::run(async {
        let quiet = silent("").await;
        let stalled = silent("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc").await;
        let abort_soon = |reason: Option<&'static str>| {
            let controller = AbortController::new();
            let signal = controller.signal.clone();
            rt::set_timeout(20, move || match reason {
                Some(reason) => controller.abort_with(err!("{reason}")),
                None => controller.abort(),
            });
            signal
        };
        for url in [&quiet, &stalled] {
            assert_eq!(failed(FetchRequest::get(url).timeout(50)).await, coded("TimeoutError", "The operation timed out."));
            assert_eq!(failed(FetchRequest::get(url).signal(abort_soon(None))).await, coded("AbortError", "The operation was aborted."));
            assert_eq!(failed(FetchRequest::get(url).signal(abort_soon(Some("그만")))).await, (None, "그만".to_owned()));
        }
        let before = AbortController::new();
        before.abort();
        assert_eq!(failed(FetchRequest::get(&quiet).signal(before.signal)).await, coded("AbortError", "The operation was aborted."));
    });
}

#[test]
fn 제이슨이_아닌_답은_읽지_못한다() {
    rt::run(async {
        assert_eq!(FetchResponse::of(200, "").json().await.unwrap_err().message(), "Unexpected end of JSON input");
        assert_eq!(FetchResponse::of(200, "nope").json().await.unwrap_err().message(), "Failed to parse JSON");
    });
}

#[test]
fn 유닉스_소켓으로_주고받는다() {
    rt::run(async {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("s.sock");
        let through = |path: &std::path::Path| WebClient { unix_socket: Some(path.to_owned()), ..Default::default() }.build().unwrap();
        let send = through(&path);
        let missing = send(FetchRequest::get("http://localhost/")).await.err().unwrap();
        assert_eq!(known(missing), coded("ENOENT", "ENOENT: Was there a typo in the url or port?"));
        let echo = || handler(|request| async move { Response::text(200, format!("{} {} {}", request.method, request.url, request.header("host").unwrap())) });
        let server = bind(Address::Unix(path.clone()), echo()).unwrap();
        assert_eq!(server.port(), 0);
        assert_eq!(send(FetchRequest::get("http://localhost/x?y=1")).await.unwrap().text().await.unwrap(), "GET http://localhost/x?y=1 localhost");
        assert_eq!(send(FetchRequest::get("http://acme.invalid:99/x")).await.unwrap().text().await.unwrap(), "GET http://acme.invalid:99/x acme.invalid:99");
        let taken = bind(Address::Unix(path.clone()), echo()).err().unwrap();
        assert_eq!(taken.message(), format!("EADDRINUSE: address already in use, listen '{}'", path.display()));
        server.stop(true);
        assert!(!path.exists());
        std::fs::write(&path, "file").unwrap();
        let odd = through(&path)(FetchRequest::get("http://localhost/")).await.err().unwrap();
        let code = if cfg!(target_os = "macos") { "ENOTSOCK" } else { "ECONNREFUSED" };
        assert_eq!(known(odd), coded(code, &format!("{code}: Was there a typo in the url or port?")));
        std::fs::remove_file(&path).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let stale = through(&path)(FetchRequest::get("http://localhost/")).await.err().unwrap();
        assert_eq!(known(stale), coded("ECONNREFUSED", "ECONNREFUSED: Was there a typo in the url or port?"));
    });
}

#[test]
fn 쓰는_포트를_또_열지_못한다() {
    rt::run(async {
        let server = plain_server();
        let taken = bind(Address::loopback(server.port()), handler(|_| async { Response::empty(200) })).err().unwrap();
        assert_eq!(taken.message(), format!("Failed to start server. Is port {} in use?", server.port()));
        server.stop(true);
    });
}

#[test]
fn 멈추면_포트를_바로_놓는다() {
    rt::run(async {
        let first = plain_server();
        first.stop(false);
        let again = bind(Address::loopback(first.port()), handler(async |_| Response::text(200, "again"))).unwrap();
        assert!(get(&again, "GET", "/").await.ends_with("again"));
    });
}

#[test]
fn 읽는_쪽이_떠나도_처리는_끝까지_가고_신호만_끊긴다() {
    rt::run(async {
        let seen = Rc::new(RefCell::new(Vec::<String>::new()));
        let log = seen.clone();
        let server = bind(
            Address::loopback(0),
            handler(move |request| {
                let log = log.clone();
                async move {
                    let (path, signal, aborted) = (request.path().to_owned(), request.signal.clone(), log.clone());
                    let name = path.clone();
                    request.signal.on_abort(move || {
                        let (reason, _) = known(signal.reason().unwrap());
                        aborted.borrow_mut().push(format!("abort {name} {}", reason.unwrap()));
                    });
                    match path.as_str() {
                        "/slow" => {
                            rt::sleep(80).await;
                            log.borrow_mut().push("slow finished".to_owned());
                            Response::text(200, "late")
                        }
                        "/live" => {
                            let (sender, body) = body_channel();
                            sender.send("first");
                            let gone = log.clone();
                            sender.cancelled().on_abort(move || gone.borrow_mut().push("cancel".to_owned()));
                            rt::spawn(async move {
                                while sender.send("x") {
                                    rt::sleep(10).await;
                                }
                                log.borrow_mut().push("send refused".to_owned());
                            });
                            Response::stream(200, body)
                        }
                        "/text" => Response::text(200, "글"),
                        _ => Response::empty(404),
                    }
                }
            }),
        )
        .unwrap();
        for path in ["/text", "/none"] {
            get(&server, "GET", path).await;
            get(&server, "HEAD", path).await;
        }
        get(&server, "HEAD", "/text").await;
        assert!(seen.borrow().is_empty(), "{seen:?}");
        let left = fetch(FetchRequest::get(address(&server, "/slow")).timeout(30)).await.err().unwrap();
        assert_eq!(left.message(), "The operation timed out.");
        rt::sleep(120).await;
        assert_eq!(*seen.borrow(), ["abort /slow AbortError", "slow finished"]);
        seen.borrow_mut().clear();
        let mut live = fetch(FetchRequest::get(address(&server, "/live"))).await.unwrap().stream().unwrap();
        assert_eq!(live.next().await.unwrap().unwrap(), "first");
        drop(live);
        rt::sleep(80).await;
        let mut events = seen.borrow().clone();
        events.sort();
        assert_eq!(events, ["abort /live AbortError", "cancel", "send refused"]);
        server.stop(true);
    });
}

type Ends = Deferred<(u16, String)>;

#[derive(Default)]
struct Peer {
    opened: Deferred<Rc<WebSocket>>,
    closed: Ends,
    messages: RefCell<Vec<Message>>,
    drains: Cell<usize>,
}

impl SocketHandler for Peer {
    fn open(&self, socket: &Rc<WebSocket>) {
        self.opened.resolve(socket.clone());
    }
    fn message(&self, _socket: &Rc<WebSocket>, message: Message) {
        self.messages.borrow_mut().push(message);
    }
    fn drain(&self, _socket: &Rc<WebSocket>) {
        self.drains.set(self.drains.get() + 1);
    }
    fn close(&self, _socket: &Rc<WebSocket>, code: u16, reason: &str) {
        assert!(self.closed.resolve((code, reason.to_owned())), "한 번만 닫힌다");
    }
}

fn socket_server(peer: Rc<Peer>, options: SocketOptions) -> Server {
    let serve = handler(move |request| {
        let answer = request.upgrade(peer.clone(), options.clone()).unwrap_or_else(|| Response::text(426, "websocket only"));
        async move { answer }
    });
    bind(Address::loopback(0), serve).unwrap()
}

fn socket_url(server: &Server) -> String {
    format!("ws://127.0.0.1:{}/", server.port())
}

struct Pair {
    server: Server,
    theirs: Rc<Peer>,
    mine: Rc<Peer>,
    there: Rc<WebSocket>,
    here: Rc<WebSocket>,
}

impl Pair {
    async fn new(options: SocketOptions) -> Self {
        let (theirs, mine) = (Rc::<Peer>::default(), Rc::<Peer>::default());
        let server = socket_server(theirs.clone(), options);
        let here = connect_socket(&socket_url(&server), mine.clone(), SocketOptions::default()).await.unwrap();
        let there = theirs.opened.wait().await;
        Pair { server, theirs, mine, there, here }
    }

    async fn ends(&self) -> [(u16, String); 2] {
        [until_closed(&self.mine).await, until_closed(&self.theirs).await]
    }
}

async fn until_closed(peer: &Peer) -> (u16, String) {
    rt::within(3_000, peer.closed.wait()).await.expect("닫혀야 한다")
}

fn end(code: u16, reason: &str) -> (u16, String) {
    (code, reason.to_owned())
}

#[test]
fn 소켓을_닫은_번호와_까닭이_두_쪽에_같다() {
    rt::run(async {
        let pair = Pair::new(SocketOptions::default()).await;
        pair.there.send_text("a");
        pair.there.close(4001, "고장");
        assert_eq!(pair.there.send_text("늦음"), SendStatus::Dropped);
        assert_eq!(pair.ends().await, [end(4001, "고장"), end(4001, "고장")]);
        assert_eq!(*pair.mine.messages.borrow(), [Message::Text("a".into())]);

        let pair = Pair::new(SocketOptions::default()).await;
        pair.here.close(3000, "잘 가");
        assert_eq!(pair.ends().await, [end(3000, "잘 가"), end(3000, "잘 가")]);

        let pair = Pair::new(SocketOptions::default()).await;
        pair.there.close(1000, &"가".repeat(60));
        assert_eq!(pair.ends().await, [end(1000, &"가".repeat(41)), end(1000, &"가".repeat(41))]);
    });
}

#[test]
fn 인사_없이_끊긴_소켓은_1006이다() {
    rt::run(async {
        let pair = Pair::new(SocketOptions::default()).await;
        pair.there.terminate();
        assert_eq!(pair.ends().await, [end(1006, ""), end(1006, "")]);
        let pair = Pair::new(SocketOptions::default()).await;
        pair.here.terminate();
        assert_eq!(pair.ends().await, [end(1006, ""), end(1006, "")]);
    });
}

#[test]
fn 서버를_끊으면_소켓에_알리고_그냥_멈추면_놔둔다() {
    rt::run(async {
        let pair = Pair::new(SocketOptions::default()).await;
        pair.server.stop(true);
        assert_eq!(pair.ends().await, [end(1001, "Server closed"), end(1001, "Server closed")]);
        let pair = Pair::new(SocketOptions::default()).await;
        pair.server.stop(false);
        pair.here.send_text("아직");
        rt::sleep(40).await;
        assert_eq!(*pair.theirs.messages.borrow(), [Message::Text("아직".into())]);
        assert!(pair.here.is_open() && pair.there.is_open());
        assert!(connect_socket(&socket_url(&pair.server), Rc::<Peer>::default(), SocketOptions::default()).await.is_err());
    });
}

#[test]
fn 너무_큰_말은_1009로_끊는다() {
    rt::run(async {
        let pair = Pair::new(SocketOptions { max_message: 1024, ..Default::default() }).await;
        pair.here.send_text("x".repeat(1024));
        pair.here.send_text("x".repeat(1025));
        assert_eq!(pair.ends().await, [end(1009, "Received too big message"), end(1006, "Received too big message")]);
        assert_eq!(pair.theirs.messages.borrow().len(), 1);
    });
}

async fn by_hand(peer: &Rc<Peer>, server: &Server) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).await.unwrap();
    let ask = "GET / HTTP/1.1\r\nHost: h\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
    stream.write_all(ask.as_bytes()).await.unwrap();
    peer.opened.wait().await;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 101 Switching Protocols\r\n") && head.contains("sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"), "{head}");
    assert!(!head.contains("content-length"), "{head}");
    stream
}

#[test]
fn 모르는_판과_틀린_열쇠는_소켓으로_바꾸지_않는다() {
    rt::run(async {
        let peer = Rc::<Peer>::default();
        let server = socket_server(peer.clone(), SocketOptions::default());
        let ask = async |method: &str, key: &str, rest: &str| {
            let head = format!("{method} / HTTP/1.1\r\nHost: h\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n");
            raw(&server, &format!("{head}{rest}\r\n")).await
        };
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let unknown = "HTTP/1.1 426 Upgrade Required\nsec-websocket-version: 13\nconnection: close\ncontent-length: 0\n\n<closed>";
        assert_eq!(ask("GET", key, "Sec-WebSocket-Version: 8\r\n").await, unknown);
        assert_eq!(ask("GET", key, "").await, unknown);
        for (method, key) in [("GET", "short"), ("POST", key)] {
            let answer = ask(method, key, "Sec-WebSocket-Version: 13\r\n").await;
            assert!(answer.starts_with("HTTP/1.1 426 ") && answer.ends_with("\n\nwebsocket only"), "{answer}");
        }
        assert!(peer.opened.peek().is_none());
        let answer = ask("GET", key, "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: chat, superchat\r\n").await;
        assert!(answer.contains("\nsec-websocket-protocol: chat\n"), "{answer}");
    });
}

#[test]
fn 손으로_보낸_틀에도_규약대로_답한다() {
    rt::run(async {
        let refused = |code: u16, reason: &str| {
            let mut frame = vec![0x88, reason.len() as u8 + 2];
            frame.extend(code.to_be_bytes());
            frame.extend(reason.as_bytes());
            frame
        };
        let masked = "Received an incorrectly masked frame";
        let cases: [(&[u8], Vec<u8>, (u16, String)); 4] = [
            (&[0x88, 0x80, 0, 0, 0, 0], vec![0x88, 0], end(1005, "")),
            (&[0x88, 0x82, 0, 0, 0, 0, 0x03, 0xe9], vec![0x88, 2, 0x03, 0xe9], end(1001, "")),
            (&[0x81, 0x01, 0x61], refused(1002, masked), end(1006, masked)),
            (&[0x81, 0x81, 0, 0, 0, 0, 0xff], refused(1007, "Received invalid UTF-8"), end(1006, "Received invalid UTF-8")),
        ];
        for (sent, answered, ended) in cases {
            let peer = Rc::<Peer>::default();
            let server = socket_server(peer.clone(), SocketOptions::default());
            let mut stream = by_hand(&peer, &server).await;
            stream.write_all(sent).await.unwrap();
            assert_eq!(until_closed(&peer).await, ended);
            let mut got = vec![0; answered.len()];
            stream.read_exact(&mut got).await.unwrap();
            assert_eq!(got, answered);
        }
    });
}

#[test]
fn 답하지_않는_상대도_서버가_먼저_닫는다() {
    rt::run(async {
        let peer = Rc::<Peer>::default();
        let server = socket_server(peer.clone(), SocketOptions::default());
        let mut stream = by_hand(&peer, &server).await;
        peer.opened.wait().await.close(1000, "bye");
        rt::within(100, peer.closed.wait()).await.expect("답을 기다리지 않는다");
        assert_eq!(peer.closed.peek().unwrap(), end(1000, "bye"));
        let mut got = Vec::new();
        rt::within(3_000, stream.read_to_end(&mut got)).await.expect("연결이 닫힌다").unwrap();
        assert_eq!(got, [0x88, 5, 0x03, 0xe8, b'b', b'y', b'e']);
    });
}

#[test]
fn 말이_없으면_묻고_답이_없으면_끊는다() {
    rt::run(async {
        let options = SocketOptions { idle_timeout_ms: 200, ..Default::default() };
        let pair = Pair::new(options.clone()).await;
        rt::sleep(500).await;
        assert!(pair.there.is_open());
        let peer = Rc::<Peer>::default();
        let server = socket_server(peer.clone(), options);
        let mut stream = by_hand(&peer, &server).await;
        assert_eq!(until_closed(&peer).await, end(1006, "WebSocket timed out from inactivity"));
        assert_eq!(stream.read_u16().now_or_never().unwrap().unwrap(), 0x8900);
    });
}

#[test]
fn 열리지_않은_소켓은_까닭을_말한다() {
    rt::run(async {
        let server = plain_server();
        let refused = connect_socket(&socket_url(&server), Rc::<Peer>::default(), SocketOptions::default()).await.err().unwrap();
        assert_eq!(refused.message(), format!("WebSocket connection to '{}' failed: Expected 101 status code: 200", socket_url(&server)));
        let nobody = connect_socket("ws://127.0.0.1:1/", Rc::<Peer>::default(), SocketOptions::default()).await.err().unwrap();
        assert_eq!(nobody.message(), "WebSocket connection to 'ws://127.0.0.1:1/' failed: Failed to connect");
        server.stop(true);
    });
}

#[cfg(feature = "web")]
#[test]
fn 눌러_담은_답을_풀고_인증서_설정을_받는다() {
    rt::run(async {
        let packed: &[u8] = &[31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 123, 51, 117, 234, 155, 109, 83, 1, 157, 132, 62, 209, 6, 0, 0, 0];
        let serve = handler(move |request| async move {
            assert!(request.header("accept-encoding").is_some_and(|kinds| kinds.contains("gzip")));
            Response::bytes(200, packed.to_vec()).with(header::CONTENT_ENCODING, "gzip").with(header::CONTENT_TYPE, "text/plain")
        });
        let server = bind(Address::loopback(0), serve).unwrap();
        for client in [WebClient::new(), WebClient { insecure: true, ..WebClient::new() }] {
            let answer = client.build().unwrap()(FetchRequest::get(address(&server, "/"))).await.unwrap();
            assert_eq!(answer.text().await.unwrap(), "압축");
        }
        server.stop(true);
    });
}
