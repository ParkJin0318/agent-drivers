use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, header};
use http_body::{Body, Frame, SizeHint};
use jskit::json;
use jskit::rt::{AbortController, DomError};
use serde::Serialize;

use crate::body::BodyStream;

pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub(crate) body: ResponseBody,
}

pub(crate) enum ResponseBody {
    Empty,
    Full(Bytes),
    Stream(BodyStream),
}

impl Response {
    pub fn empty(status: u16) -> Self {
        Response { status, headers: HeaderMap::new(), body: ResponseBody::Empty }
    }

    pub fn bytes(status: u16, body: impl Into<Bytes>) -> Self {
        Response { status, headers: HeaderMap::new(), body: ResponseBody::Full(body.into()) }
    }

    pub fn text(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        if body.is_empty() {
            return Self::empty(status);
        }
        Self::bytes(status, body).with(header::CONTENT_TYPE, "text/plain;charset=utf-8")
    }

    pub fn json<T: Serialize + ?Sized>(status: u16, body: &T) -> Self {
        Self::bytes(status, json::stringify(body)).with(header::CONTENT_TYPE, "application/json;charset=utf-8")
    }

    pub fn stream(status: u16, body: BodyStream) -> Self {
        Response { status, headers: HeaderMap::new(), body: ResponseBody::Stream(body) }
    }

    /// Set a header; a value that cannot be a header is left out.
    pub fn with(mut self, name: impl TryInto<HeaderName>, value: &str) -> Self {
        self.set(name, value);
        self
    }

    pub fn set(&mut self, name: impl TryInto<HeaderName>, value: &str) {
        if let (Ok(name), Ok(value)) = (name.try_into(), HeaderValue::from_bytes(value.as_bytes())) {
            self.headers.insert(name, value);
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        crate::header_text(&self.headers, name)
    }

    pub fn is_stream(&self) -> bool {
        matches!(self.body, ResponseBody::Stream(_))
    }

    pub fn into_stream(self) -> BodyStream {
        match self.body {
            ResponseBody::Empty => futures::stream::empty().boxed_local(),
            ResponseBody::Full(bytes) => crate::body::once(bytes),
            ResponseBody::Stream(stream) => stream,
        }
    }

    /// Read the whole body, for calling a handler without a connection.
    pub async fn read(self) -> jskit::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut stream = self.into_stream();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    pub async fn read_text(self) -> jskit::Result<String> {
        Ok(String::from_utf8_lossy(&self.read().await?).into_owned())
    }
}

/// Aborts the request's signal when the connection goes away before the handler answered or before a streamed answer ended.
pub(crate) struct Hangup {
    pub(crate) controller: AbortController,
    pub(crate) done: bool,
}

impl Drop for Hangup {
    fn drop(&mut self) {
        if !self.done {
            self.controller.abort_with(DomError::aborted("The connection was closed."));
        }
    }
}

pub(crate) struct WireBody {
    pub(crate) body: ResponseBody,
    pub(crate) hangup: Hangup,
}

impl Body for WireBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = &mut *self;
        match &mut this.body {
            ResponseBody::Empty => Poll::Ready(None),
            ResponseBody::Full(bytes) => {
                let bytes = std::mem::take(bytes);
                this.body = ResponseBody::Empty;
                Poll::Ready(Some(Ok(Frame::data(bytes))))
            }
            ResponseBody::Stream(stream) => match futures::ready!(stream.poll_next_unpin(context)) {
                Some(Ok(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
                Some(Err(error)) => Poll::Ready(Some(Err(io::Error::other(error.message())))),
                None => {
                    this.hangup.done = true;
                    Poll::Ready(None)
                }
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(self.body, ResponseBody::Empty)
    }

    fn size_hint(&self) -> SizeHint {
        match &self.body {
            ResponseBody::Empty => SizeHint::with_exact(0),
            ResponseBody::Full(bytes) => SizeHint::with_exact(bytes.len() as u64),
            ResponseBody::Stream(_) => SizeHint::default(),
        }
    }
}

impl From<Infallible> for Response {
    fn from(never: Infallible) -> Self {
        match never {}
    }
}
