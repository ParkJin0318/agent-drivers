mod body;
mod fetch;
mod request;
mod response;
mod server;
mod socket;

pub use body::{BodySender, BodyStream, body_channel, once};
pub use fetch::{Fetch, FetchError, FetchRequest, FetchResponse, WebClient, default_fetch, fetch};
pub use request::Request;
pub use response::Response;
pub use server::{Address, Handler, Server, bind, handler};
pub use socket::{Message, SendStatus, SocketHandler, SocketOptions, WebSocket, connect_socket};

pub use bytes::Bytes;
pub use http::{HeaderMap, HeaderName, HeaderValue, Method, header};
pub use url::Url;

pub fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
}

pub fn header_value(text: &str) -> jskit::Result<HeaderValue> {
    HeaderValue::from_bytes(text.as_bytes()).map_err(Into::into)
}

/// The pairs as `application/x-www-form-urlencoded` text.
pub fn form_encode<K: AsRef<str>, V: AsRef<str>>(pairs: impl IntoIterator<Item = (K, V)>) -> String {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

pub(crate) fn parsed(text: &str) -> jskit::Result<jskit::Value> {
    if text.trim().is_empty() {
        jskit::bail!("Unexpected end of JSON input");
    }
    jskit::json::parse(text).ok_or_else(|| jskit::err!("Failed to parse JSON"))
}
