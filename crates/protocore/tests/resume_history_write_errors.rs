// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How a write's error leaves `OrderedHistoryPersister._run`
//! (`history_persist.py:260-287`): an `Exception` is the store's loss (the
//! marker forgotten, a repair queued, `flush` raises); a cancellation is a
//! loss without a repair and the task's own error; an `UnbuiltError` is not
//! caught by `except Exception` and leaves the task as its error, the write
//! neither lost nor repaired.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::FutureExt;
use protocore::contracts::types::{Message, MessageRole};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::engine_view::HistorySnapshot;
use protocore::ports::{PortError, UNBUILT_ERROR};
use protocore::runtime::history_persist::{
    HistoryDelta, HistoryWrite, OrderedHistoryPersister, PersistEngine, PersistMarker, Spawn,
};

struct Engine {
    history: LevelLock<HistorySnapshot>,
    forgotten: AtomicUsize,
}

impl Engine {
    fn new() -> Arc<Self> {
        let history: HistorySnapshot = vec![Message::text_message(MessageRole::User, "a")].into();
        Arc::new(Self {
            history: LevelLock::new(Level::Cell, history),
            forgotten: AtomicUsize::new(0),
        })
    }
}

impl PersistEngine for Engine {
    fn history(&self) -> HistorySnapshot {
        self.history.with(|h| h.clone())
    }
    fn persisted_history_marker(&self) -> Option<PersistMarker> {
        None
    }
    fn session_state_changed(&self) -> bool {
        false
    }
    fn persisted_history_epoch(&self) -> u64 {
        0
    }
    fn note_history_persisted(&self, _history: &HistorySnapshot) {}
    fn note_session_state_persisted(&self) {}
    fn forget_persisted_history(&self) {
        self.forgotten.fetch_add(1, Ordering::SeqCst);
    }
}

type Outcomes = Arc<LevelLock<Vec<tokio::task::JoinHandle<Result<(), PortError>>>>>;

fn persister(error: PortError) -> (Arc<OrderedHistoryPersister>, Outcomes, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let write: HistoryWrite = Arc::new(move |_delta: HistoryDelta| {
        let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
        let error = error.clone();
        async move { if first { Err(error) } else { Ok(()) } }.boxed()
    });
    let outcomes: Outcomes = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    let kept = outcomes.clone();
    let spawn: Spawn = Arc::new(move |job| {
        let handle = tokio::task::spawn(job);
        kept.with(|all| all.push(handle));
    });
    (OrderedHistoryPersister::new(write, spawn), outcomes, calls)
}

async fn settle(outcomes: &Outcomes) -> Vec<Result<(), PortError>> {
    let mut results = Vec::new();
    loop {
        let next = outcomes.with(|all| (!all.is_empty()).then(|| all.remove(0)));
        let Some(handle) = next else {
            break;
        };
        results.push(handle.await.expect("the task ran"));
    }
    results
}

#[tokio::test]
async fn an_unbuilt_write_is_the_tasks_error_and_not_a_lost_write() {
    let unbuilt = PortError::exception([UNBUILT_ERROR, "builtins.Exception"], "x is not built yet");
    let (persister, outcomes, calls) = persister(unbuilt);
    let engine = Engine::new();
    persister.persist_session_history(engine.clone());
    let results = settle(&outcomes).await;
    assert_eq!(results.len(), 1, "no repair is queued");
    let error = results[0]
        .as_ref()
        .expect_err("the task ends with the error");
    assert!(error.is_unbuilt());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(engine.forgotten.load(Ordering::SeqCst), 0);
    assert!(!persister.behind());
}

#[tokio::test]
async fn an_exception_is_a_lost_write_that_is_repaired() {
    let failure = PortError::exception(["builtins.RuntimeError"], "the store is down");
    let (persister, outcomes, calls) = persister(failure);
    let engine = Engine::new();
    persister.persist_session_history(engine.clone());
    let results = settle(&outcomes).await;
    assert_eq!(results.len(), 2, "the write and its repair");
    assert!(results.iter().all(Result::is_ok));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(engine.forgotten.load(Ordering::SeqCst), 1);
    assert!(!persister.behind(), "the repair wrote it whole");
    assert!(persister.flush().await.is_ok());
}

#[tokio::test]
async fn a_cancelled_write_is_lost_unrepaired_and_the_tasks_error() {
    let (persister, outcomes, _calls) = persister(PortError::cancelled());
    let engine = Engine::new();
    persister.persist_session_history(engine.clone());
    let results = settle(&outcomes).await;
    assert_eq!(results.len(), 1);
    assert!(matches!(results[0], Err(PortError::Cancelled(_))));
    assert_eq!(engine.forgotten.load(Ordering::SeqCst), 1);
    assert!(persister.flush().await.is_err());
}
