use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::channel::mpsc;
use futures::stream::{LocalBoxStream, Stream};
use futures::{FutureExt, StreamExt};
use jskit::rt::{AbortController, AbortSignal};
use jskit::{Error, Result};

pub type BodyStream = LocalBoxStream<'static, Result<Bytes>>;

pub fn once(bytes: impl Into<Bytes>) -> BodyStream {
    futures::stream::iter([Ok(bytes.into())]).boxed_local()
}

/// The writing end of a streamed body; `cancelled` tells when the reader went away.
#[derive(Clone)]
pub struct BodySender {
    queue: Rc<RefCell<Option<mpsc::UnboundedSender<Result<Bytes>>>>>,
    cancelled: AbortSignal,
}

impl BodySender {
    /// `false` once the body is closed or the reader went away.
    pub fn send(&self, chunk: impl Into<Bytes>) -> bool {
        self.queue.borrow().as_ref().is_some_and(|queue| queue.unbounded_send(Ok(chunk.into())).is_ok())
    }

    pub fn close(&self) {
        self.queue.borrow_mut().take();
    }

    pub fn fail(&self, error: Error) {
        if let Some(queue) = self.queue.borrow_mut().take() {
            let _ = queue.unbounded_send(Err(error));
        }
    }

    pub fn open(&self) -> bool {
        self.queue.borrow().as_ref().is_some_and(|queue| !queue.is_closed())
    }

    /// Aborts when the reader goes away before the body ends.
    pub fn cancelled(&self) -> AbortSignal {
        self.cancelled.clone()
    }
}

struct Channel {
    queue: mpsc::UnboundedReceiver<Result<Bytes>>,
    sender: Rc<RefCell<Option<mpsc::UnboundedSender<Result<Bytes>>>>>,
    cancel: AbortController,
    ended: Cell<bool>,
}

impl Stream for Channel {
    type Item = Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = self.queue.poll_next_unpin(context);
        if matches!(next, Poll::Ready(None)) {
            self.ended.set(true);
        }
        next
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        if self.ended.get() {
            return;
        }
        let closed = self.sender.try_borrow_mut().map(|mut sender| sender.take().is_none()).unwrap_or(false);
        if !closed || self.queue.next().now_or_never().flatten().is_some() {
            self.cancel.abort();
        }
    }
}

pub fn body_channel() -> (BodySender, BodyStream) {
    let (queue, receiver) = mpsc::unbounded();
    let queue = Rc::new(RefCell::new(Some(queue)));
    let cancel = AbortController::new();
    let sender = BodySender { queue: queue.clone(), cancelled: cancel.signal.clone() };
    (sender, Channel { queue: receiver, sender: queue, cancel, ended: Cell::new(false) }.boxed_local())
}
