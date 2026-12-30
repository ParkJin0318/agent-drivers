use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bytes::Bytes;
use http::{HeaderMap, Method};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::upgrade::OnUpgrade;
use indexmap::IndexMap;
use jskit::rt::AbortSignal;
use jskit::{Result, Value, bail};
use url::Url;

use crate::server::Connections;

pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    /// Aborts when the client goes away before the answer is complete.
    pub signal: AbortSignal,
    pub(crate) body: RefCell<Option<Body>>,
    pub(crate) upgrade: RefCell<Option<OnUpgrade>>,
    pub(crate) connections: Rc<Connections>,
    pub(crate) oversized: Rc<Cell<bool>>,
}

/// The largest body a server takes; more is answered with `413`.
pub(crate) const MAX_BODY: usize = 128 * 1024 * 1024;

pub(crate) enum Body {
    Incoming(Incoming),
    Bytes(Bytes),
}

impl Request {
    /// A request made by hand, for calling a handler without a connection.
    pub fn new(method: Method, url: &str, headers: HeaderMap, body: impl Into<Bytes>) -> Result<Self> {
        Ok(Request {
            method,
            url: Url::parse(url)?,
            headers,
            signal: AbortSignal::never(),
            body: RefCell::new(Some(Body::Bytes(body.into()))),
            upgrade: RefCell::new(None),
            connections: Default::default(),
            oversized: Default::default(),
        })
    }

    pub fn path(&self) -> &str {
        self.url.path()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        crate::header_text(&self.headers, name)
    }

    pub fn query(&self, name: &str) -> Option<String> {
        self.url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
    }

    pub fn queries(&self) -> IndexMap<String, String> {
        self.url.query_pairs().into_owned().collect()
    }

    pub async fn bytes(&self) -> Result<Bytes> {
        let whole = self.bytes_within(MAX_BODY).await?;
        self.oversized.set(whole.is_none());
        let Some(whole) = whole else { bail!("Request body is too large") };
        Ok(whole)
    }

    /// Stops reading as soon as the body passes the limit; `None` then.
    pub async fn bytes_within(&self, limit: usize) -> Result<Option<Bytes>> {
        let body = self.body.borrow_mut().take();
        let mut incoming = match body {
            Some(Body::Bytes(bytes)) => return Ok((bytes.len() <= limit).then_some(bytes)),
            Some(Body::Incoming(incoming)) => incoming,
            None => bail!("Body already used"),
        };
        let mut out = Vec::new();
        while let Some(frame) = incoming.frame().await {
            if let Ok(data) = frame?.into_data() {
                if out.len() + data.len() > limit {
                    return Ok(None);
                }
                out.extend_from_slice(&data);
            }
        }
        Ok(Some(out.into()))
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
