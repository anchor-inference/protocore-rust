// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/history_persist.py @ 5e0f073.
//!
//! What a session store is told when the working history changes. The
//! engine remembers the prefix it last handed over, weakly, and compares the
//! current history with it by identity: an append is told as the messages
//! appended, anything else as a rewrite. The first hand-over of an engine
//! that never handed anything over is a rewrite.
//!
//! Three parts:
//!
//! * [`history_delta`] — the decision of `persist_history`
//!   (`history_persist.py:296-355`) over a [`HistorySnapshot`] and the
//!   marker, without copying either; [`persist_history`] is it over a
//!   [`PersistEngine`] and a [`HistoryStore`].
//! * [`WriteChain`] — the rules of `OrderedHistoryPersister`
//!   (`:213-290`): writes one at a time in hand-over order, a lost write
//!   disowned at once, every queued write made whole while the store is
//!   behind, one repair write when nothing else is queued, a failed repair
//!   not repeated. The chain holds no task: a host runs each write as its
//!   own task (the binding as an `asyncio.Task`, a Rust host through
//!   [`OrderedHistoryPersister`]) and asks the chain at each step.
//! * [`history_rewrite`] — which positions a pass replaced and inserted.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use futures::future::{BoxFuture, FutureExt, Shared};
use serde_json::{Map, Value};
use tokio::sync::Notify;

use crate::contracts::types::Message;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortError;
use crate::ports::engine_view::HistorySnapshot;

/// The logger of the reference module.
pub const LOGGER: &str = "protocore.runtime.history_persist";

/// The default task name of `OrderedHistoryPersister`.
pub const DEFAULT_PERSIST_TASK_NAME: &str = "history-persist";

/// The message of `HistoryPersistError` raised by `flush`.
pub const PERSIST_BEHIND_MESSAGE: &str = "the session store is missing history it was handed; \
     the engine's next hand-over rewrites it whole";

/// The warning a failed write logs.
pub const WRITE_FAILED_MESSAGE: &str =
    "session history write failed; the next write rewrites it whole";

/// What changed in the working history since the store last saw it
/// (`HistoryDelta`, a frozen dataclass).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HistoryDelta {
    /// The whole working history as it stands.
    pub history: HistorySnapshot,
    /// The messages added since the last hand-over; empty on a rewrite.
    pub appended: HistorySnapshot,
    /// How many messages of `history` the store was last told about.
    pub persisted_through: usize,
    /// The sequence changed rather than grew.
    pub rewritten: bool,
    /// Something durable about the session changed besides the messages.
    pub session_state_changed: bool,
}

/// `_whole(history, state_changed)`: a delta that replaces what the store
/// holds.
pub fn whole(history: HistorySnapshot, state_changed: bool) -> HistoryDelta {
    HistoryDelta {
        history,
        appended: HistorySnapshot::new(),
        persisted_through: 0,
        rewritten: true,
        session_state_changed: state_changed,
    }
}

/// The prefix an engine last handed over, held weakly
/// (`engine.persisted_history_marker`).
pub type PersistMarker = Arc<[Weak<Message>]>;

/// The marker for `history`: one weak pointer per message.
pub fn marker_of(history: &HistorySnapshot) -> PersistMarker {
    (0..history.len())
        .filter_map(|index| history.get_shared(index).map(Arc::downgrade))
        .collect()
}

/// Whether the marker's message is `now` itself (`before() is now`).
fn same(before: &Weak<Message>, now: &Arc<Message>) -> bool {
    // A weak pointer keeps its allocation, so equal addresses are the same
    // message; a message that died is at an address nothing live has.
    std::ptr::eq(before.as_ptr(), Arc::as_ptr(now))
}

/// The shape of a hand-over: whether it rewrites, and from where the
/// appended messages start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeltaShape {
    /// Whether the hand-over rewrites messages the store already holds.
    pub rewritten: bool,
    /// `len(known)`: the messages the store was told about.
    pub known: usize,
}

impl DeltaShape {
    /// `persisted_through`.
    pub fn persisted_through(&self) -> usize {
        if self.rewritten { 0 } else { self.known }
    }
}

/// The decision of `persist_history` (`history_persist.py:325-346`) over
/// lengths and identities: `known` is the marker's length (`None`: no
/// marker), `same(i)` whether the marker's message `i` is the history's.
pub fn delta_shape(
    known: Option<usize>,
    len: usize,
    mut same: impl FnMut(usize) -> bool,
    state_changed: bool,
) -> Option<DeltaShape> {
    let rewritten = match known {
        None => true,
        Some(known) => len < known || (0..known.min(len)).any(|index| !same(index)),
    };
    let known_len = known.unwrap_or(0);
    let appended = !rewritten && len > known_len;
    if !rewritten && !appended && !state_changed {
        return None;
    }
    if known.is_none() && len == 0 && !state_changed {
        return None;
    }
    Some(DeltaShape {
        rewritten,
        known: known_len,
    })
}

/// The decision of `persist_history`: what to hand over, or `None` when the
/// call would say nothing.
pub fn history_delta(
    marker: Option<&[Weak<Message>]>,
    history: &HistorySnapshot,
    state_changed: bool,
) -> Option<HistoryDelta> {
    let shape = delta_shape(
        marker.map(<[_]>::len),
        history.len(),
        |index| match (marker.and_then(|m| m.get(index)), history.get_shared(index)) {
            (Some(before), Some(now)) => same(before, now),
            _ => false,
        },
        state_changed,
    )?;
    let appended: HistorySnapshot = if shape.rewritten {
        HistorySnapshot::new()
    } else {
        (shape.known..history.len())
            .filter_map(|index| history.get_shared(index).cloned())
            .collect()
    };
    Some(HistoryDelta {
        history: history.clone(),
        appended,
        persisted_through: shape.persisted_through(),
        rewritten: shape.rewritten,
        session_state_changed: state_changed,
    })
}

/// The engine as `persist_history` and the ordered persister read it.
pub trait PersistEngine: Send + Sync {
    /// `engine.history`.
    fn history(&self) -> HistorySnapshot;
    /// `engine.persisted_history_marker`.
    fn persisted_history_marker(&self) -> Option<PersistMarker>;
    /// `engine.session_state_changed`.
    fn session_state_changed(&self) -> bool;
    /// `engine.persisted_history_epoch`.
    fn persisted_history_epoch(&self) -> u64;
    /// `engine.note_history_persisted(history)`.
    fn note_history_persisted(&self, history: &HistorySnapshot);
    /// `engine.note_session_state_persisted()`.
    fn note_session_state_persisted(&self);
    /// `engine.forget_persisted_history()`.
    fn forget_persisted_history(&self);
}

/// The store's two attributes on the engine: the incremental and the full
/// write; a store has at least one of them to be called at all.
pub trait HistoryStore: Send + Sync {
    /// Whether `persist_history_delta` is attached.
    fn has_delta(&self) -> bool;
    /// Whether `persist_session_history` is attached.
    fn has_full(&self) -> bool;
    /// `persist_history_delta(engine, delta)`.
    fn persist_history_delta(&self, delta: HistoryDelta) -> Result<(), PortError>;
    /// `persist_session_history(engine)`.
    fn persist_session_history(&self) -> Result<(), PortError>;
}

/// `persist_history(engine)`: hand the store what changed, if anything did;
/// the marker advances only after the store's call returns, and not when the
/// store disowned the write from inside it.
pub fn persist_history(
    engine: &dyn PersistEngine,
    store: &dyn HistoryStore,
) -> Result<(), PortError> {
    if !store.has_delta() && !store.has_full() {
        return Ok(());
    }
    let marker = engine.persisted_history_marker();
    let history = engine.history();
    let state_changed = engine.session_state_changed();
    let Some(delta) = history_delta(marker.as_deref(), &history, state_changed) else {
        return Ok(());
    };
    let epoch = engine.persisted_history_epoch();
    if store.has_delta() {
        store.persist_history_delta(delta)?;
    } else {
        store.persist_session_history()?;
    }
    if engine.persisted_history_epoch() != epoch {
        return Ok(());
    }
    engine.note_history_persisted(&history);
    engine.note_session_state_persisted();
    Ok(())
}

/// `history_rewrite(before, after)`: by identity, which positions of
/// `before` are gone from `after` and which of `after` are new.
pub fn history_rewrite_by<T: Eq + std::hash::Hash>(
    before: &[T],
    after: &[T],
) -> Map<String, Value> {
    let kept: HashSet<&T> = after.iter().collect();
    let known: HashSet<&T> = before.iter().collect();
    let replaced: Vec<Value> = before
        .iter()
        .enumerate()
        .filter(|(_, id)| !kept.contains(id))
        .map(|(index, _)| Value::from(index))
        .collect();
    let inserted: Vec<Value> = after
        .iter()
        .enumerate()
        .filter(|(_, id)| !known.contains(id))
        .map(|(index, _)| Value::from(index))
        .collect();
    let mut out = Map::new();
    out.insert("replaced_indices".into(), Value::Array(replaced));
    out.insert("inserted_indices".into(), Value::Array(inserted));
    out.insert("history_messages_before".into(), Value::from(before.len()));
    out.insert("history_messages_after".into(), Value::from(after.len()));
    out
}

/// [`history_rewrite_by`] over two histories, a message's identity its
/// allocation.
pub fn history_rewrite(before: &HistorySnapshot, after: &HistorySnapshot) -> Map<String, Value> {
    let ids = |history: &HistorySnapshot| -> Vec<*const Message> {
        (0..history.len())
            .filter_map(|index| history.get_shared(index).map(Arc::as_ptr))
            .collect()
    };
    history_rewrite_by(&ids(before), &ids(after))
}

/// The state `OrderedHistoryPersister` keeps besides its tasks.
#[derive(Debug, Default)]
struct ChainState {
    behind: bool,
    error: Option<PortError>,
}

/// What a write does when its turn comes ([`WriteChain::plan_start`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartPlan {
    /// A repair the chain no longer needs.
    Skip,
    /// Write the delta as it was handed over.
    AsHanded,
    /// The store is behind: write the history whole ([`prefer_live`]).
    Whole,
}

/// Whether a whole write takes the engine's live history (at least as long
/// as the one the delta was handed with) rather than the delta's.
pub fn prefer_live(live_len: usize, delta_len: usize) -> bool {
    live_len >= delta_len
}

/// What a write does once its turn has come.
#[derive(Debug)]
#[non_exhaustive]
pub enum WriteStart {
    /// A repair whose work a hand-over queued behind the failure already did.
    Skip,
    /// Write this delta.
    Write(HistoryDelta),
}

/// The rules of the ordered persister (`history_persist.py:236-290`).
pub struct WriteChain {
    state: LevelLock<ChainState>,
}

impl Default for WriteChain {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteChain {
    /// A chain with no write queued.
    pub fn new() -> Self {
        Self {
            state: LevelLock::new(Level::Cell, ChainState::default()),
        }
    }

    /// `behind`: a write was lost and nothing has written whole since.
    pub fn behind(&self) -> bool {
        self.state.with(|state| state.behind)
    }

    /// The store's error that put the chain behind.
    pub fn error(&self) -> Option<PortError> {
        self.state.with(|state| state.error.clone())
    }

    /// A write's turn has come (its prior is done): skip a repair the
    /// chain no longer needs, or write `delta` — whole, from the live history
    /// when it is at least as long, while the store is behind.
    pub fn start(
        &self,
        repair: bool,
        delta: HistoryDelta,
        live: impl FnOnce() -> HistorySnapshot,
    ) -> WriteStart {
        match self.plan_start(repair) {
            StartPlan::Skip => WriteStart::Skip,
            StartPlan::AsHanded => WriteStart::Write(delta),
            StartPlan::Whole => {
                let live = live();
                let history = if prefer_live(live.len(), delta.history.len()) {
                    live
                } else {
                    delta.history
                };
                WriteStart::Write(whole(history, delta.session_state_changed))
            }
        }
    }

    /// What a write does when its turn comes, before it reads anything.
    pub fn plan_start(&self, repair: bool) -> StartPlan {
        let behind = self.behind();
        if repair && !behind {
            StartPlan::Skip
        } else if behind {
            StartPlan::Whole
        } else {
            StartPlan::AsHanded
        }
    }

    /// The write landed: a whole write brings the store up to date.
    pub fn landed(&self, rewritten: bool) {
        if rewritten {
            self.state.with(|state| {
                state.behind = false;
                state.error = None;
            });
        }
    }

    /// The write was lost (`_lost`): the chain is behind; the caller tells
    /// the engine to forget, and queues a repair when this returns true —
    /// a failure that may schedule one, with no repair still running.
    pub fn lost(&self, error: PortError, schedule_repair: bool, repair_running: bool) -> bool {
        self.state.with(|state| {
            state.behind = true;
            state.error = Some(error);
        });
        schedule_repair && !repair_running
    }
}

/// The store's own write: given what changed, make it durable, or fail.
pub type HistoryWrite =
    Arc<dyn Fn(HistoryDelta) -> BoxFuture<'static, Result<(), PortError>> + Send + Sync>;

/// How a Rust host runs a task. The task ends with what the reference's
/// `asyncio.Task` ends with: `Ok` after a write that landed, was skipped or
/// was lost to an `Exception` (handled), `Err` with the error that left
/// `_run` (`history_persist.py:278-280`: a cancellation, or an error the
/// reference's `except Exception` does not catch, an `UnbuiltError` among
/// them).
pub type Spawn = Arc<dyn Fn(BoxFuture<'static, Result<(), PortError>>) + Send + Sync>;

/// The end of one write, awaited by the write behind it and by `flush`.
type Done = Shared<Pin<Box<dyn Future<Output = ()> + Send>>>;

/// One queued write as the persister tracks it.
struct Task {
    id: u64,
    cancel: Arc<CancelToken>,
}

/// A cancellation delivered at the task's next await, as `Task.cancel()`.
#[derive(Default)]
struct CancelToken {
    requested: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if self.requested.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Default)]
struct Tasks {
    next_id: u64,
    tail: Option<(u64, Done)>,
    repair: Option<Done>,
    live: Vec<Task>,
}

/// `OrderedHistoryPersister` for a Rust host: the store's write deferred
/// off the turn, in order, with a flush. Each hand-over is spawned as its
/// own task; [`WriteChain`] decides what each one writes.
pub struct OrderedHistoryPersister {
    write: HistoryWrite,
    spawn: Spawn,
    chain: WriteChain,
    tasks: LevelLock<Tasks>,
}

impl OrderedHistoryPersister {
    /// A persister that hands writes to `write`, each spawned with `spawn`.
    pub fn new(write: HistoryWrite, spawn: Spawn) -> Arc<Self> {
        Arc::new(Self {
            write,
            spawn,
            chain: WriteChain::new(),
            tasks: LevelLock::new(Level::Cell, Tasks::default()),
        })
    }

    /// Writes queued or running.
    pub fn pending(&self) -> usize {
        self.tasks.with(|tasks| tasks.live.len())
    }

    /// Whether a write was lost and nothing has written whole since.
    pub fn behind(&self) -> bool {
        self.chain.behind()
    }

    /// `persist_session_history(engine)`: queue a whole write.
    pub fn persist_session_history(self: &Arc<Self>, engine: Arc<dyn PersistEngine>) {
        let delta = whole(engine.history(), engine.session_state_changed());
        drop(self.enqueue(engine, delta, false));
    }

    /// `persist_history_delta(engine, delta)`: queue behind every earlier
    /// hand-over.
    pub fn persist_history_delta(
        self: &Arc<Self>,
        engine: Arc<dyn PersistEngine>,
        delta: HistoryDelta,
    ) {
        drop(self.enqueue(engine, delta, false));
    }

    /// `flush()`: wait for every queued write; `Err` with the store's error
    /// when the store is behind.
    pub async fn flush(&self) -> Result<(), PersistBehind> {
        loop {
            let tail = self
                .tasks
                .with(|tasks| tasks.tail.as_ref().map(|(_, done)| done.clone()));
            let Some(tail) = tail else {
                break;
            };
            if tail.peek().is_some() {
                // A failing write queues its repair before it finishes, so a
                // tail that is done is the last write there is.
                let current = self
                    .tasks
                    .with(|tasks| tasks.tail.as_ref().map(|(_, d)| d.clone()));
                if current.is_some_and(|d| d.peek().is_some()) {
                    break;
                }
                continue;
            }
            tail.await;
        }
        if self.chain.behind() {
            return Err(PersistBehind(self.chain.error()));
        }
        Ok(())
    }

    /// `cancel()`: cancel every queued write.
    pub fn cancel(&self) {
        let tokens: Vec<Arc<CancelToken>> = self
            .tasks
            .with(|tasks| tasks.live.iter().map(|t| t.cancel.clone()).collect());
        for token in tokens {
            token.request();
        }
    }

    fn enqueue(
        self: &Arc<Self>,
        engine: Arc<dyn PersistEngine>,
        delta: HistoryDelta,
        repair: bool,
    ) -> Done {
        let cancel = Arc::new(CancelToken::default());
        let (finished_tx, finished_rx) = futures::channel::oneshot::channel::<()>();
        let done: Done = (Box::pin(async move {
            let _ = finished_rx.await;
        }) as Pin<Box<dyn Future<Output = ()> + Send>>)
            .shared();
        let (id, prior) = self.tasks.with(|tasks| {
            let id = tasks.next_id;
            tasks.next_id += 1;
            let prior = tasks.tail.replace((id, done.clone())).map(|(_, d)| d);
            tasks.live.push(Task {
                id,
                cancel: cancel.clone(),
            });
            (id, prior)
        });
        let this = Arc::clone(self);
        let job = async move {
            let body = this.clone().run(engine.clone(), delta, prior, repair);
            let outcome = futures::future::select(Box::pin(body), Box::pin(cancel.wait())).await;
            let outcome = match outcome {
                futures::future::Either::Left((outcome, _)) => outcome,
                futures::future::Either::Right(_) => {
                    this.lost(&engine, PortError::cancelled(), false);
                    Err(PortError::cancelled())
                }
            };
            this.tasks
                .with(|tasks| tasks.live.retain(|task| task.id != id));
            let _ = finished_tx.send(());
            outcome
        };
        (self.spawn)(Box::pin(job));
        done
    }

    async fn run(
        self: Arc<Self>,
        engine: Arc<dyn PersistEngine>,
        delta: HistoryDelta,
        prior: Option<Done>,
        repair: bool,
    ) -> Result<(), PortError> {
        if let Some(prior) = prior {
            // Its outcome is its own; this waits only for its turn.
            prior.await;
        }
        let delta = match self.chain.start(repair, delta, || engine.history()) {
            WriteStart::Skip => return Ok(()),
            WriteStart::Write(delta) => delta,
        };
        let rewritten = delta.rewritten;
        match (self.write)(delta).await {
            Ok(()) => {
                self.chain.landed(rewritten);
                Ok(())
            }
            Err(error @ PortError::Cancelled(_)) => {
                // `except asyncio.CancelledError`: lost, no repair, re-raised.
                self.lost(&engine, error.clone(), false);
                Err(error)
            }
            Err(error) => match error.swallow_unless_unbuilt() {
                Ok(error) => {
                    tracing::warn!(target: LOGGER, exc = %error, "{WRITE_FAILED_MESSAGE}");
                    self.lost(&engine, error, !repair);
                    Ok(())
                }
                // What `except Exception` does not catch (an `UnbuiltError`
                // among it) leaves `_run` as the task's error, the write
                // neither lost nor repaired, as the reference's would.
                Err(error) => Err(error),
            },
        }
    }

    fn lost(
        self: &Arc<Self>,
        engine: &Arc<dyn PersistEngine>,
        error: PortError,
        schedule_repair: bool,
    ) {
        let repair_running = self.tasks.with(|tasks| {
            tasks
                .repair
                .as_ref()
                .is_some_and(|done| done.peek().is_none())
        });
        let queue = self.chain.lost(error, schedule_repair, repair_running);
        engine.forget_persisted_history();
        if queue {
            let delta = whole(engine.history(), false);
            let done = self.enqueue(engine.clone(), delta, true);
            self.tasks.with(|tasks| tasks.repair = Some(done));
        }
    }
}

/// `HistoryPersistError`: the store does not hold everything it was handed;
/// the store's own error is the cause.
#[derive(Debug, thiserror::Error)]
#[error("{PERSIST_BEHIND_MESSAGE}")]
#[non_exhaustive]
pub struct PersistBehind(pub Option<PortError>);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::MessageRole;

    fn msg(text: &str) -> Message {
        Message::text_message(MessageRole::User, text)
    }

    #[test]
    fn first_hand_over_is_a_rewrite_then_appends() {
        let mut history: HistorySnapshot = vec![msg("a")].into();
        let delta = history_delta(None, &history, false).unwrap();
        assert!(delta.rewritten);
        let marker = marker_of(&history);
        assert!(history_delta(Some(&marker), &history, false).is_none());
        history.push(msg("b"));
        let delta = history_delta(Some(&marker), &history, false).unwrap();
        assert!(!delta.rewritten);
        assert_eq!(delta.appended.len(), 1);
        assert_eq!(delta.persisted_through, 1);
        // A replaced message is a rewrite.
        let rebuilt: HistorySnapshot = vec![msg("a"), msg("b")].into();
        assert!(
            history_delta(Some(&marker), &rebuilt, false)
                .unwrap()
                .rewritten
        );
        // Nothing ever said and nothing to say.
        assert!(history_delta(None, &HistorySnapshot::new(), false).is_none());
        assert!(history_delta(None, &HistorySnapshot::new(), true).is_some());
    }

    #[test]
    fn rewrite_positions_by_identity() {
        let before: HistorySnapshot = vec![msg("a"), msg("b")].into();
        let mut after = HistorySnapshot::new();
        after.push(before.get_shared(0).unwrap().clone());
        after.push(msg("c"));
        let out = history_rewrite(&before, &after);
        assert_eq!(out["replaced_indices"], serde_json::json!([1]));
        assert_eq!(out["inserted_indices"], serde_json::json!([1]));
    }

    #[test]
    fn chain_rules() {
        let chain = WriteChain::new();
        let history: HistorySnapshot = vec![msg("a")].into();
        assert!(matches!(
            chain.start(true, whole(history.clone(), false), HistorySnapshot::new),
            WriteStart::Skip
        ));
        assert!(chain.lost(PortError::exception(["RuntimeError"], "down"), true, false));
        assert!(!chain.lost(PortError::exception(["RuntimeError"], "down"), true, true));
        let appended = HistoryDelta {
            history: history.clone(),
            appended: history.clone(),
            persisted_through: 0,
            rewritten: false,
            session_state_changed: true,
        };
        let live: HistorySnapshot = vec![msg("a"), msg("b")].into();
        match chain.start(false, appended, || live.clone()) {
            WriteStart::Write(delta) => {
                assert!(delta.rewritten && delta.session_state_changed);
                assert_eq!(delta.history.len(), 2);
            }
            WriteStart::Skip => panic!("a write"),
        }
        chain.landed(true);
        assert!(!chain.behind());
    }
}
