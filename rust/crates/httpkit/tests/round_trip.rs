use std::cell::RefCell;
use std::rc::Rc;

use httpkit::*;
use jskit::rt::{self, Deferred};
use serde_json::json;

fn address(server: &Server, path: &str) -> String {
    format!("http://127.0.0.1:{}{path}", server.port())
}

#[test]
fn 요청과_답이_오간다() {
    rt::run(async {
        let server = bind(
            Address::loopback(0),
            handler(|request| async move {
                match request.path() {
                    "/echo" => {
                        Response::json(200, &json!({ "method": request.method.as_str(), "q": request.query("q"), "body": request.text().await.unwrap() }))
                    }
                    _ => Response::text(404, "없음"),
                }
            }),
        )
        .unwrap();
        let answer = fetch(FetchRequest::post(address(&server, "/echo?q=%EA%B0%80")).body("나")).await.unwrap();
        assert_eq!(answer.header("content-type"), Some("application/json;charset=utf-8"));
        assert_eq!(answer.json().await.unwrap(), json!({ "method": "POST", "q": "가", "body": "나" }));
        let missing = fetch(FetchRequest::get(address(&server, "/x"))).await.unwrap();
        assert_eq!((missing.status, missing.text().await.unwrap().as_str()), (404, "없음"));
        server.stop(true);
        rt::sleep(20).await;
        let refused = fetch(FetchRequest::get(address(&server, "/x"))).await.err().unwrap();
        assert_eq!(refused.downcast_ref::<FetchError>().unwrap().code, Some("ECONNREFUSED"));
    });
}

#[test]
fn 읽는_쪽이_떠나면_흐름과_신호가_끊긴다() {
    rt::run(async {
        let (cancelled, aborted) = (Deferred::new(), Deferred::new());
        let (seen, gone) = (cancelled.clone(), aborted.clone());
        let server = bind(
            Address::loopback(0),
            handler(move |request| {
                let (seen, gone) = (seen.clone(), gone.clone());
                async move {
                    request.signal.on_abort(move || _ = gone.resolve(()));
                    let (sender, body) = body_channel();
                    sender.cancelled().on_abort(move || _ = seen.resolve(()));
                    sender.send("첫 줄\n");
                    rt::set_timeout(60_000, move || sender.close());
                    Response::stream(200, body)
                }
            }),
        )
        .unwrap();
        let answer = fetch(FetchRequest::get(address(&server, "/"))).await.unwrap();
        let mut stream = answer.stream().unwrap();
        assert_eq!(futures::StreamExt::next(&mut stream).await.unwrap().unwrap(), "첫 줄\n".as_bytes());
        drop(stream);
        rt::within(2_000, async { (cancelled.wait().await, aborted.wait().await) }).await.expect("끊겨야 한다");
        let slow = fetch(FetchRequest::get(address(&server, "/")).timeout(50)).await.unwrap();
        assert_eq!(slow.text().await.unwrap_err().message(), "The operation timed out.");
    });
}

#[derive(Default)]
struct Log {
    seen: RefCell<Vec<String>>,
    closed: Option<Deferred<(u16, String)>>,
    opened: Option<Deferred<Rc<WebSocket>>>,
}

impl SocketHandler for Log {
    fn open(&self, socket: &Rc<WebSocket>) {
        if let Some(opened) = &self.opened {
            opened.resolve(socket.clone());
        }
    }
    fn message(&self, socket: &Rc<WebSocket>, message: Message) {
        let Message::Text(text) = message else { return };
        self.seen.borrow_mut().push(text.clone());
        if self.opened.is_some() {
            socket.send_text(format!("답 {text}"));
        }
    }
    fn drain(&self, _socket: &Rc<WebSocket>) {
        self.seen.borrow_mut().push("drain".to_owned());
    }
    fn close(&self, _socket: &Rc<WebSocket>, code: u16, reason: &str) {
        if let Some(closed) = &self.closed {
            closed.resolve((code, reason.to_owned()));
        }
    }
}

fn socket_server(log: Rc<Log>, options: SocketOptions) -> Server {
    let serve = handler(move |request| {
        let answer = request.upgrade(log.clone(), options.clone()).unwrap_or_else(|| Response::text(426, "websocket only"));
        async move { answer }
    });
    bind(Address::loopback(0), serve).unwrap()
}

#[test]
fn 소켓은_말하고_닫는다() {
    rt::run(async {
        let log = Rc::new(Log { opened: Some(Deferred::new()), closed: Some(Deferred::new()), ..Default::default() });
        let server = socket_server(log.clone(), SocketOptions::default());
        assert_eq!(fetch(FetchRequest::get(address(&server, "/"))).await.unwrap().status, 426);
        let mine = Rc::new(Log { closed: Some(Deferred::new()), ..Default::default() });
        let socket = connect_socket(&format!("ws://127.0.0.1:{}/", server.port()), mine.clone(), SocketOptions::default()).await.unwrap();
        socket.send_text("안녕");
        rt::sleep(30).await;
        assert_eq!(*mine.seen.borrow(), ["답 안녕"]);
        log.opened.as_ref().unwrap().wait().await.close(1011, "고장");
        assert_eq!(mine.closed.as_ref().unwrap().wait().await, (1011, "고장".to_owned()));
        assert_eq!(log.closed.as_ref().unwrap().wait().await, (1011, "고장".to_owned()));
        assert_eq!(socket.send_text("늦음"), SendStatus::Dropped);
        server.stop(true);
    });
}

#[test]
fn 느린_상대에게는_버리고_비면_알린다() {
    rt::run(async {
        let log = Rc::new(Log { opened: Some(Deferred::new()), ..Default::default() });
        let server = socket_server(log.clone(), SocketOptions { backpressure_limit: 1024, ..Default::default() });
        let mine = Rc::new(Log::default());
        let _client = connect_socket(&format!("ws://127.0.0.1:{}/", server.port()), mine.clone(), SocketOptions::default()).await.unwrap();
        let peer = log.opened.as_ref().unwrap().wait().await;
        assert_eq!(peer.send_text("가".repeat(1000)), SendStatus::Sent);
        assert_eq!(peer.send_text("나"), SendStatus::Dropped);
        assert!(peer.buffered() > 1024);
        rt::sleep(30).await;
        assert_eq!(peer.buffered(), 0);
        assert_eq!(*log.seen.borrow(), ["drain"]);
        assert_eq!(mine.seen.borrow().len(), 1);
        server.stop(true);
    });
}

struct Clumsy {
    seen: RefCell<Vec<String>>,
    closed: Deferred<()>,
}

impl SocketHandler for Clumsy {
    fn open(&self, _socket: &Rc<WebSocket>) {
        self.seen.borrow_mut().push("open".to_owned());
        panic!("열다가 실패");
    }
    fn message(&self, socket: &Rc<WebSocket>, message: Message) {
        let Message::Text(text) = message else { return };
        self.seen.borrow_mut().push(text.clone());
        assert_ne!(text, "나쁜 글", "읽다가 실패");
        socket.send_text(text);
    }
    fn close(&self, _socket: &Rc<WebSocket>, _code: u16, _reason: &str) {
        self.seen.borrow_mut().push("close".to_owned());
        self.closed.resolve(());
        panic!("닫다가 실패");
    }
}

#[test]
fn 처리기가_패닉해도_소켓은_이어지고_닫힘을_알린다() {
    rt::run(async {
        let clumsy = Rc::new(Clumsy { seen: RefCell::default(), closed: Deferred::new() });
        let handled = clumsy.clone();
        let server = bind(
            Address::loopback(0),
            handler(move |request| {
                let answer = request.upgrade(handled.clone(), SocketOptions::default()).unwrap();
                async move { answer }
            }),
        )
        .unwrap();
        let mine = Rc::new(Log::default());
        let socket = connect_socket(&format!("ws://127.0.0.1:{}/", server.port()), mine.clone(), SocketOptions::default()).await.unwrap();
        socket.send_text("나쁜 글");
        socket.send_text("좋은 글");
        rt::sleep(30).await;
        assert_eq!(mine.seen.borrow().iter().filter(|line| *line != "drain").collect::<Vec<_>>(), ["좋은 글"]);
        socket.close(1000, "");
        rt::within(2_000, clumsy.closed.wait()).await.expect("닫힘을 알려야 한다");
        assert_eq!(*clumsy.seen.borrow(), ["open", "나쁜 글", "좋은 글", "close"]);
        server.stop(true);
    });
}

#[test]
fn 요청_하나가_패닉해도_500으로_답하고_서버는_이어진다() {
    rt::run(async {
        let serve: Handler = Rc::new(|request| {
            assert_ne!(request.path(), "/now", "부르자마자 실패");
            rt::boxed(async move {
                rt::sleep(1).await;
                assert_ne!(request.path(), "/later", "답하다가 실패");
                Response::text(200, "좋음")
            })
        });
        let server = bind(Address::loopback(0), serve).unwrap();
        for (path, status) in [("/now", 500), ("/later", 500), ("/", 200)] {
            let answer = rt::within(2_000, fetch(FetchRequest::get(address(&server, path)))).await.expect("답이 와야 한다").unwrap();
            assert_eq!(answer.status, status, "{path}");
        }
        server.stop(true);
    });
}
