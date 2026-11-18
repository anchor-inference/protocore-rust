// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `asyncio.gather` inside one task of the turn.
//!
//! The branches are polled by the awaiting future itself — no `tokio::spawn`
//! — so they run concurrently on IO while every mutation of the parent's
//! state between two awaits stays in a deterministic order. Results come
//! back in the order of the branches.
//!
//! * [`gather`] — `gather(..., return_exceptions=True)`: every branch runs to
//!   its end; a branch's error is its output.
//! * [`gather_fail_fast`] — `gather(..., return_exceptions=False)`: the first
//!   failure in time is the result at once; the other branches are **not**
//!   cancelled — they are handed to a [`Detach`] and finish on their own.
//!
//! When the drive is cancelled while either waits, every branch still
//! running is cancelled ([`Interruptible::interrupt`]) and awaited to its
//! end, and the result is [`Cancelled`]. A further request that arrives
//! meanwhile is delivered to the branches still running.
//!
//! Each branch is polled as code of its own branch ([`current_branch`]),
//! a number fresh for every branch of every gather. In the reference a branch
//! is a task of its own; a host whose code the branch awaits uses the number
//! to run that code in a task of the branch, not in the task of the drive.

use std::cell::RefCell;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use super::cancel::{
    CancelOutcome, CancelSignal, Cancelled, Detach, Interruptible, OnItsOwn, Settled,
};

tokio::task_local! {
    static BRANCH: u64;
    static ROUND: RefCell<Vec<Box<dyn FnOnce()>>>;
}

/// Run `f` once the branches of the gather being polled have all been
/// polled this time round, or now outside a gather. `asyncio.gather` makes
/// the tasks of all its branches before any of them runs; a host that starts
/// a task per branch defers the start to here so that the tasks of one round
/// start together.
pub fn at_round_end(f: impl FnOnce() + 'static) {
    let mut slot: Option<Box<dyn FnOnce()>> = Some(Box::new(f));
    let _ = ROUND.try_with(|round| {
        if let Some(f) = slot.take() {
            round.borrow_mut().push(f);
        }
    });
    if let Some(f) = slot {
        f();
    }
}

/// `poll` as one round of a gather: what is deferred to the round's end runs
/// after it, whichever way it ended.
fn in_round<R>(poll: impl FnOnce() -> R) -> R {
    let (out, deferred) = ROUND.sync_scope(RefCell::new(Vec::new()), || {
        let out = poll();
        (out, ROUND.with(|round| round.take()))
    });
    for f in deferred {
        f();
    }
    out
}

static NEXT_BRANCH: AtomicU64 = AtomicU64::new(1);

/// The branch of a gather the running code belongs to, if any: the
/// innermost one when gathers nest.
pub fn current_branch() -> Option<u64> {
    BRANCH.try_with(|b| *b).ok()
}

/// A branch, polled (and interrupted) as code of its branch.
pub struct Branch<T> {
    id: u64,
    inner: Pin<Box<T>>,
}

impl<T> Branch<T> {
    fn new(inner: T) -> Self {
        Self {
            id: NEXT_BRANCH.fetch_add(1, Ordering::Relaxed),
            inner: Box::pin(inner),
        }
    }

    /// `asyncio.ensure_future(inner)` awaited in place: `inner` polled as
    /// code of a branch of its own, so a host call it makes is a task of
    /// the host and not a step of the drive's task.
    pub fn task(inner: T) -> Self {
        Self::new(inner)
    }

    /// The branch's number, as [`current_branch`] reads it inside.
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl<T: Future> Future for Branch<T> {
    type Output = T::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T::Output> {
        let this = &mut *self;
        let inner = this.inner.as_mut();
        BRANCH.sync_scope(this.id, || inner.poll(cx))
    }
}

impl<T> Interruptible for Branch<T>
where
    T: Interruptible,
    T::Output: CancelOutcome,
{
    fn interrupt(mut self: Pin<&mut Self>) {
        let this = &mut *self;
        let inner = this.inner.as_mut();
        BRANCH.sync_scope(this.id, || inner.interrupt());
    }
}

/// Whether a branch's output is a failure that ends a fail-fast gather.
pub trait BranchOutcome {
    /// Whether this output is a failure, which ends a fail-fast gather.
    fn is_failure(&self) -> bool;
}

impl<T, E> BranchOutcome for Result<T, E> {
    fn is_failure(&self) -> bool {
        self.is_err()
    }
}

impl<T: BranchOutcome> BranchOutcome for Settled<T> {
    fn is_failure(&self) -> bool {
        match self {
            Settled::Done(v) => v.is_failure(),
            Settled::Cancelled => true,
        }
    }
}

/// Why a fail-fast gather ended without every result.
#[derive(Debug, PartialEq, Eq)]
pub enum GatherError<O> {
    /// The drive was cancelled; every branch was cancelled and awaited.
    Cancelled,
    /// The first branch to fail, with its index and its output; the branches
    /// still running were detached.
    Failed {
        /// The branch's position among the branches given.
        index: usize,
        /// What it failed with.
        output: O,
    },
}

impl<O> From<Cancelled> for GatherError<O> {
    fn from(_: Cancelled) -> Self {
        GatherError::Cancelled
    }
}

/// `await asyncio.gather(*branches, return_exceptions=True)`.
pub async fn gather<T>(sig: &CancelSignal, branches: Vec<T>) -> Result<Vec<T::Output>, Cancelled>
where
    T: Interruptible,
    T::Output: CancelOutcome,
{
    match run(
        sig,
        branches,
        None::<(&(dyn Fn(Branch<T>) + Sync), fn(&T::Output) -> bool)>,
    )
    .await
    {
        Ok(v) => Ok(v),
        Err(GatherError::Cancelled) => Err(Cancelled),
        Err(GatherError::Failed { .. }) => unreachable!("gather does not stop at a failure"),
    }
}

/// `await asyncio.gather(*branches)` (fail fast).
pub async fn gather_fail_fast<T>(
    sig: &CancelSignal,
    detach: &dyn Detach,
    branches: Vec<T>,
) -> Result<Vec<T::Output>, GatherError<T::Output>>
where
    T: Interruptible + Send + 'static,
    T::Output: CancelOutcome + BranchOutcome + Send + 'static,
{
    // A branch left running is a task nobody cancels with the drive.
    let hand_over = |branch: Branch<T>| {
        detach.detach(Box::pin(OnItsOwn::new(sig, async move {
            branch.await;
        })));
    };
    let failed: fn(&T::Output) -> bool = |o| o.is_failure();
    run(sig, branches, Some((&hand_over, failed))).await
}

/// What a fail-fast gather does at the first failure: the test for a
/// failure and where the branches still running go.
type FailFast<'a, D, O> = (&'a D, fn(&O) -> bool);

async fn run<T, D>(
    sig: &CancelSignal,
    branches: Vec<T>,
    fail_fast: Option<FailFast<'_, D, T::Output>>,
) -> Result<Vec<T::Output>, GatherError<T::Output>>
where
    T: Interruptible,
    T::Output: CancelOutcome,
    D: Fn(Branch<T>) + ?Sized,
{
    let mut running: Vec<Option<Branch<T>>> =
        branches.into_iter().map(|b| Some(Branch::new(b))).collect();
    let mut done: Vec<Option<T::Output>> = running.iter().map(|_| None).collect();
    let mut notified = pin!(sig.notify_handle().notified());
    let mut cancelling = false;
    let mut suspended = false;
    poll_fn(|cx| {
        in_round(|| {
            loop {
                // A request found on resumption is delivered before the branches
                // are looked at: asyncio cancels a gather that was cancelled
                // before its awaiting task resumed, finished branches or not.
                if suspended && !cancelling && sig.try_take() {
                    cancelling = true;
                    for branch in running.iter_mut().flatten() {
                        Pin::new(branch).interrupt();
                    }
                }
                for index in 0..running.len() {
                    let Some(branch) = running[index].as_mut() else {
                        continue;
                    };
                    let Poll::Ready(output) = Pin::new(branch).poll(cx) else {
                        continue;
                    };
                    running[index] = None;
                    if !cancelling
                        && let Some((hand_over, failed)) = fail_fast
                        && failed(&output)
                    {
                        for rest in running.iter_mut().filter_map(Option::take) {
                            hand_over(rest);
                        }
                        return Poll::Ready(Err(GatherError::Failed { index, output }));
                    }
                    done[index] = Some(output);
                }
                if running.iter().all(Option::is_none) {
                    if cancelling {
                        return Poll::Ready(Err(GatherError::Cancelled));
                    }
                    let results = done
                        .iter_mut()
                        .map(|o| o.take().expect("every branch is done"))
                        .collect();
                    return Poll::Ready(Ok(results));
                }
                let mut delivered = false;
                while sig.try_take() {
                    cancelling = true;
                    delivered = true;
                    for branch in running.iter_mut().flatten() {
                        Pin::new(branch).interrupt();
                    }
                }
                if delivered {
                    continue;
                }
                if notified.as_mut().poll(cx).is_pending() {
                    suspended = true;
                    return Poll::Pending;
                }
                notified.set(sig.notify_handle().notified());
            }
        })
    })
    .await
}
