use std::cell::{Cell, RefCell};
use std::rc::Rc;

use httpkit::*;
use jskit::rt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Wire {
    port: u16,
    heard: RefCell<Vec<String>>,
    opened: Cell<usize>,
}

impl Wire {
    async fn new(answer: impl Fn(&str, usize) -> Option<String> + 'static) -> Rc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let wire = Rc::new(Wire { port: listener.local_addr().unwrap().port(), heard: RefCell::default(), opened: Cell::default() });
        let (own, answer) = (wire.clone(), Rc::new(answer));
        rt::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                own.opened.set(own.opened.get() + 1);
                let (own, answer) = (own.clone(), answer.clone());
                rt::spawn(async move {
                    let mut bytes = [0; 4096];
                    while let Ok(count @ 1..) = stream.read(&mut bytes).await {
                        let text = String::from_utf8_lossy(&bytes[..count]).into_owned();
                        let index = own.heard.borrow().len();
                        own.heard.borrow_mut().push(text.clone());
                        let Some(reply) = answer(&text, index) else { return };
                        stream.write_all(reply.as_bytes()).await.unwrap();
                    }
                });
            }
        });
        wire
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn said(&self, index: usize, name: &str) -> Option<String> {
        self.heard.borrow()[index].split("\r\n").find_map(|line| line.strip_prefix(&format!("{name}: ")).map(str::to_owned))
    }
}

fn ok(body: &str) -> Option<String> {
    Some(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}", body.len()))
}

fn moved(to: &str) -> Option<String> {
    Some(format!("HTTP/1.1 302 Found\r\nlocation: {to}\r\ncontent-length: 0\r\n\r\n"))
}

async fn failed(request: FetchRequest) -> (Option<&'static str>, String) {
    let error = match fetch(request).await {
        Err(error) => error,
        Ok(answer) => answer.text().await.unwrap_err(),
    };
    (error.downcast_ref::<FetchError>().and_then(|error| error.code), error.message())
}

#[test]
fn 머리_값은_가장자리를_다듬고_담지_못할_값은_요청을_실패시킨다() {
    rt::run(async {
        let wire = Wire::new(|_, _| ok("")).await;
        fetch(FetchRequest::get(wire.url("/")).header("authorization", "\r\n Bearer abc\n").header("x-tab", "a\tb").header("x-empty", "")).await.unwrap();
        assert_eq!(wire.said(0, "authorization").as_deref(), Some("Bearer abc"));
        assert_eq!(wire.said(0, "x-tab").as_deref(), Some("a\tb"));
        assert!(wire.heard.borrow()[0].contains("\r\nx-empty: \r\n"));
        for value in ["a\nb", "a\0b", "한글"] {
            assert_eq!(failed(FetchRequest::get(wire.url("/")).header("x-v", value)).await, (None, "Header 'x-v' has invalid value".to_owned()));
        }
        assert_eq!(failed(FetchRequest::get(wire.url("/")).header("x bad", "1")).await, (None, "Invalid header name".to_owned()));
        assert_eq!(wire.heard.borrow().len(), 1);
    });
}

#[test]
fn 몸이_없는_쓰기는_길이_0을_말하고_적어_준_길이는_버린다() {
    rt::run(async {
        let wire = Wire::new(|_, _| ok("")).await;
        fetch(FetchRequest::post(wire.url("/"))).await.unwrap();
        fetch(FetchRequest::post(wire.url("/")).body("")).await.unwrap();
        fetch(FetchRequest::new(Method::DELETE, wire.url("/"))).await.unwrap();
        fetch(FetchRequest::get(wire.url("/"))).await.unwrap();
        fetch(FetchRequest::post(wire.url("/")).header("content-length", "99").body("abc")).await.unwrap();
        let lengths: Vec<Option<String>> = (0..5).map(|index| wire.said(index, "content-length")).collect();
        assert_eq!(lengths, [Some("0".to_owned()), Some("0".to_owned()), Some("0".to_owned()), None, Some("3".to_owned())]);
    });
}

#[test]
fn 돌려보낸_곳에_온_자리와_열쇠를_알리지_않는다() {
    rt::run(async {
        let there = Wire::new(|_, _| ok("닿음")).await;
        let to = there.url("/there");
        let here = Wire::new(move |_, _| moved(&to)).await;
        let request = FetchRequest::get(here.url("/here?token=1")).header("authorization", "Bearer t").header("cookie", "a=1").header("mcp-session-id", "s");
        assert_eq!(fetch(request).await.unwrap().text().await.unwrap(), "닿음");
        let kept: Vec<Option<String>> = ["referer", "authorization", "cookie", "mcp-session-id"].iter().map(|name| there.said(0, name)).collect();
        assert_eq!(kept, [None, None, None, Some("s".to_owned())]);
    });
}

#[test]
fn 놓이는_연결에_실린_읽기는_다시_보내고_쓰기는_실패한다() {
    rt::run(async {
        let wire = Wire::new(|_, index| if index % 2 == 1 { None } else { ok("답") }).await;
        assert_eq!(fetch(FetchRequest::get(wire.url("/1"))).await.unwrap().text().await.unwrap(), "답");
        assert_eq!(fetch(FetchRequest::get(wire.url("/2"))).await.unwrap().text().await.unwrap(), "답");
        assert_eq!((wire.opened.get(), wire.heard.borrow().len()), (2, 3));
        assert_eq!(failed(FetchRequest::post(wire.url("/3")).body("x")).await.0, Some("ECONNRESET"));
        assert_eq!(wire.heard.borrow().len(), 4);
        let fresh = Wire::new(|_, _| None).await;
        assert_eq!(failed(FetchRequest::get(fresh.url("/"))).await.0, Some("ECONNRESET"));
        assert_eq!(fresh.heard.borrow().len(), 1);
    });
}

#[test]
fn 알아듣지_못할_답은_까닭의_이름과_주소로_실패한다() {
    rt::run(async {
        let wire = Wire::new(|request, _| {
            let path = request.split(' ').nth(1).unwrap();
            match path {
                "/trash" => Some("이건 답이 아니다\r\n\r\n".to_owned()),
                "/chunk" => Some("HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nzz\r\nhello\r\n0\r\n\r\n".to_owned()),
                "/ftp" => moved("ftp://127.0.0.1/x"),
                _ => {
                    let heads: String = (0..150).map(|index| format!("x-{index}: 1\r\n")).collect();
                    Some(format!("HTTP/1.1 200 OK\r\n{heads}content-length: 2\r\n\r\nok"))
                }
            }
        })
        .await;
        for (path, code) in [("/trash", "Malformed_HTTP_Response"), ("/chunk", "InvalidHTTPResponse"), ("/ftp", "UnsupportedRedirectProtocol")] {
            let url = wire.url(path);
            let message = format!("{code} fetching \"{url}\".");
            assert_eq!(failed(FetchRequest::get(url)).await, (Some(code), message));
        }
        assert_eq!(fetch(FetchRequest::get(wire.url("/many"))).await.unwrap().text().await.unwrap(), "ok");
    });
}

#[cfg(feature = "web")]
#[test]
fn 풀리지_않는_몸은_푸는_갈래의_이름으로_실패한다() {
    rt::run(async {
        let wire = Wire::new(|request, _| {
            let kind = request.split(' ').nth(1).unwrap().trim_start_matches('/').to_owned();
            Some(format!("HTTP/1.1 200 OK\r\ncontent-encoding: {kind}\r\ncontent-length: 19\r\n\r\n그냥 글입니다"))
        })
        .await;
        for (path, code) in [("/gzip", "ZlibError"), ("/deflate", "ZlibError"), ("/br", "BrotliDecompressionError")] {
            assert_eq!(failed(FetchRequest::get(wire.url(path))).await.0, Some(code));
        }
    });
}

#[test]
fn 대리_서버를_거치되_이_맥은_바로_닿는다() {
    const PORTS: &str = "ACME_PROXY_PORTS";
    let get = |url: String| async move { fetch(FetchRequest::get(url)).await.unwrap().text().await.unwrap() };
    if let Ok(port) = std::env::var(PORTS) {
        rt::run(async {
            assert_eq!(get("http://acme.invalid/x?y=1".to_owned()).await, "대리");
            assert_eq!(get(format!("http://127.0.0.1:{port}/")).await, "바로");
            assert_eq!(get(format!("http://localhost:{port}/")).await, "바로");
            assert_eq!(failed(FetchRequest::get("http://skip.invalid/")).await.0, Some("ENOTFOUND"));
        });
        return;
    }
    rt::run(async {
        let proxy = Wire::new(|_, _| ok("대리")).await;
        let direct = Wire::new(|_, _| ok("바로")).await;
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "대리_서버를_거치되_이_맥은_바로_닿는다"]).env("HTTP_PROXY", format!("http://acme:pw@127.0.0.1:{}", proxy.port));
        let done = child.env("NO_PROXY", "skip.invalid").env(PORTS, direct.port.to_string()).output().await.unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
        assert!(proxy.heard.borrow()[0].starts_with("GET http://acme.invalid/x?y=1 HTTP/1.1\r\n"));
        assert_eq!(proxy.said(0, "proxy-authorization").as_deref(), Some("Basic YWNtZTpwdw=="));
        assert_eq!((proxy.heard.borrow().len(), direct.heard.borrow().len()), (1, 2));
    });
}
