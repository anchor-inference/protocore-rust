// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Timeouts cancel the operation and wait for it before they fail, as
//! `asyncio.wait_for` does on Python 3.12.

#[path = "ports/fake.rs"]
mod fake;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use fake::{HostTask, OnCancel, pending_with_probe, poll_once};
use futures::future::BoxFuture;
use protocore::exec::cancel::{CancelSignal, Cancelled, cancellable_task};
use protocore::exec::clock::{ManualTimer, TokioTimer, sleep};
use protocore::exec::timeout::{Elapsed, Timed, timeout, timeout_task};
use protocore::ports::PortError;

#[test]
fn a_native_operation_is_dropped_when_the_time_is_up() {
    let timer = ManualTimer::new();
    let (inner, dropped) = pending_with_probe();
    let mut waiting = Box::pin(timeout(&timer, Duration::from_secs(3), inner));
    assert_eq!(poll_once(&mut waiting), Poll::Pending);
    timer.advance(Duration::from_secs(2));
    assert_eq!(poll_once(&mut waiting), Poll::Pending);
    timer.advance(Duration::from_secs(1));
    assert_eq!(poll_once(&mut waiting), Poll::Ready(Err(Elapsed)));
    assert!(
        dropped.load(Ordering::SeqCst),
        "cancelled and gone before the TimeoutError"
    );
}

#[test]
fn an_operation_ready_at_the_deadline_wins() {
    let timer = ManualTimer::new();
    let sleeper = sleep(&timer, Duration::from_secs(1));
    let mut waiting = Box::pin(timeout(&timer, Duration::from_secs(1), async move {
        sleeper.await;
        9
    }));
    assert_eq!(poll_once(&mut waiting), Poll::Pending);
    timer.advance(Duration::from_secs(1));
    assert_eq!(poll_once(&mut waiting), Poll::Ready(Ok(9)));
}

#[test]
fn a_zero_delay_does_not_start_the_operation() {
    let timer = ManualTimer::new();
    let polled = Arc::new(AtomicUsize::new(0));
    let seen = polled.clone();
    let mut waiting = Box::pin(timeout(&timer, Duration::ZERO, async move {
        seen.fetch_add(1, Ordering::SeqCst);
        1
    }));
    assert_eq!(poll_once(&mut waiting), Poll::Ready(Err(Elapsed)));
    assert_eq!(polled.load(Ordering::SeqCst), 0);
}

#[test]
fn a_host_task_is_cancelled_and_awaited_then_the_wait_times_out() {
    let timer = ManualTimer::new();
    let teardown: BoxFuture<'static, ()> = Box::pin(sleep(&timer, Duration::from_secs(5)));
    let (task, _finish, seen) = HostTask::with_teardown(1, OnCancel::Raise, teardown);
    let mut waiting = timeout_task(&timer, Duration::from_secs(1), task);
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    // The time is up; the task is winding down and the wait waits for it.
    assert!(poll_once(&mut waiting).is_pending());
    assert_eq!(seen.interrupts.load(Ordering::SeqCst), 1);
    timer.advance(Duration::from_secs(5));
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Timed::Elapsed)
    ));
    assert!(seen.finally_ran.load(Ordering::SeqCst));
}

#[test]
fn a_value_returned_although_cancelled_by_the_timeout_is_returned() {
    // `wait_for` on 3.12: `async with timeout(): return await fut` — a value
    // the operation returns after swallowing the cancellation is the result.
    let timer = ManualTimer::new();
    let (task, _finish, _) = HostTask::new(1, OnCancel::Swallow(77));
    let mut waiting = timeout_task(&timer, Duration::from_secs(1), task);
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    match poll_once(&mut waiting) {
        Poll::Ready(Timed::Done(Ok(77))) => {}
        other => panic!("expected the swallowed value, got {other:?}"),
    }
}

#[test]
fn an_error_raised_while_timing_out_is_the_outcome() {
    let timer = ManualTimer::new();
    let (task, _finish, _) = HostTask::new(1, OnCancel::RaiseOther);
    let mut waiting = timeout_task(&timer, Duration::from_secs(1), task);
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Timed::Done(Err(PortError::Exception(_))))
    ));
}

#[test]
fn a_zero_delay_cancels_a_host_task_at_once() {
    let timer = ManualTimer::new();
    let (task, _finish, seen) = HostTask::new(1, OnCancel::Raise);
    let mut waiting = timeout_task(&timer, Duration::ZERO, task);
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Timed::Elapsed)
    ));
    assert_eq!(seen.interrupts.load(Ordering::SeqCst), 1);
}

#[test]
fn the_drive_cancelled_inside_a_timeout_is_a_cancellation_not_a_timeout() {
    let timer = ManualTimer::new();
    let (task, _finish, seen) = HostTask::new(1, OnCancel::Raise);
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(
        &sig,
        timeout_task(&timer, Duration::from_secs(10), task),
    ));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
    assert_eq!(seen.interrupts.load(Ordering::SeqCst), 1);
}

#[test]
fn the_drive_cancelled_after_the_time_ran_out_is_still_a_cancellation() {
    // asyncio.timeout raises TimeoutError only for its own cancellation.
    let timer = ManualTimer::new();
    let teardown: BoxFuture<'static, ()> = Box::pin(sleep(&timer, Duration::from_secs(5)));
    let (task, _finish, _) = HostTask::with_teardown(1, OnCancel::Raise, teardown);
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(cancellable_task(
        &sig,
        timeout_task(&timer, Duration::from_secs(1), task),
    ));
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(5));
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
}

#[tokio::test(start_paused = true)]
async fn the_tokio_timer_times_out_in_paused_time() {
    let timer = TokioTimer::new();
    let outcome = timeout(
        &timer,
        Duration::from_secs(30),
        futures::future::pending::<()>(),
    )
    .await;
    assert_eq!(outcome, Err(Elapsed));
    let ok = timeout(
        &timer,
        Duration::from_secs(30),
        sleep(&timer, Duration::from_secs(1)),
    )
    .await;
    assert_eq!(ok, Ok(()));
}
