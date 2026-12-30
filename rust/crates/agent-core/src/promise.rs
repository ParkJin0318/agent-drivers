use std::future::Future;
use std::panic::resume_unwind;
use std::task::{Context, Poll};

use futures::channel::oneshot;
use jskit::rt::{self, LocalFuture};

/// Runs at once until the first wait, and to its end even when nobody waits for the answer.
pub fn promise<T: 'static>(future: impl Future<Output = T> + 'static) -> LocalFuture<T> {
    let mut future = rt::boxed(future);
    match rt::attempt(|| future.as_mut().poll(&mut Context::from_waker(futures::task::noop_waker_ref()))) {
        Ok(Poll::Ready(value)) => return rt::ready(value),
        Ok(Poll::Pending) => {}
        Err(panic) => return rt::boxed(async move { resume_unwind(Box::new(panic.message())) }),
    }
    let (send, receive) = oneshot::channel();
    rt::spawn(async move {
        let _ = send.send(rt::caught(future).await);
    });
    rt::boxed(async move {
        match receive.await {
            Ok(Ok(value)) => value,
            Ok(Err(panic)) => resume_unwind(Box::new(panic.message())),
            Err(_) => std::future::pending().await,
        }
    })
}

pub fn run_now(future: impl Future<Output = ()> + 'static) {
    drop(promise(future));
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn 첫_기다림까지_바로_돌고_버려도_끝까지_간다() {
        rt::run(async {
            let seen = Rc::new(RefCell::new(Vec::new()));
            let log = seen.clone();
            run_now(async move {
                log.borrow_mut().push("시작");
                rt::sleep(1).await;
                log.borrow_mut().push("끝");
            });
            assert_eq!(*seen.borrow(), ["시작"]);
            rt::sleep(20).await;
            assert_eq!(*seen.borrow(), ["시작", "끝"]);
            assert_eq!(promise(async { 7 }).await, 7);
        });
    }

    #[test]
    fn 패닉은_부른_쪽이_아니라_기다리는_쪽에_간다() {
        rt::run(async {
            let at_once = promise(async { panic!("시작하자마자") });
            let later = promise(async {
                rt::sleep(1).await;
                panic!("나중에")
            });
            for (failing, message) in [(at_once, "시작하자마자"), (later, "나중에")] {
                let failing: LocalFuture<()> = failing;
                let caught = rt::within(1_000, rt::caught(failing)).await.expect("기다림이 끝나야 한다");
                assert_eq!(caught.unwrap_err().message(), message);
            }
        });
    }
}
