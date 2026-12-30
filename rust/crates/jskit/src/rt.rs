//! The event loop everything async runs on: one thread, a `LocalSet`, and run-to-completion between awaits.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use futures::FutureExt;

use crate::{Error, Result};

pub type LocalFuture<T> = futures::future::LocalBoxFuture<'static, T>;

/// Box a future, for trait methods that return a promise.
pub fn boxed<T>(future: impl Future<Output = T> + 'static) -> LocalFuture<T> {
    Box::pin(future)
}

/// A promise that already holds its value.
pub fn ready<T: 'static>(value: T) -> LocalFuture<T> {
    Box::pin(std::future::ready(value))
}

/// Run a program or a test on a fresh event loop.
pub fn run<T>(future: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("event loop");
    let local = tokio::task::LocalSet::new();
    let out = local.block_on(&runtime, future);
    runtime.shutdown_background();
    out
}

/// A task that keeps running when its handle is dropped, like an unawaited promise.
#[derive(Clone)]
pub struct Task(tokio::task::AbortHandle);

impl Task {
    pub fn cancel(&self) {
        self.0.abort();
    }

    pub fn finished(&self) -> bool {
        self.0.is_finished()
    }
}

/// `void promise`.
pub fn spawn(future: impl Future<Output = ()> + 'static) -> Task {
    Task(tokio::task::spawn_local(future).abort_handle())
}

/// Start work now and let any number of callers wait for its value, like holding on to a promise.
pub fn start<T: Clone + 'static>(future: impl Future<Output = T> + 'static) -> Deferred<T> {
    let deferred = Deferred::new();
    let settle = deferred.clone();
    spawn(async move {
        settle.settle(caught(future).await.map_or_else(|panic| Slot::Broken(panic.message()), Slot::Done));
    });
    deferred
}

fn panicked(panic: Box<dyn Any + Send>) -> Error {
    let message = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()));
    Error::msg(message.unwrap_or_else(|| "panic".to_owned()))
}

pub fn attempt<T>(work: impl FnOnce() -> T) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).map_err(panicked)
}

pub async fn caught<T>(future: impl Future<Output = T>) -> Result<T> {
    AssertUnwindSafe(future).catch_unwind().await.map_err(panicked)
}

pub struct Finally<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for Finally<F> {
    fn drop(&mut self) {
        if let Some(work) = self.0.take() {
            work();
        }
    }
}

#[must_use]
pub fn finally<F: FnOnce()>(work: F) -> Finally<F> {
    Finally(Some(work))
}

/// Run CPU-heavy or blocking work off the loop.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| Error::msg(error.to_string()))
}

pub async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

thread_local! {
    static TICKING: RefCell<Vec<Waker>> = const { RefCell::new(Vec::new()) };
}

struct NextTick;

impl Wake for NextTick {
    fn wake(self: Arc<Self>) {
        for waker in TICKING.take() {
            waker.wake();
        }
    }
}

/// Let tasks that are already runnable go first, like awaiting a zero timeout.
pub async fn tick() {
    let mut waited = false;
    std::future::poll_fn(|context| {
        if std::mem::replace(&mut waited, true) {
            return Poll::Ready(());
        }
        TICKING.with_borrow_mut(|ticking| ticking.push(context.waker().clone()));
        let next = Waker::from(Arc::new(NextTick));
        std::pin::pin!(tokio::task::yield_now()).poll(&mut Context::from_waker(&next))
    })
    .await;
}

/// `None` when the time runs out; the future is then dropped.
pub async fn within<T>(ms: u64, future: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(Duration::from_millis(ms), future).await.ok()
}

/// A timer that only `clear` stops; dropping the handle leaves it running.
#[derive(Clone)]
pub struct Timer {
    cleared: Rc<Cell<bool>>,
    task: Task,
}

impl Timer {
    pub fn clear(&self) {
        // The callback may clear its own timer; aborting then would cut the callback short at its next await.
        self.cleared.set(true);
        if !self.task.finished() {
            self.task.cancel();
        }
    }
}

pub fn set_timeout(ms: u64, callback: impl FnOnce() + 'static) -> Timer {
    let cleared = Rc::new(Cell::new(false));
    let stop = cleared.clone();
    let task = spawn(async move {
        sleep(ms).await;
        if !stop.get() {
            callback();
        }
    });
    Timer { cleared, task }
}

pub fn set_interval(ms: u64, mut callback: impl FnMut() + 'static) -> Timer {
    let cleared = Rc::new(Cell::new(false));
    let stop = cleared.clone();
    let task = spawn(async move {
        loop {
            sleep(ms.max(1)).await;
            if stop.get() {
                return;
            }
            let _ = attempt(&mut callback);
        }
    });
    Timer { cleared, task }
}

enum Slot<T> {
    Waiting(Vec<(u64, Waker)>),
    Done(T),
    Broken(String),
}

thread_local! {
    static WAITS: Cell<u64> = const { Cell::new(0) };
}

/// A promise with its resolver: the first `resolve` wins, every waiter gets a clone.
pub struct Deferred<T>(Rc<RefCell<Slot<T>>>);

impl<T> Clone for Deferred<T> {
    fn clone(&self) -> Self {
        Deferred(self.0.clone())
    }
}

impl<T: Clone + 'static> Default for Deferred<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone + 'static> Deferred<T> {
    pub fn new() -> Self {
        Deferred(Rc::new(RefCell::new(Slot::Waiting(Vec::new()))))
    }

    pub fn resolved(value: T) -> Self {
        Deferred(Rc::new(RefCell::new(Slot::Done(value))))
    }

    /// `true` when this call settled it.
    pub fn resolve(&self, value: T) -> bool {
        self.settle(Slot::Done(value))
    }

    fn settle(&self, outcome: Slot<T>) -> bool {
        let wakers = {
            let mut slot = self.0.borrow_mut();
            let Slot::Waiting(wakers) = &mut *slot else { return false };
            let wakers = std::mem::take(wakers);
            *slot = outcome;
            wakers
        };
        for (_, waker) in wakers {
            waker.wake();
        }
        true
    }

    pub fn settled(&self) -> bool {
        !matches!(&*self.0.borrow(), Slot::Waiting(_))
    }

    pub fn peek(&self) -> Option<T> {
        match &*self.0.borrow() {
            Slot::Done(value) => Some(value.clone()),
            Slot::Waiting(_) | Slot::Broken(_) => None,
        }
    }

    pub fn wait(&self) -> Wait<T> {
        let id = WAITS.get();
        WAITS.set(id + 1);
        Wait { on: self.clone(), id }
    }

    pub async fn ended(&self) {
        let _ = caught(self.wait()).await;
    }

    /// The same promise object, for `if (this.reloading === run)`.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

pub struct Wait<T> {
    on: Deferred<T>,
    id: u64,
}

impl<T: Clone + 'static> Future for Wait<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<T> {
        let mut slot = self.on.0.borrow_mut();
        let broken = match &mut *slot {
            Slot::Done(value) => return Poll::Ready(value.clone()),
            Slot::Waiting(wakers) => {
                match wakers.iter_mut().find(|(id, _)| *id == self.id) {
                    Some((_, waker)) => waker.clone_from(context.waker()),
                    None => wakers.push((self.id, context.waker().clone())),
                }
                return Poll::Pending;
            }
            Slot::Broken(message) => message.clone(),
        };
        drop(slot);
        resume_unwind(Box::new(broken))
    }
}

impl<T> Drop for Wait<T> {
    fn drop(&mut self) {
        let waker = match self.on.0.try_borrow_mut().as_deref_mut() {
            Ok(Slot::Waiting(wakers)) => wakers.iter().position(|(id, _)| *id == self.id).map(|at| wakers.remove(at)),
            _ => None,
        };
        drop(waker);
    }
}

/// Callbacks kept in the order they were added. `emit` works on a copy, so a listener may add or remove listeners.
pub struct Listeners<E: ?Sized>(Rc<RefCell<ListenerList<E>>>);

type Listener<E> = Rc<dyn Fn(&E)>;

struct ListenerList<E: ?Sized> {
    next: u64,
    items: Vec<(u64, Listener<E>)>,
}

impl<E: ?Sized + 'static> Default for Listeners<E> {
    fn default() -> Self {
        Listeners(Rc::new(RefCell::new(ListenerList { next: 0, items: Vec::new() })))
    }
}

impl<E: ?Sized> Clone for Listeners<E> {
    fn clone(&self) -> Self {
        Listeners(self.0.clone())
    }
}

/// Undo of a registration. Dropping it does nothing, as with a JavaScript unsubscribe function nobody calls.
pub type Unsubscribe = Rc<dyn Fn()>;

impl<E: ?Sized + 'static> Listeners<E> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&self, listener: impl Fn(&E) + 'static) -> Unsubscribe {
        let mut list = self.0.borrow_mut();
        list.next += 1;
        let id = list.next;
        list.items.push((id, Rc::new(listener)));
        let weak: Weak<_> = Rc::downgrade(&self.0);
        Rc::new(move || {
            if let Some(list) = weak.upgrade() {
                let removed = {
                    let mut list = list.borrow_mut();
                    list.items.iter().position(|(own, _)| *own == id).map(|at| list.items.remove(at))
                };
                drop(removed);
            }
        })
    }

    pub fn emit(&self, event: &E) {
        let items: Vec<_> = self.0.borrow().items.clone();
        for (id, listener) in items {
            if self.0.borrow().items.iter().any(|(own, _)| *own == id) {
                listener(event);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.0.borrow().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        let items = std::mem::take(&mut self.0.borrow_mut().items);
        drop(items);
    }
}

/// A `DOMException`: `name` tells an abort (`AbortError`) from a timeout (`TimeoutError`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomError {
    pub name: &'static str,
    pub message: String,
}

impl DomError {
    pub fn aborted(message: &str) -> Error {
        DomError { name: "AbortError", message: message.to_owned() }.into()
    }

    pub fn timed_out(message: &str) -> Error {
        DomError { name: "TimeoutError", message: message.to_owned() }.into()
    }
}

impl std::fmt::Display for DomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DomError {}

#[derive(Clone)]
pub struct AbortController {
    pub signal: AbortSignal,
}

#[derive(Clone)]
pub struct AbortSignal {
    reason: Deferred<Error>,
    listeners: Listeners<()>,
    _sources: Rc<Sources>,
}

#[derive(Default)]
struct Sources(Vec<Unsubscribe>);

impl Drop for Sources {
    fn drop(&mut self) {
        for unsubscribe in &self.0 {
            unsubscribe();
        }
    }
}

impl Default for AbortController {
    fn default() -> Self {
        Self::new()
    }
}

impl AbortController {
    pub fn new() -> Self {
        AbortController { signal: AbortSignal { reason: Deferred::new(), listeners: Listeners::new(), _sources: Rc::default() } }
    }

    pub fn abort(&self) {
        self.abort_with(DomError::aborted("The operation was aborted."));
    }

    pub fn abort_with(&self, reason: Error) {
        if self.signal.reason.resolve(reason) {
            self.signal.listeners.emit(&());
            self.signal.listeners.clear();
        }
    }
}

impl AbortSignal {
    /// A signal nobody aborts.
    pub fn never() -> Self {
        AbortController::new().signal
    }

    pub fn timeout(ms: u64) -> Self {
        let controller = AbortController::new();
        let signal = controller.signal.clone();
        set_timeout(ms, move || controller.abort_with(DomError::timed_out("The operation timed out.")));
        signal
    }

    pub fn any(signals: impl IntoIterator<Item = AbortSignal>) -> Self {
        let AbortSignal { reason, listeners, .. } = AbortSignal::never();
        let follow = |signal: AbortSignal| {
            let (from, reason, listeners) = (Rc::downgrade(&signal.reason.0), Rc::downgrade(&reason.0), Rc::downgrade(&listeners.0));
            signal.on_abort(move || {
                let (Some(reason), Some(listeners)) = (reason.upgrade(), listeners.upgrade()) else { return };
                let why = from.upgrade().and_then(|from| Deferred(from).peek());
                let signal = AbortSignal { reason: Deferred(reason), listeners: Listeners(listeners), _sources: Rc::default() };
                AbortController { signal }.abort_with(why.unwrap_or_else(|| DomError::aborted("The operation was aborted.")));
            })
        };
        let sources = Rc::new(Sources(signals.into_iter().map(follow).collect()));
        AbortSignal { reason, listeners, _sources: sources }
    }

    pub fn aborted(&self) -> bool {
        self.reason.settled()
    }

    pub fn reason(&self) -> Option<Error> {
        self.reason.peek()
    }

    pub fn check(&self) -> Result<()> {
        self.reason().map_or(Ok(()), Err)
    }

    /// Runs at once when the signal is already aborted; `addEventListener` alone would stay silent then, so check `aborted` first where that matters.
    pub fn on_abort(&self, callback: impl FnOnce() + 'static) -> Unsubscribe {
        if self.aborted() {
            callback();
            return Rc::new(|| {});
        }
        let once = RefCell::new(Some(callback));
        self.listeners.add(move |()| {
            let callback = once.borrow_mut().take();
            if let Some(callback) = callback {
                callback();
            }
        })
    }

    pub async fn cancelled(&self) -> Error {
        self.reason.wait().await
    }

    /// `Err` with the abort reason when the signal goes first; the future is then dropped.
    pub async fn race<T>(&self, future: impl Future<Output = T>) -> Result<T> {
        let future = std::pin::pin!(future);
        let cancelled = std::pin::pin!(self.cancelled());
        match futures::future::select(cancelled, future).await {
            futures::future::Either::Left((reason, _)) => Err(reason),
            futures::future::Either::Right((value, _)) => Ok(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_promise_settles_every_waiter_once() {
        run(async {
            let deferred = Deferred::new();
            let (first, second) = (deferred.wait(), deferred.wait());
            assert!(deferred.resolve(3));
            assert!(!deferred.resolve(4));
            assert_eq!(first.await + second.await + deferred.wait().await, 9);
        });
    }

    #[test]
    fn started_work_runs_without_a_waiter() {
        run(async {
            let seen = Rc::new(Cell::new(0));
            let own = seen.clone();
            drop(start(async move { own.set(1) }));
            sleep(5).await;
            assert_eq!(seen.get(), 1);
        });
    }

    #[test]
    fn cleared_timers_stay_silent() {
        run(async {
            let count = Rc::new(Cell::new(0));
            let own = count.clone();
            let timer = set_interval(2, move || own.set(own.get() + 1));
            let own = count.clone();
            drop(set_timeout(1, move || own.set(own.get() + 100)));
            sleep(15).await;
            timer.clear();
            let after = count.get();
            assert!(after > 100);
            sleep(10).await;
            assert_eq!(count.get(), after);
        });
    }

    #[test]
    fn aborting_wakes_and_calls_listeners() {
        run(async {
            let controller = AbortController::new();
            let called = Rc::new(Cell::new(0));
            let own = called.clone();
            controller.signal.on_abort(move || own.set(own.get() + 1));
            let own = called.clone();
            let undo = controller.signal.on_abort(move || own.set(own.get() + 10));
            undo();
            let any = AbortSignal::any([AbortSignal::never(), controller.signal.clone()]);
            controller.abort();
            controller.abort();
            assert_eq!(called.get(), 1);
            assert!(any.aborted());
            assert!(controller.signal.race(std::future::pending::<()>()).await.is_err());
        });
    }
}
