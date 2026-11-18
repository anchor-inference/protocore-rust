// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tree-wide concurrency budget for parallel subagent delegation.
//!
//! Translation of protocore/runtime/subagent_budget.py @ 5e0f073.
//!
//! A per-turn width cap composes multiplicatively down a delegation tree; one
//! shared semaphore held across a child's whole run deadlocks instead, since
//! a parent keeps its slot while its children need slots of their own. The
//! scheme here releases while waiting: a slot is held only by a run doing its
//! own local work, and a run blocked on its descendants gives its slot back
//! for the duration (a [`SubagentTreePermit`] does that, idempotently). No
//! holder needs a further slot to progress, so there is no acquisition cycle.
//!
//! The semaphore is the reference's `asyncio.Semaphore` (3.12) restated
//! without an event loop, so a native turn on any executor and a host's
//! event loop share one budget:
//!
//! * a release hands the slot to the first waiter that is not done
//!   (`_wake_up_next`), which counts as holding it at once;
//! * a new acquirer queues behind any waiter still in the queue, granted or
//!   not, so the order is first come first served (`locked()`);
//! * a waiter that is cancelled after it was granted gives the slot back;
//! * a waiter that leaves the queue, either way, wakes as many waiters as
//!   free slots allow.
//!
//! A waiter is woken through a [`Waker`]; wakers are collected under the lock
//! and woken after it is released, so a host's waker may enter its
//! interpreter.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use crate::exec::lock::{Level, LevelLock};

/// A per-tree cap of zero means unlimited: the budget only counts.
pub const UNLIMITED_TREE_CAP: i64 = 0;

/// Where one queued acquirer stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaitState {
    /// Still waiting for a slot.
    Pending,
    /// A release handed it a slot; it has not taken it yet.
    Granted,
}

#[derive(Debug)]
struct Waiter {
    id: u64,
    state: WaitState,
    waker: Option<Waker>,
}

#[derive(Debug)]
struct State {
    /// The semaphore's counter; unused under the unlimited sentinel.
    value: i64,
    in_use: i64,
    waiters: VecDeque<Waiter>,
    next_id: u64,
}

impl State {
    fn locked(&self) -> bool {
        self.value == 0 || !self.waiters.is_empty()
    }

    /// Hand a slot to the first waiter that is still pending.
    fn wake_up_next(&mut self, woken: &mut Vec<Waker>) -> bool {
        for waiter in self.waiters.iter_mut() {
            if waiter.state == WaitState::Pending {
                self.value -= 1;
                waiter.state = WaitState::Granted;
                if let Some(waker) = waiter.waker.take() {
                    woken.push(waker);
                }
                return true;
            }
        }
        false
    }

    /// What a waiter leaving the queue does on its way out: wake as many as
    /// there are free slots.
    fn wake_free(&mut self, woken: &mut Vec<Waker>) {
        while self.value > 0 {
            if !self.wake_up_next(woken) {
                break;
            }
        }
    }

    fn take_waiter(&mut self, id: u64) -> Option<Waiter> {
        let index = self.waiters.iter().position(|w| w.id == id)?;
        self.waiters.remove(index)
    }
}

/// The outcome of one attempt to take a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    /// The slot is taken.
    Acquired,
    /// Queued under this id: poll it with [`SubagentTreeBudget::poll_wait`],
    /// or leave with [`SubagentTreeBudget::cancel_wait`].
    Queued(u64),
}

fn wake_all(woken: Vec<Waker>) {
    for waker in woken {
        waker.wake();
    }
}

/// Shared tree-wide semaphore bounding the sum of concurrently executing
/// parallel-dispatched subagent runs across a whole run tree.
///
/// The cap is captured at construction; `cap <= 0` is the unlimited
/// sentinel (no semaphore: acquire and release only count).
pub struct SubagentTreeBudget {
    cap: i64,
    unlimited: bool,
    state: LevelLock<State>,
}

impl SubagentTreeBudget {
    /// A budget of `cap` slots with `in_use` of them already taken (a budget
    /// rebuilt from its durable pair).
    pub fn new(cap: i64, in_use: i64) -> Self {
        let held = in_use.max(0);
        let unlimited = cap <= UNLIMITED_TREE_CAP;
        Self {
            cap,
            unlimited,
            state: LevelLock::new(
                Level::Cell,
                State {
                    value: if unlimited {
                        0
                    } else {
                        cap.saturating_sub(held).max(0)
                    },
                    in_use: held,
                    waiters: VecDeque::new(),
                    next_id: 0,
                },
            ),
        }
    }

    /// The budget behind a shared handle.
    pub fn shared(cap: i64, in_use: i64) -> Arc<Self> {
        Arc::new(Self::new(cap, in_use))
    }

    /// True when the budget imposes no tree-wide bound.
    pub fn unlimited(&self) -> bool {
        self.unlimited
    }

    /// The cap the budget was minted with.
    pub fn capacity(&self) -> i64 {
        self.cap
    }

    /// Slots held right now (counted under the sentinel too).
    pub fn in_use(&self) -> i64 {
        self.state.with(|s| s.in_use)
    }

    /// Overwrite the count of held slots, as a host assigning the
    /// reference's `_in_use` does; the semaphore is left as it is.
    pub fn set_in_use(&self, in_use: i64) {
        self.state.with(|s| s.in_use = in_use);
    }

    /// Whether an acquire would wait now (the semaphore's `locked()`);
    /// `None` under the sentinel, which has no semaphore.
    pub fn semaphore_locked(&self) -> Option<bool> {
        if self.unlimited {
            return None;
        }
        Some(self.state.with(|s| s.locked()))
    }

    /// The semaphore's counter; `None` under the sentinel.
    pub fn semaphore_value(&self) -> Option<i64> {
        if self.unlimited {
            return None;
        }
        Some(self.state.with(|s| s.value))
    }

    /// Take a slot now, or queue for one.
    pub fn try_acquire(&self, waker: Option<&Waker>) -> Attempt {
        if self.unlimited {
            self.state.with(|s| s.in_use += 1);
            return Attempt::Acquired;
        }
        self.state.with(|s| {
            if !s.locked() {
                s.value -= 1;
                s.in_use += 1;
                return Attempt::Acquired;
            }
            let id = s.next_id;
            s.next_id += 1;
            s.waiters.push_back(Waiter {
                id,
                state: WaitState::Pending,
                waker: waker.cloned(),
            });
            Attempt::Queued(id)
        })
    }

    /// Whether the queued acquirer `id` has its slot: when it has, it leaves
    /// the queue holding the slot; when not, `waker` is what a grant wakes.
    /// An id that is not queued reads as granted (it left already).
    pub fn poll_wait(&self, id: u64, waker: Option<&Waker>) -> bool {
        let mut woken = Vec::new();
        let done = self.state.with(|s| {
            let Some(waiter) = s.waiters.iter_mut().find(|w| w.id == id) else {
                return true;
            };
            if waiter.state == WaitState::Pending {
                if let Some(waker) = waker {
                    waiter.waker = Some(waker.clone());
                }
                return false;
            }
            s.take_waiter(id);
            s.in_use += 1;
            s.wake_free(&mut woken);
            true
        });
        wake_all(woken);
        done
    }

    /// The queued acquirer `id` gives up: a slot it was granted goes back.
    /// Returns whether it had been granted one.
    pub fn cancel_wait(&self, id: u64) -> bool {
        let mut woken = Vec::new();
        let granted = self.state.with(|s| {
            let granted = match s.take_waiter(id) {
                Some(waiter) => waiter.state == WaitState::Granted,
                None => false,
            };
            if granted {
                s.value += 1;
            }
            s.wake_free(&mut woken);
            granted
        });
        wake_all(woken);
        granted
    }

    /// Give one slot back.
    pub fn release_slot(&self) {
        let mut woken = Vec::new();
        let unlimited = self.unlimited;
        self.state.with(|s| {
            if !unlimited {
                s.value += 1;
                s.wake_up_next(&mut woken);
            }
            s.in_use = (s.in_use - 1).max(0);
        });
        wake_all(woken);
    }

    /// Wait for a slot (the reference's `_acquire_slot`). Dropping the
    /// future before it completes leaves the queue as a cancelled waiter.
    pub fn acquire_slot(self: &Arc<Self>) -> AcquireSlot {
        AcquireSlot {
            budget: Arc::clone(self),
            id: None,
            done: false,
        }
    }

    /// Wait for a slot and return the permit that owns it.
    pub async fn acquire(self: &Arc<Self>) -> SubagentTreePermit {
        self.acquire_slot().await;
        SubagentTreePermit::new(Arc::clone(self), true)
    }
}

/// The tree budget as the run state states it (`capacity`, `in_use`).
impl crate::contracts::run_state::SubagentTreeBudgetState for SubagentTreeBudget {
    fn capacity(&self) -> i64 {
        SubagentTreeBudget::capacity(self)
    }

    fn in_use(&self) -> i64 {
        SubagentTreeBudget::in_use(self)
    }

    fn as_any_arc(self: Arc<Self>) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        Some(self)
    }
}

impl std::fmt::Debug for SubagentTreeBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubagentTreeBudget")
            .field("cap", &self.cap)
            .field("in_use", &self.in_use())
            .finish()
    }
}

/// The future of [`SubagentTreeBudget::acquire_slot`].
#[derive(Debug)]
pub struct AcquireSlot {
    budget: Arc<SubagentTreeBudget>,
    id: Option<u64>,
    done: bool,
}

impl Future for AcquireSlot {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.done {
            return Poll::Ready(());
        }
        let ready = match self.id {
            None => match self.budget.try_acquire(Some(cx.waker())) {
                Attempt::Acquired => true,
                Attempt::Queued(id) => {
                    self.id = Some(id);
                    false
                }
            },
            Some(id) => self.budget.poll_wait(id, Some(cx.waker())),
        };
        if ready {
            self.done = true;
            self.id = None;
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl Drop for AcquireSlot {
    fn drop(&mut self) {
        if let (Some(id), false) = (self.id, self.done) {
            self.budget.cancel_wait(id);
        }
    }
}

/// One tree-budget permit, owned by a single executing child run. Every
/// mutator is idempotent: a permit never returns a slot it does not hold
/// and never takes a second one.
#[derive(Debug)]
pub struct SubagentTreePermit {
    budget: Arc<SubagentTreeBudget>,
    held: bool,
}

impl SubagentTreePermit {
    /// A permit on `budget`, holding a slot when `held`.
    pub fn new(budget: Arc<SubagentTreeBudget>, held: bool) -> Self {
        Self { budget, held }
    }

    /// The budget it draws on.
    pub fn budget(&self) -> &Arc<SubagentTreeBudget> {
        &self.budget
    }

    /// Whether it holds a slot now.
    pub fn held(&self) -> bool {
        self.held
    }

    /// Release before awaiting this run's own children.
    pub fn release_while_waiting(&mut self) {
        self.release_if_held();
    }

    /// Final release once the owning child run has completed.
    pub fn release(&mut self) {
        self.release_if_held();
    }

    /// Reacquire after this run's children joined; a no-op while held.
    pub async fn reacquire(&mut self) {
        if !self.held {
            self.budget.acquire_slot().await;
            self.held = true;
        }
    }

    fn release_if_held(&mut self) {
        if self.held {
            self.budget.release_slot();
            self.held = false;
        }
    }
}

/// A [`SubagentTreePermit`] shared by reference: the run state's native
/// handle and the host's object of the permit hold the same one, so whether
/// it holds its slot is kept in one place (behind a lock of level `Cell`,
/// never held while the budget's own lock is taken).
pub struct SharedSubagentTreePermit {
    budget: Arc<SubagentTreeBudget>,
    held: Arc<LevelLock<bool>>,
}

impl SharedSubagentTreePermit {
    /// A permit on `budget`, holding a slot when `held`.
    pub fn new(budget: Arc<SubagentTreeBudget>, held: bool) -> Self {
        Self {
            budget,
            held: Arc::new(LevelLock::new(Level::Cell, held)),
        }
    }

    /// The same, shared.
    pub fn shared(budget: Arc<SubagentTreeBudget>, held: bool) -> Arc<Self> {
        Arc::new(Self::new(budget, held))
    }

    /// The budget it draws on.
    pub fn budget(&self) -> &Arc<SubagentTreeBudget> {
        &self.budget
    }

    /// Whether it holds a slot now.
    pub fn held(&self) -> bool {
        self.held.with(|held| *held)
    }

    /// Release before awaiting this run's own children.
    pub fn release_while_waiting(&self) {
        self.release_if_held();
    }

    /// Final release once the owning child run has completed.
    pub fn release(&self) {
        self.release_if_held();
    }

    /// Mark the slot a completed [`SubagentTreeBudget::acquire_slot`] took
    /// as this permit's.
    pub fn mark_held(&self) {
        self.held.with(|held| *held = true);
    }

    /// Reacquire after this run's children joined; ready at once while
    /// held. The slot is the permit's once the wait completes; a wait
    /// dropped before that leaves the permit without one.
    pub fn reacquire(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        if self.held() {
            return Box::pin(std::future::ready(()));
        }
        let wait = self.budget.acquire_slot();
        let held = Arc::clone(&self.held);
        Box::pin(async move {
            wait.await;
            held.with(|held| *held = true);
        })
    }

    fn release_if_held(&self) {
        let was_held = self.held.with(|held| std::mem::replace(held, false));
        if was_held {
            self.budget.release_slot();
        }
    }
}

impl std::fmt::Debug for SharedSubagentTreePermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedSubagentTreePermit")
            .field("held", &self.held())
            .finish_non_exhaustive()
    }
}

impl crate::contracts::run_state::SubagentTreePermitState for SharedSubagentTreePermit {
    fn held(&self) -> bool {
        SharedSubagentTreePermit::held(self)
    }

    fn release_while_waiting(&self) {
        SharedSubagentTreePermit::release_while_waiting(self);
    }

    fn reacquire(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        SharedSubagentTreePermit::reacquire(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counting_waker() -> (Arc<Count>, Waker) {
        let count = Arc::new(Count(AtomicUsize::new(0)));
        (count.clone(), Waker::from(count))
    }

    #[test]
    fn release_hands_the_slot_to_the_first_waiter() {
        let budget = SubagentTreeBudget::shared(1, 0);
        assert_eq!(budget.try_acquire(None), Attempt::Acquired);
        let (count, waker) = counting_waker();
        let Attempt::Queued(first) = budget.try_acquire(Some(&waker)) else {
            panic!("expected a wait");
        };
        let Attempt::Queued(second) = budget.try_acquire(None) else {
            panic!("expected a wait");
        };
        assert!(!budget.poll_wait(first, None));
        budget.release_slot();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        // Granted but not yet taken: the queue still says locked.
        assert_eq!(budget.semaphore_locked(), Some(true));
        assert!(budget.poll_wait(first, None));
        assert_eq!(budget.in_use(), 1);
        assert!(!budget.poll_wait(second, None));
        assert!(!budget.cancel_wait(second));
        assert_eq!(budget.semaphore_locked(), Some(true));
        budget.release_slot();
        assert_eq!(budget.semaphore_locked(), Some(false));
        assert_eq!(budget.semaphore_value(), Some(1));
    }

    #[test]
    fn a_granted_waiter_that_cancels_passes_the_slot_on() {
        let budget = SubagentTreeBudget::shared(1, 0);
        assert_eq!(budget.try_acquire(None), Attempt::Acquired);
        let Attempt::Queued(first) = budget.try_acquire(None) else {
            panic!()
        };
        let (count, waker) = counting_waker();
        let Attempt::Queued(second) = budget.try_acquire(Some(&waker)) else {
            panic!()
        };
        budget.release_slot();
        assert!(budget.cancel_wait(first));
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert!(budget.poll_wait(second, None));
        assert_eq!(budget.in_use(), 1);
        assert_eq!(budget.semaphore_value(), Some(0));
    }

    #[test]
    fn the_sentinel_only_counts() {
        let budget = SubagentTreeBudget::shared(0, 0);
        assert!(budget.unlimited());
        assert_eq!(budget.semaphore_locked(), None);
        for _ in 0..5 {
            assert_eq!(budget.try_acquire(None), Attempt::Acquired);
        }
        assert_eq!(budget.in_use(), 5);
        for _ in 0..7 {
            budget.release_slot();
        }
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn a_rebuilt_budget_starts_with_its_slots_taken() {
        let budget = SubagentTreeBudget::shared(3, 2);
        assert_eq!(budget.semaphore_value(), Some(1));
        assert_eq!(budget.in_use(), 2);
        let over = SubagentTreeBudget::shared(2, 5);
        assert_eq!(over.semaphore_value(), Some(0));
    }

    #[test]
    fn permits_release_once_and_reacquire_only_when_released() {
        let budget = SubagentTreeBudget::shared(1, 0);
        let mut permit = futures::executor::block_on(budget.acquire());
        assert!(permit.held());
        permit.release_while_waiting();
        permit.release();
        permit.release();
        assert_eq!(budget.semaphore_value(), Some(1));
        futures::executor::block_on(permit.reacquire());
        futures::executor::block_on(permit.reacquire());
        assert_eq!(budget.semaphore_value(), Some(0));
        assert_eq!(budget.in_use(), 1);
        permit.release();
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn a_dropped_acquire_leaves_the_queue() {
        let budget = SubagentTreeBudget::shared(1, 0);
        let mut holder = futures::executor::block_on(budget.acquire());
        {
            let mut waiting = Box::pin(budget.acquire_slot());
            let (_count, waker) = counting_waker();
            let mut cx = Context::from_waker(&waker);
            assert!(waiting.as_mut().poll(&mut cx).is_pending());
        }
        holder.release();
        assert_eq!(budget.semaphore_locked(), Some(false));
        assert_eq!(budget.semaphore_value(), Some(1));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_nested_tree_at_the_cap_completes_when_holders_release_while_waiting() {
        async fn node(budget: Arc<SubagentTreeBudget>, depth: u32) {
            let mut permit = budget.acquire().await;
            tokio::task::yield_now().await;
            if depth > 0 {
                permit.release_while_waiting();
                let children: Vec<_> = (0..2)
                    .map(|_| tokio::task::spawn_local(node(budget.clone(), depth - 1)))
                    .collect();
                for child in children {
                    child.await.unwrap();
                }
                permit.reacquire().await;
            }
            permit.release();
        }
        let local = tokio::task::LocalSet::new();
        let budget = SubagentTreeBudget::shared(2, 0);
        local
            .run_until(async {
                let roots: Vec<_> = (0..2)
                    .map(|_| tokio::task::spawn_local(node(budget.clone(), 2)))
                    .collect();
                for root in roots {
                    root.await.unwrap();
                }
            })
            .await;
        assert_eq!(budget.in_use(), 0);
        assert_eq!(budget.semaphore_value(), Some(2));
    }

    #[test]
    fn a_shared_permit_releases_once_and_reacquires_through_the_queue() {
        let budget = SubagentTreeBudget::shared(1, 0);
        assert_eq!(budget.try_acquire(None), Attempt::Acquired);
        let permit = SharedSubagentTreePermit::shared(budget.clone(), true);
        permit.release_while_waiting();
        permit.release_while_waiting();
        assert!(!permit.held());
        assert_eq!(budget.in_use(), 0);
        // Someone else takes the slot: the reacquire waits for it.
        assert_eq!(budget.try_acquire(None), Attempt::Acquired);
        let (count, waker) = counting_waker();
        let mut cx = Context::from_waker(&waker);
        let mut wait = permit.reacquire();
        assert!(wait.as_mut().poll(&mut cx).is_pending());
        assert!(!permit.held());
        budget.release_slot();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert!(wait.as_mut().poll(&mut cx).is_ready());
        assert!(permit.held());
        assert_eq!(budget.in_use(), 1);
        // Held: ready at once, no second slot.
        assert!(permit.reacquire().as_mut().poll(&mut cx).is_ready());
        assert_eq!(budget.in_use(), 1);
        permit.release();
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn a_dropped_reacquire_leaves_the_permit_without_a_slot() {
        let budget = SubagentTreeBudget::shared(1, 1);
        let permit = SharedSubagentTreePermit::shared(budget.clone(), false);
        let (_count, waker) = counting_waker();
        let mut cx = Context::from_waker(&waker);
        let mut wait = permit.reacquire();
        assert!(wait.as_mut().poll(&mut cx).is_pending());
        drop(wait);
        assert!(!permit.held());
        budget.release_slot();
        assert_eq!(budget.semaphore_value(), Some(1));
    }
}
