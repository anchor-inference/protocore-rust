// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `gather` in the awaiting task: every branch to its end, or the first
//! failure with the others left to finish; a cancellation cancels and waits
//! for every branch.

#[path = "ports/fake.rs"]
mod fake;

use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;

use fake::{HostTask, OnCancel, poll_once};
use futures::future::BoxFuture;
use protocore::exec::cancel::{CancelSignal, Cancelled, Detach, Native, Settled};
use protocore::exec::clock::{ManualTimer, sleep};
use protocore::exec::join::{GatherError, gather, gather_fail_fast};

struct Kept(tokio::sync::mpsc::UnboundedSender<BoxFuture<'static, ()>>);

impl Detach for Kept {
    fn detach(&self, work: BoxFuture<'static, ()>) {
        self.0.send(work).expect("the test keeps the receiver");
    }
}

fn after(
    timer: &ManualTimer,
    secs: u64,
    value: Result<i32, &'static str>,
) -> Native<BoxFuture<'static, Result<i32, &'static str>>> {
    let sleeping = sleep(timer, Duration::from_secs(secs));
    Native::new(Box::pin(async move {
        sleeping.await;
        value
    }))
}

#[test]
fn every_branch_runs_to_its_end_and_results_keep_their_order() {
    let timer = ManualTimer::new();
    let sig = CancelSignal::new();
    let branches = vec![
        after(&timer, 3, Ok(1)),
        after(&timer, 1, Err("boom")),
        after(&timer, 2, Ok(3)),
    ];
    let mut waiting = Box::pin(gather(&sig, branches));
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(2));
    assert!(
        poll_once(&mut waiting).is_pending(),
        "an error does not end gather(return_exceptions=True)"
    );
    timer.advance(Duration::from_secs(1));
    match poll_once(&mut waiting) {
        Poll::Ready(Ok(results)) => assert_eq!(
            results,
            vec![
                Settled::Done(Ok(1)),
                Settled::Done(Err("boom")),
                Settled::Done(Ok(3))
            ]
        ),
        other => panic!("expected every result, got {other:?}"),
    }
}

#[test]
fn the_first_failure_in_time_ends_a_fail_fast_gather_and_the_rest_finish_alone() {
    let timer = ManualTimer::new();
    let sig = CancelSignal::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    // Branch 2 fails first in time though branch 1 fails later.
    let branches = vec![
        after(&timer, 6, Ok(1)),
        after(&timer, 4, Err("late")),
        after(&timer, 1, Err("early")),
    ];
    let mut waiting = Box::pin(gather_fail_fast(&sig, &kept, branches));
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    match poll_once(&mut waiting) {
        Poll::Ready(Err(GatherError::Failed {
            index: 2,
            output: Settled::Done(Err("early")),
        })) => {}
        other => panic!("expected the early failure, got {other:?}"),
    }
    drop(waiting);
    let mut first = rx.try_recv().expect("branch 0 detached");
    let mut second = rx.try_recv().expect("branch 1 detached");
    assert!(rx.try_recv().is_err());
    timer.advance(Duration::from_secs(4));
    assert!(poll_once(&mut first).is_pending());
    assert!(
        poll_once(&mut second).is_ready(),
        "the neighbours were not cancelled"
    );
    timer.advance(Duration::from_secs(1));
    assert!(poll_once(&mut first).is_ready());
}

#[test]
fn a_branch_left_running_is_not_cancelled_with_the_drive() {
    let timer = ManualTimer::new();
    let sig = std::sync::Arc::new(CancelSignal::new());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    // Branch 0 stands on a cancellable await of the drive's own signal, as
    // a tool call of a batch does.
    let standing = {
        let sig = sig.clone();
        let sleeping = sleep(&timer, Duration::from_secs(5));
        Native::new(Box::pin(async move {
            match protocore::exec::cancel::cancellable(&sig, sleeping).await {
                Ok(()) => Ok(1),
                Err(Cancelled) => Err("cancelled"),
            }
        }) as BoxFuture<'static, Result<i32, &'static str>>)
    };
    let branches = vec![standing, after(&timer, 1, Err("early"))];
    let mut waiting = Box::pin(gather_fail_fast(&sig, &kept, branches));
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(GatherError::Failed { index: 1, .. }))
    ));
    drop(waiting);
    let mut left = rx.try_recv().expect("branch 0 detached");
    assert!(poll_once(&mut left).is_pending());
    // `Task.cancel()` of the drive's task: not for the task gather left.
    sig.request();
    assert!(
        poll_once(&mut left).is_pending(),
        "the branch took a cancellation meant for the drive"
    );
    assert_eq!(sig.pending(), 1, "the request waits for the drive's await");
    timer.advance(Duration::from_secs(4));
    assert!(poll_once(&mut left).is_ready());
    assert_eq!(sig.pending(), 1);
}

#[test]
fn a_fail_fast_gather_without_failures_returns_everything() {
    let timer = ManualTimer::new();
    let sig = CancelSignal::new();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    let mut waiting = Box::pin(gather_fail_fast(
        &sig,
        &kept,
        vec![after(&timer, 1, Ok(1)), after(&timer, 0, Ok(2))],
    ));
    timer.advance(Duration::from_secs(1));
    assert!(
        matches!(poll_once(&mut waiting), Poll::Ready(Ok(v)) if v == vec![Settled::Done(Ok(1)), Settled::Done(Ok(2))])
    );
}

#[test]
fn a_cancellation_cancels_every_branch_and_waits_for_all_of_them() {
    let timer = ManualTimer::new();
    let sig = CancelSignal::new();
    let quick: BoxFuture<'static, ()> = Box::pin(sleep(&timer, Duration::from_secs(1)));
    let slow: BoxFuture<'static, ()> = Box::pin(sleep(&timer, Duration::from_secs(3)));
    let (a, _, seen_a) = HostTask::with_teardown(1, OnCancel::Raise, quick);
    let (b, _, seen_b) = HostTask::with_teardown(2, OnCancel::Swallow(9), slow);
    let mut waiting = Box::pin(gather(&sig, vec![a, b]));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(poll_once(&mut waiting).is_pending());
    assert_eq!(seen_a.interrupts.load(Ordering::SeqCst), 1);
    assert_eq!(seen_b.interrupts.load(Ordering::SeqCst), 1);
    timer.advance(Duration::from_secs(1));
    assert!(
        poll_once(&mut waiting).is_pending(),
        "one branch is still winding down"
    );
    timer.advance(Duration::from_secs(2));
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
    assert!(seen_a.finally_ran.load(Ordering::SeqCst) && seen_b.finally_ran.load(Ordering::SeqCst));
}

#[test]
fn a_cancelled_fail_fast_gather_detaches_nothing() {
    let timer = ManualTimer::new();
    let sig = CancelSignal::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let kept = Kept(tx);
    let mut waiting = Box::pin(gather_fail_fast(
        &sig,
        &kept,
        vec![after(&timer, 1, Ok(1)), after(&timer, 2, Err("x"))],
    ));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(GatherError::Cancelled))
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_request_found_on_resumption_cancels_a_gather_whose_branches_all_finished() {
    let timer = ManualTimer::new();
    let sig = CancelSignal::new();
    let mut waiting = Box::pin(gather(
        &sig,
        vec![after(&timer, 1, Ok(1)), after(&timer, 1, Ok(2))],
    ));
    assert!(poll_once(&mut waiting).is_pending());
    timer.advance(Duration::from_secs(1));
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
}

#[test]
fn each_branch_runs_as_code_of_a_branch_of_its_own() {
    use protocore::exec::join::current_branch;
    let sig = CancelSignal::new();
    let seen = |nested: bool| {
        Native::new(Box::pin(async move {
            let outer = current_branch().expect("inside a branch");
            if !nested {
                return vec![outer];
            }
            let sig = CancelSignal::new();
            let inner: Vec<BoxFuture<'static, Vec<u64>>> = vec![
                Box::pin(async { vec![current_branch().expect("inside")] }),
                Box::pin(async { vec![current_branch().expect("inside")] }),
            ];
            let inner = gather(&sig, inner.into_iter().map(Native::new).collect())
                .await
                .expect("not cancelled");
            let mut out = vec![outer];
            for o in inner {
                match o {
                    Settled::Done(v) => out.extend(v),
                    Settled::Cancelled => panic!("not cancelled"),
                }
            }
            // Back in the outer branch after the inner gather.
            out.push(current_branch().expect("inside"));
            out
        }) as BoxFuture<'static, Vec<u64>>)
    };
    assert_eq!(current_branch(), None);
    let mut waiting = Box::pin(gather(&sig, vec![seen(false), seen(true)]));
    let results = match poll_once(&mut waiting) {
        Poll::Ready(Ok(results)) => results,
        other => panic!("expected every result, got {other:?}"),
    };
    let ids: Vec<Vec<u64>> = results
        .into_iter()
        .map(|r| match r {
            Settled::Done(v) => v,
            Settled::Cancelled => panic!("not cancelled"),
        })
        .collect();
    let (a, b) = (ids[0][0], ids[1][0]);
    assert_ne!(a, b, "two branches, two numbers");
    let (x, y) = (ids[1][1], ids[1][2]);
    assert!(x != y && x != b && y != b && x != a && y != a);
    assert_eq!(ids[1][3], b, "the outer branch's number again");
    assert_eq!(current_branch(), None, "nothing leaks out of the gather");
}

/// A drive with no keeper of its own polled outside a tokio runtime has
/// nowhere to keep the work a turn leaves running: losing it is loud.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "no tokio runtime to keep it")]
fn work_left_running_outside_a_runtime_is_not_dropped_silently() {
    use protocore::ports::DriveScope;
    let (drive, _pull) = protocore::ports::drive::NativeDrive::open();
    drive.detach(Box::pin(async {}));
}

/// An operation of the host a native branch awaits: started at its first
/// poll (registered with the branch), it ends once it is asked to stop.
struct HostOperation {
    leaf: std::sync::Arc<StopAsked>,
}

struct StopAsked(std::sync::atomic::AtomicBool);

impl protocore::exec::cancel::InterruptLeaf for StopAsked {
    fn interrupt_leaf(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl std::future::Future for HostOperation {
    type Output = Result<i32, &'static str>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<Self::Output> {
        let leaf: std::sync::Arc<dyn protocore::exec::cancel::InterruptLeaf> = self.leaf.clone();
        protocore::exec::cancel::register_leaf(std::sync::Arc::downgrade(&leaf));
        if self.leaf.0.load(Ordering::SeqCst) {
            Poll::Ready(Err("cancelled by the host"))
        } else {
            Poll::Pending
        }
    }
}

#[test]
fn a_cancelled_native_branch_asks_the_host_operation_it_awaits_to_stop_and_waits_for_it() {
    let sig = CancelSignal::new();
    let leaf = std::sync::Arc::new(StopAsked(std::sync::atomic::AtomicBool::new(false)));
    let operation = HostOperation { leaf: leaf.clone() };
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let branch = {
        let ended = ended.clone();
        Native::new(Box::pin(async move {
            let out = operation.await;
            // What follows the host's await runs, as the code after an
            // await that raised CancelledError does.
            ended.store(true, Ordering::SeqCst);
            out
        }) as BoxFuture<'static, Result<i32, &'static str>>)
    };
    let mut waiting = Box::pin(gather(&sig, vec![branch]));
    assert!(poll_once(&mut waiting).is_pending());
    sig.request();
    assert!(matches!(
        poll_once(&mut waiting),
        Poll::Ready(Err(Cancelled))
    ));
    assert!(
        leaf.0.load(Ordering::SeqCst),
        "the host's operation was never asked to stop"
    );
    assert!(
        ended.load(Ordering::SeqCst),
        "the branch was dropped, not awaited to its end"
    );
}
