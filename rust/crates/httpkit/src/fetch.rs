use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, Method, header};
#[cfg(not(feature = "web"))]
use jskit::bail;
use jskit::rt::{AbortSignal, LocalFuture, boxed};
use jskit::{Error, Result, Value, err, json};
use serde::Serialize;
use url::{Host, Url};

use crate::body::BodyStream;

#[derive(Clone)]
pub struct FetchRequest {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Option<Bytes>,
    pub signal: Option<AbortSignal>,
    refused: Option<String>,
}

fn latin1_value(text: &str) -> Option<HeaderValue> {
    let kept = text.trim_matches([' ', '\t', '\r', '\n']);
    let bytes: Vec<u8> = kept.chars().map(|letter| u8::try_from(u32::from(letter)).ok()).collect::<Option<_>>()?;
    HeaderValue::from_bytes(&bytes).ok()
}

impl FetchRequest {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        FetchRequest { method, url: url.into(), headers: HeaderMap::new(), body: None, signal: None, refused: None }
    }

    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::GET, url)
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self::new(Method::POST, url)
    }

    pub fn header(mut self, name: impl TryInto<HeaderName>, value: &str) -> Self {
        let refused = match (name.try_into(), latin1_value(value)) {
            (Ok(name), Some(value)) => {
                self.headers.insert(name, value);
                return self;
            }
            (Ok(name), None) => format!("Header '{name}' has invalid value"),
            (Err(_), _) => "Invalid header name".to_owned(),
        };
        self.refused.get_or_insert(refused);
        self
    }

    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// The body as JSON. The content type is set only when no header names one.
    pub fn json<T: Serialize + ?Sized>(mut self, body: &T) -> Self {
        self.body = Some(json::stringify(body).into());
        self.headers.entry(header::CONTENT_TYPE).or_insert(HeaderValue::from_static("application/json"));
        self
    }

    pub fn signal(mut self, signal: AbortSignal) -> Self {
        self.signal = Some(signal);
        self
    }

    pub fn timeout(self, ms: u64) -> Self {
        let own = AbortSignal::timeout(ms);
        let signal = match &self.signal {
            Some(outer) => AbortSignal::any([outer.clone(), own]),
            None => own,
        };
        self.signal(signal)
    }
}

pub struct FetchResponse {
    pub status: u16,
    pub headers: HeaderMap,
    /// The address after redirects.
    pub url: String,
    body: RefCell<Option<BodyStream>>,
}

impl FetchResponse {
    pub fn new(status: u16, headers: HeaderMap, url: impl Into<String>, body: BodyStream) -> Self {
        FetchResponse { status, headers, url: url.into(), body: RefCell::new(Some(body)) }
    }

    /// An answer made by hand, for a fake fetch.
    pub fn of(status: u16, body: impl Into<Bytes>) -> Self {
        Self::new(status, HeaderMap::new(), "", crate::body::once(body))
    }

    pub fn of_json<T: Serialize + ?Sized>(status: u16, body: &T) -> Self {
        let mut response = Self::of(status, json::stringify(body));
        response.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json;charset=utf-8"));
        response
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        crate::header_text(&self.headers, name)
    }

    pub fn stream(&self) -> Result<BodyStream> {
        self.body.borrow_mut().take().ok_or_else(|| err!("Body already used"))
    }

    pub async fn bytes(&self) -> Result<Vec<u8>> {
        let mut stream = self.stream()?;
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    /// `None` once the body passes the limit; the rest is not read.
    pub async fn bytes_within(&self, limit: usize) -> Result<Option<Vec<u8>>> {
        let mut stream = self.stream()?;
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk?);
            if out.len() > limit {
                return Ok(None);
            }
        }
        Ok(Some(out))
    }

    pub async fn text(&self) -> Result<String> {
        let bytes = self.bytes().await?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
    }

    pub async fn json(&self) -> Result<Value> {
        crate::parsed(&self.text().await?)
    }
}

/// A request that never got an answer. `code` names the reason, when it is a known one.
#[derive(Clone, Debug)]
pub struct FetchError {
    pub code: Option<&'static str>,
    pub message: String,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

const USER_AGENT: &str = concat!("httpkit/", env!("CARGO_PKG_VERSION"));
const REDIRECTS: usize = 127;
const RESPONSE_HEADERS: usize = 256;
const PROXIES: &[&str] = &["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];

fn fetch_error(code: &'static str, message: impl Into<String>) -> Error {
    FetchError { code: Some(code), message: message.into() }.into()
}

fn socket_code(error: &io::Error) -> Option<&'static str> {
    match (error.kind(), error.raw_os_error()) {
        (_, Some(libc::ENOTSOCK)) => Some("ENOTSOCK"),
        (io::ErrorKind::NotFound, _) => Some("ENOENT"),
        (io::ErrorKind::PermissionDenied, _) => Some("EACCES"),
        (io::ErrorKind::ConnectionRefused, _) => Some("ECONNREFUSED"),
        _ => None,
    }
}

fn is_cut(error: &io::Error) -> bool {
    use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, NotConnected, UnexpectedEof};
    matches!(error.kind(), BrokenPipe | ConnectionAborted | ConnectionReset | NotConnected | UnexpectedEof)
}

fn failure(error: reqwest::Error, url: &str, local: bool) -> Error {
    let host = error.url().and_then(|url| url.host_str()).unwrap_or_default().to_owned();
    let (mut cause, mut cut, mut unresolved, mut unconnected): (&dyn std::error::Error, _, _, _) = (&error, false, false, None);
    let (mut spoken, mut garbled, mut distrusted) = (false, false, None);
    while let Some(next) = cause.source() {
        cause = next;
        unresolved |= cause.to_string() == "dns error";
        distrusted = distrusted.or_else(|| certificate_code(cause));
        if let Some(error) = cause.downcast_ref::<hyper::Error>() {
            spoken = true;
            garbled |= error.is_parse();
            cut |= error.is_incomplete_message() || error.is_closed();
        }
        if let Some(error) = cause.downcast_ref::<io::Error>() {
            cut |= is_cut(error);
            unconnected = unconnected.or(error.raw_os_error().map(|_| socket_code(error)));
        }
    }
    if error.is_redirect() {
        return fetch_error("TooManyRedirects", "TooManyRedirects: The response redirected too many times.");
    }
    if error.is_connect() && unresolved {
        return fetch_error("ENOTFOUND", format!("getaddrinfo ENOTFOUND {host}"));
    }
    if let (true, Some(code)) = (error.is_connect(), unconnected) {
        let code = code.filter(|_| local).unwrap_or("ECONNREFUSED");
        let hint = if local { "Was there a typo in the url or port?" } else { "Unable to connect. Is the computer able to access the url?" };
        return fetch_error(code, format!("{code}: {hint}"));
    }
    let named = |code: &'static str| fetch_error(code, format!("{code} fetching \"{url}\"."));
    let reason = cause.to_string();
    if error.is_decode() && !spoken {
        return named(if reason.contains("brotli") { "BrotliDecompressionError" } else { "ZlibError" });
    }
    if cut {
        return fetch_error("ECONNRESET", "ECONNRESET: The socket connection was closed unexpectedly.");
    }
    if garbled {
        return named("Malformed_HTTP_Response");
    }
    if reason.starts_with("Invalid chunk") {
        return named("InvalidHTTPResponse");
    }
    if reason == "URL scheme is not allowed" {
        return named("UnsupportedRedirectProtocol");
    }
    let code = distrusted.filter(|_| error.is_connect());
    FetchError { code, message: reason }.into()
}

/// Security.framework tells its status in the innermost error, OpenSSL the verify result in the one around its stack.
fn certificate_code(error: &dyn std::error::Error) -> Option<&'static str> {
    let shown = format!("{error:?}");
    let status = shown.strip_prefix("Error { code: ").or_else(|| Some(shown.split_once("X509VerifyResult { code: ")?.1))?;
    match status.split(',').next()?.parse::<i32>().ok()? {
        -67843 | 18 => Some("DEPTH_ZERO_SELF_SIGNED_CERT"),
        -25318 | 20 | 21 => Some("UNABLE_TO_VERIFY_LEAF_SIGNATURE"),
        -67602 | 62 => Some("ERR_TLS_CERT_ALTNAME_INVALID"),
        -67818 | 10 => Some("CERT_HAS_EXPIRED"),
        -67819 | 9 => Some("CERT_NOT_YET_VALID"),
        -67820 | 23 => Some("CERT_REVOKED"),
        _ => None,
    }
}

fn parse_address(url: &str) -> Result<Url> {
    if url.is_empty() {
        return Err(fetch_error("ERR_INVALID_URL", "fetch() URL must not be a blank string."));
    }
    match Url::parse(url) {
        Err(_) => Err(fetch_error("ERR_INVALID_URL", "fetch() URL is invalid")),
        Ok(url) if !matches!(url.scheme(), "http" | "https") => Err(fetch_error("ERR_INVALID_ARG_VALUE", "protocol must be http: or https:")),
        Ok(url) => Ok(url),
    }
}

pub type Fetch = Rc<dyn Fn(FetchRequest) -> LocalFuture<Result<FetchResponse>>>;

/// How a client differs from the plain one.
#[derive(Clone, Debug, Default)]
pub struct WebClient {
    pub unix_socket: Option<PathBuf>,
    /// Extra roots in PEM, trusted next to the system's.
    pub extra_roots: Vec<Vec<u8>>,
    pub insecure: bool,
    pub follow_redirects: bool,
}

impl WebClient {
    pub fn new() -> Self {
        WebClient { follow_redirects: true, ..Default::default() }
    }

    pub fn build(&self) -> Result<Fetch> {
        let proxied = self.unix_socket.is_none() && PROXIES.iter().any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
        let clients = Rc::new(Clients {
            direct: self.client(false)?,
            proxied: proxied.then(|| self.client(true)).transpose()?,
            local: self.unix_socket.is_some(),
            answered: RefCell::default(),
        });
        Ok(Rc::new(move |request| boxed(send(clients.clone(), request))))
    }

    fn client(&self, proxied: bool) -> Result<reqwest::Client> {
        let redirects = if self.follow_redirects { reqwest::redirect::Policy::limited(REDIRECTS) } else { reqwest::redirect::Policy::none() };
        let mut builder = reqwest::Client::builder().user_agent(USER_AGENT).redirect(redirects).referer(false).http1_max_headers(RESPONSE_HEADERS);
        if !proxied {
            builder = builder.no_proxy();
        }
        if let Some(path) = &self.unix_socket {
            builder = builder.unix_socket(path.as_path());
        }
        #[cfg(feature = "web")]
        {
            for pem in &self.extra_roots {
                for certificate in reqwest::Certificate::from_pem_bundle(pem)? {
                    builder = builder.add_root_certificate(certificate);
                }
            }
            if self.insecure {
                builder = builder.danger_accept_invalid_certs(true);
            }
        }
        #[cfg(not(feature = "web"))]
        if self.insecure || !self.extra_roots.is_empty() {
            bail!("This build has no TLS");
        }
        Ok(builder.build()?)
    }
}

struct Clients {
    direct: reqwest::Client,
    proxied: Option<reqwest::Client>,
    local: bool,
    answered: RefCell<BTreeSet<String>>,
}

impl Clients {
    fn pick(&self, url: &Url) -> &reqwest::Client {
        self.proxied.as_ref().filter(|_| !is_loopback(url)).unwrap_or(&self.direct)
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

fn is_dropped(error: &Error) -> bool {
    error.downcast_ref::<FetchError>().is_some_and(|error| error.code == Some("ECONNRESET"))
}

async fn send(clients: Rc<Clients>, request: FetchRequest) -> Result<FetchResponse> {
    let signal = request.signal.unwrap_or_else(AbortSignal::never);
    signal.check()?;
    let address = parse_address(&request.url)?;
    if let Some(message) = request.refused {
        return Err(FetchError { code: None, message }.into());
    }
    let (method, body, mut headers) = (request.method, request.body.unwrap_or_default(), request.headers);
    headers.remove(header::CONTENT_LENGTH);
    if body.is_empty() && !method.is_safe() {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    }
    let (client, origin, local) = (clients.pick(&address), address.origin().ascii_serialization(), clients.local);
    let attempt = || {
        let mut builder = client.request(method.clone(), address.clone()).headers(headers.clone());
        if !body.is_empty() {
            builder = builder.body(body.clone());
        }
        builder.send()
    };
    let mut answer = signal.race(attempt()).await?.map_err(|error| failure(error, &request.url, local));
    let stale = method.is_idempotent() && clients.answered.borrow().contains(&origin);
    if stale && answer.as_ref().is_err_and(is_dropped) {
        answer = signal.race(attempt()).await?.map_err(|error| failure(error, &request.url, local));
    }
    let response = answer?;
    clients.answered.borrow_mut().insert(origin);
    let (status, headers, url) = (response.status().as_u16(), response.headers().clone(), response.url().to_string());
    let (chunks, asked) = (response.bytes_stream(), url.clone());
    let body = futures::stream::unfold(Some((chunks, signal, asked)), move |state| async move {
        let (mut chunks, signal, asked) = state?;
        match signal.race(chunks.next()).await {
            Err(reason) => Some((Err(reason), None)),
            Ok(None) => None,
            Ok(Some(Err(error))) => Some((Err(failure(error, &asked, local)), None)),
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), Some((chunks, signal, asked)))),
        }
    });
    Ok(FetchResponse::new(status, headers, url, body.boxed_local()))
}

thread_local!(static DEFAULT: RefCell<Option<Fetch>> = const { RefCell::new(None) });

/// The plain client, shared by the whole loop.
pub fn default_fetch() -> Fetch {
    DEFAULT.with_borrow_mut(|slot| slot.get_or_insert_with(|| WebClient::new().build().expect("http client")).clone())
}

pub async fn fetch(request: FetchRequest) -> Result<FetchResponse> {
    default_fetch()(request).await
}
