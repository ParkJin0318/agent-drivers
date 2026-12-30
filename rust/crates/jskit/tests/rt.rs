#![cfg(feature = "rt")]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use jskit::rt::{self, AbortController, AbortSignal, Deferred};

#[test]
fn ticking_tasks_come_back_in_the_order_they_left() {
    let order = rt::run(async {
        let order = Rc::new(RefCell::new(Vec::new()));
        for name in ["first", "second", "third"] {
            let order = order.clone();
            rt::spawn(async move {
                for round in 0..3 {
                    rt::tick().await;
                    order.borrow_mut().push(format!("{name} {round}"));
                }
            });
        }
        rt::sleep(5).await;
        order.take()
    });
    let expected: Vec<String> = (0..3).flat_map(|round| ["first", "second", "third"].map(|name| format!("{name} {round}"))).collect();
    assert_eq!(order, expected);
}

#[test]
fn a_ticking_task_does_not_hold_up_timers() {
    let ticks = rt::run(async {
        let ticks = Rc::new(RefCell::new(0));
        let counted = ticks.clone();
        let ticking = rt::spawn(async move {
            loop {
                rt::tick().await;
                *counted.borrow_mut() += 1;
            }
        });
        rt::sleep(20).await;
        ticking.cancel();
        *ticks.borrow()
    });
    assert!(ticks > 0);
}

#[test]
fn 시작한_일이_패닉하면_기다리던_쪽도_함께_끝난다() {
    rt::run(async {
        let started: Deferred<i32> = rt::start(async {
            rt::tick().await;
            panic!("읽다가 멈춤")
        });
        let waited = rt::within(500, rt::caught(started.wait())).await.expect("기다리는 쪽이 매달리지 않는다");
        assert_eq!(waited.unwrap_err().message(), "읽다가 멈춤");
        assert!(started.settled() && started.peek().is_none());
        assert!(rt::within(500, started.ended()).await.is_some());
    });
}

#[test]
fn 되풀이_타이머는_한_번_패닉해도_계속_돈다() {
    rt::run(async {
        let count = Rc::new(Cell::new(0));
        let own = count.clone();
        let timer = rt::set_interval(1, move || {
            own.set(own.get() + 1);
            assert_ne!(own.get(), 1, "첫 번째만 실패");
        });
        rt::sleep(30).await;
        timer.clear();
        assert!(count.get() > 1);
    });
}

#[test]
fn 마무리는_패닉과_취소에도_돈다() {
    rt::run(async {
        let count = Rc::new(Cell::new(0));
        let work = |wait: u64| {
            let own = count.clone();
            async move {
                let _finally = rt::finally(move || own.set(own.get() + 1));
                rt::sleep(wait).await;
                assert!(wait == 0, "실패");
            }
        };
        assert!(rt::caught(work(0)).await.is_ok());
        assert!(rt::caught(work(1)).await.is_err());
        assert!(rt::within(1, work(10_000)).await.is_none());
        assert_eq!(count.get(), 3);
    });
}

struct Told(Rc<Cell<u32>>);

impl Drop for Told {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn 아무도_끊지_않은_신호에서_갈라진_신호는_남지_않는다() {
    rt::run(async {
        let outer = AbortController::new();
        let freed = Rc::new(Cell::new(0));
        for _ in 0..10 {
            let derived = AbortSignal::any([outer.signal.clone(), AbortSignal::never()]);
            let told = Told(freed.clone());
            derived.on_abort(move || drop(told));
        }
        assert_eq!(freed.get(), 10);
        let derived = AbortSignal::any([outer.signal.clone()]);
        outer.abort();
        assert_eq!(derived.reason().unwrap().message(), "The operation was aborted.");
    });
}

#[test]
fn 그만_기다린_쪽은_약속에_남지_않는다() {
    rt::run(async {
        let never: Deferred<()> = Deferred::new();
        let freed = Rc::new(Cell::new(0));
        for _ in 0..10 {
            let (never, told) = (never.clone(), Told(freed.clone()));
            let waiting = rt::spawn(async move {
                never.wait().await;
                drop(told);
            });
            rt::tick().await;
            waiting.cancel();
        }
        rt::sleep(2).await;
        assert_eq!(freed.get(), 10);
        let (first, second) = (never.wait(), never.wait());
        assert!(rt::within(1, first).await.is_none());
        never.resolve(());
        assert!(rt::within(500, second).await.is_some());
    });
}
