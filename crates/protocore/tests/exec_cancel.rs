// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cancellation is delivered once per request, the way `Task.cancel()`
//! throws one `CancelledError` into the current `await`.

#[path = "ports/fake.rs"]
mod fake;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;

use fake::{HostTask, OnCancel, pending_with_probe, poll_once};
use futures::future::BoxFuture;
use protocore::exec::cancel::{
    CancelSignal, Cancelled, Detach, cancellable, cancellable_task, shield,
};
use protocore::exec::clock::{ManualTimer, sleep};
use protocore::ports::{PortError, PortFuture, native};

#[test]
fn a_request_is_consumed_by_the_first_await_and_only_by_it() {
    let sig = CancelSignal::new();
    sig.request();
    assert_eq!(sig.pending(), 1);

    let (inner, dropped) = pending_with_probe();
    let mut first = Box::pin(cancellable(&sig, inner));
    assert_eq!(poll_once(&mut first), Poll::Ready(Err(Cancelled)));
    assert!(
        dropped.load(Ordering::SeqCst),
        "the native future is dropped before the await returns"
    );
    assert_eq!(sig.pending(), 0);

    // The next await is not cancelled: nothing sticks.
    let (inner, dropped) = pending_with_probe();
    let mut second = Box::pin(cancellable(&sig, inner));
    assert_eq!(poll_once(&mut second), Poll::Pending);
    assert!(!dropped.load(Ordering::SeqCst));
}

#[test]
fn an_operation_that_does_not_suspend_finishes_and_leaves_the_request_pending() {
    // asyncio throws the pending cancellation at the next suspension, not
    // into an await that completes without one.
    let sig = CancelSignal::new();
    sig.request();
    let mut ready = Box::pin(cancellable(&sig, async { 7 }));
    assert_eq!(poll_once(&mut ready), Poll::Ready(Ok(7)));
    assert_eq!(sig.pending(), 1);
    let (inner, _) = pending_with_probe();
    let mut next = Box::pin(cancellable(&sig, inner));
    assert_eq!(poll_once(&mut next), Poll::Ready(Err(Cancelled)));
}

#[test]
fn a_request_while_waiting_is_delivered_to_that_await() {
    let sig = CancelSignal::new();
    let (inner, dropped) = pending_with_probe();
    let mut waiting = Box::pin(cancellable(&sig, inner));
    assert_eq!(poll_once(&mut waiting), Poll::Pending);
    sig.request();
    assert_eq!(poll_once(&mut waiting), Poll::Ready(Err(Cancelled)));
    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn two_requests_cancel_two_awaits() {
    let sig = CancelSignal::new();
    sig.request();
    sig.request();
    for _ in 0..2 {
        let (inner, _) = pending_with_probe();
        let mut fut = Box::pin(cancellable(&sig, inner));
        assert_eq!(poll_once(&mut fut), Poll::Ready(Err(Cancelled)));
    }
    let (inner, _) = pending_with_probe();
    let mut third = Box::pin(cancellable(&sig, inner));
    assert_eq!(poll_once(&mut third), Poll::Pending);
}

#[test]
fn every_drive_starts_without_a_request() {
    let first = CancelSignal::new();
    first.request();
    let second = CancelSignal::new();
    assert_eq!(second.pending(), 0);
}

#[test]
fn a_host_task_is_cancelled_and_awaited_before_the_await_ends() {
    let timer = ManualTimer::new();
    let teardown: BoxFuture<'static, ()> = Box::pin(sleep(&timer, Duration::from_secs(1)));
    let (task, _finish, seen) = HostTask::with_teardown(1, OnCancel::Raise, teardown);
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(&sig, task));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    // Interrupted, but its `finally` has not finished: the await waits.
    assert!(poll_once(&mut waiting).is_pending());
    assert_eq!(seen.interrupts.load(Ordering::SeqCst), 1);
    assert!(!seen.finally_ran.load(Ordering::SeqCst));
    timer.advance(Duration::from_secs(1));
    match poll_once(&mut waiting) {
        Poll::Ready(Err(Cancelled)) => {}
        other => panic!("expected Cancelled, got {other:?}"),
    }
    assert!(seen.finally_ran.load(Ordering::SeqCst));
}

#[test]
fn a_swallowed_cancellation_gives_the_value_and_the_turn_goes_on() {
    let (task, _finish, _) = HostTask::new(1, OnCancel::Swallow(42));
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(&sig, task));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    match poll_once(&mut waiting) {
        Poll::Ready(Ok(Ok(42))) => {}
        other => panic!("expected the swallowed value, got {other:?}"),
    }
    assert_eq!(sig.pending(), 0);
}

#[test]
fn an_error_raised_while_winding_down_replaces_the_cancellation() {
    let (task, _finish, _) = HostTask::new(1, OnCancel::RaiseOther);
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(&sig, task));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    match poll_once(&mut waiting) {
        Poll::Ready(Ok(Err(PortError::Exception(raised)))) => {
            assert!(raised.is_instance("builtins.RuntimeError"));
        }
        other => panic!("expected the teardown's error, got {other:?}"),
    }
}

#[test]
fn a_further_request_while_winding_down_is_delivered_to_the_task_too() {
    let timer = ManualTimer::new();
    let teardown: BoxFuture<'static, ()> = Box::pin(sleep(&timer, Duration::from_secs(1)));
    let (task, _finish, seen) = HostTask::with_teardown(1, OnCancel::Raise, teardown);
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(&sig, task));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(poll_once(&mut waiting).is_pending());
    assert_eq!(seen.interrupts.load(Ordering::SeqCst), 2);
    assert_eq!(sig.pending(), 0);
    timer.advance(Duration::from_secs(1));
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
}

#[test]
fn a_host_task_that_finishes_on_its_own_is_its_outcome() {
    let (task, finish, seen) = HostTask::new(5, OnCancel::Raise);
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(&sig, task));
    assert!(poll_once(&mut waiting).is_pending());
    finish.store(true, Ordering::SeqCst);
    assert!(matches!(poll_once(&mut waiting), Poll::Ready(Ok(Ok(5)))));
    assert_eq!(seen.interrupts.load(Ordering::SeqCst), 0);
}

#[test]
fn a_native_port_call_ends_cancelled_when_interrupted() {
    let sig = CancelSignal::new();
    let call: PortFuture<'static, i32> =
        native(async { futures::future::pending::<Result<i32, PortError>>().await });
    let mut waiting = Box::pin(cancellable_task(&sig, call));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
}

struct Kept(tokio::sync::mpsc::UnboundedSender<BoxFuture<'static, ()>>);

impl Detach for Kept {
    fn detach(&self, work: BoxFuture<'static, ()>) {
        self.0.send(work).expect("the test keeps the receiver");
    }
}

#[test]
fn a_shielded_operation_keeps_running_after_the_cancellation() {
    let timer = ManualTimer::new();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let work = {
        let sleeping = sleep(&timer, Duration::from_secs(1));
        async move {
            sleeping.await;
            flag.store(true, Ordering::SeqCst);
        }
    };
    let sig = CancelSignal::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    let mut waiting = Box::pin(shield(&sig, &kept, work));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
    drop(waiting);
    let mut detached = rx.try_recv().expect("the work was handed over");
    assert!(poll_once(&mut detached).is_pending());
    timer.advance(Duration::from_secs(1));
    assert!(poll_once(&mut detached).is_ready());
    assert!(
        done.load(Ordering::SeqCst),
        "the shielded work finished on its own"
    );
}

#[test]
fn a_request_pending_when_a_shield_begins_is_the_shields_and_the_work_still_runs() {
    // `await shield(ensure_future(work))` always suspends: the task has not
    // run yet, so a cancellation pending at that await is thrown into it,
    // and the task runs on.
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = ran.clone();
    let work = async move {
        flag.store(true, Ordering::SeqCst);
    };
    let sig = CancelSignal::new();
    sig.request();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    let mut waiting = Box::pin(shield(&sig, &kept, work));
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
    assert_eq!(sig.pending(), 0);
    assert!(!ran.load(Ordering::SeqCst), "started where it is kept");
    drop(waiting);
    let mut detached = rx.try_recv().expect("the work was handed over");
    assert!(poll_once(&mut detached).is_ready());
    assert!(ran.load(Ordering::SeqCst));
}

#[test]
fn a_shielded_operation_is_a_task_of_its_own_from_the_start() {
    use protocore::exec::join::current_branch;
    let timer = ManualTimer::new();
    let sig = Arc::new(CancelSignal::new());
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let work = {
        let (sig, seen) = (sig.clone(), seen.clone());
        let sleeping = sleep(&timer, Duration::from_secs(1));
        async move {
            if current_branch().is_some() {
                seen.fetch_add(1, Ordering::SeqCst);
            }
            // A cancellable await on the drive's own signal, inside the
            // shield: the drive's cancellation is the shield's to take.
            cancellable(&sig, sleeping).await
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    let mut waiting = Box::pin(shield(&sig, &kept, work));
    assert!(poll_once(&mut waiting).is_pending());
    assert_eq!(seen.load(Ordering::SeqCst), 1, "polled as a branch");
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
    assert_eq!(sig.pending(), 0, "the shield's await took the request");
    drop(waiting);
    let mut detached = rx.try_recv().expect("the work was handed over");
    sig.request();
    assert!(
        poll_once(&mut detached).is_pending(),
        "the shielded work was cancelled"
    );
    assert_eq!(sig.pending(), 1);
    timer.advance(Duration::from_secs(1));
    assert!(poll_once(&mut detached).is_ready());
}

/// An operation that stops by a cancellation signal of its own, as the
/// session compaction's summariser calls do: interrupting it requests its
/// signal, and the cancellable await inside it takes that request.
struct OnOwnSignal {
    sig: Arc<CancelSignal>,
    work: BoxFuture<'static, Result<(), Cancelled>>,
}

impl OnOwnSignal {
    fn waiting_forever() -> Self {
        let sig = Arc::new(CancelSignal::new());
        let own = sig.clone();
        Self {
            sig,
            work: Box::pin(
                async move { cancellable(&own, futures::future::pending::<()>()).await },
            ),
        }
    }
}

impl std::future::Future for OnOwnSignal {
    type Output = Result<(), Cancelled>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Self::Output> {
        self.work.as_mut().poll(cx)
    }
}

impl protocore::exec::cancel::Interruptible for OnOwnSignal {
    fn interrupt(self: std::pin::Pin<&mut Self>) {
        self.sig.request();
    }
}

#[test]
fn a_timeout_inside_shielded_work_still_fires() {
    use protocore::exec::timeout::{Timed, timeout_task};
    // `asyncio.wait_for` inside the task `asyncio.shield` keeps: only the
    // drive's cancellation is not for that task; the cancellation the
    // timeout delivers to the operation it times is.
    let timer = ManualTimer::new();
    let work = timeout_task(
        &timer,
        Duration::from_secs(1),
        OnOwnSignal::waiting_forever(),
    );
    let sig = CancelSignal::new();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    let mut waiting = Box::pin(shield(&sig, &kept, work));
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    match poll_once(&mut waiting) {
        Poll::Ready(Ok(Timed::Elapsed)) => {}
        Poll::Ready(other) => panic!("expected the timeout, got {other:?}"),
        Poll::Pending => panic!("the timeout inside the shielded work never fired"),
    }
}

#[test]
fn shielded_work_takes_requests_of_a_signal_other_than_the_drives() {
    let drive = CancelSignal::new();
    let other = Arc::new(CancelSignal::new());
    other.request();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    let seen = other.clone();
    let mut waiting = Box::pin(shield(&drive, &kept, async move {
        (seen.pending(), seen.try_take())
    }));
    match poll_once(&mut waiting) {
        Poll::Ready(Ok((pending, took))) => {
            assert_eq!(pending, 1);
            assert!(took, "a request of another signal was hidden");
        }
        other => panic!("expected the work's value, got {other:?}"),
    }
    assert_eq!(other.pending(), 0);
}

#[tokio::test]
async fn a_request_from_another_thread_wakes_the_await() {
    let sig = Arc::new(CancelSignal::new());
    let other = sig.clone();
    let requester = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        other.request();
    });
    let outcome = cancellable(&sig, futures::future::pending::<()>()).await;
    assert_eq!(outcome, Err(Cancelled));
    requester.join().unwrap();
}

#[test]
fn once_suspended_a_request_found_on_resumption_wins_over_the_value() {
    // asyncio: the future completed, then `task.cancel()` came before the
    // task resumed — `CancelledError` is thrown, the result is lost.
    let sig = CancelSignal::new();
    let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = ready.clone();
    let inner = futures::future::poll_fn(move |_| {
        if flag.load(Ordering::SeqCst) {
            Poll::Ready(3)
        } else {
            Poll::Pending
        }
    });
    let mut waiting = Box::pin(cancellable(&sig, inner));
    assert_eq!(poll_once(&mut waiting), Poll::Pending);
    ready.store(true, Ordering::SeqCst);
    sig.request();
    assert_eq!(poll_once(&mut waiting), Poll::Ready(Err(Cancelled)));
    assert_eq!(sig.pending(), 0);
}

#[test]
fn a_host_task_done_before_the_request_is_not_interrupted_and_the_await_is_cancelled() {
    let (task, finish, seen) = HostTask::new(5, OnCancel::Swallow(9));
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(&sig, task));
    assert!(poll_once(&mut waiting).is_pending());
    finish.store(true, Ordering::SeqCst);
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
    assert_eq!(
        seen.interrupts.load(Ordering::SeqCst),
        0,
        "a finished task is not cancelled"
    );
}
