// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine.history`: the pin's `list[Message]` as a live sequence over the
//! crate engine's history.
//!
//! The crate keeps the history as a persistent list of shared messages
//! (`HistorySnapshot`) and sizes it as it is set (`QueryEngine::set_history`
//! pays the token estimate of what was added, so a turn pays only for its own
//! tail). Every write from Python goes through `set_history`: `append` and
//! `extend` push onto the snapshot (amortised constant time, no message
//! copied), and the rarer writes (`insert`, `pop`, `remove`, `sort`, slices,
//! `__setitem__`, `__delitem__`) rebuild the list once.
//!
//! **Identity.** A message object put in from Python is the object read back
//! (`engine.history[-1] is msg`): the sequence remembers the Python object of
//! each message allocation it holds, keyed by the allocation's address, and
//! drops entries for allocations no longer in the history. A message the
//! turn appended natively gets one Python object the first time it is read,
//! and keeps it.
//!
//! **A message changed in place.** On the pin the history holds the Python
//! objects, so `engine.history[-1].metadata.pop(k)` is what the turn reads
//! next. Here the turn reads the crate's messages, and Python changes a
//! container the message handed out without a call the extension sees. So
//! the sequence keeps the messages that have handed out something that can
//! change ([`Watch`]), and [`EngineHistory::sync`] looks at each of them
//! (`types::message_standing`: a few dictionary reads when nothing changed)
//! and puts the value a changed one stands for now into the engine's
//! history, in its place, as one write under the engine's lock. The Python
//! object stays the object of that place. `sync` runs before a native read
//! of the history ([`look`], the engine's `look_before_history`), and only
//! when code of the host ran since the last one: a call from Python that
//! reaches the engine (`QueryEngineCore::engine`), a step of the turn's
//! consumer and the answer of a call into the host (`rt::drive`:
//! `after_host`) each leave a note, and the read takes it. A message
//! nothing but itself holds any more takes back what it handed out and is
//! not watched until it hands something out again
//! (`types::rest_message`).
//!
//! A message is found by the allocation it was made over: the types area
//! tells every hand-out (`types::model::on_handed_out`) and the address
//! goes into one log of the process, which each history reads from where it
//! stopped; so a message held by two histories is looked at by both. A
//! history that fell further behind than the log keeps looks at all of its
//! objects once. Nothing is paid while no message of the process has handed
//! anything out, and a history with no such message pays two atomic reads.
//!
//! What differs from the pin's list: `h = engine.history; engine.history = []`
//! leaves `h` reading the engine's new history (the sequence is bound to the
//! engine, not to one list).

use std::collections::{HashMap, HashSet, VecDeque};

use indexmap::IndexMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use protocore::exec::lock::{Level, LevelLock};
use pyo3::exceptions::{PyIndexError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySlice};

use protocore::contracts::types::Message;
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query_engine::QueryEngine;

use crate::compat::convert::{model_from_host, model_to_host};
use crate::types::contracts::types::{
    Standing, message_allocation, message_held_alone, message_standing, message_standing_knowing,
    rest_message, shared_message,
};

const MESSAGE: &str = "protocore.contracts.types.Message";

#[pyclass(
    module = "protocore.runtime.query_engine",
    name = "EngineHistory",
    sequence
)]
pub(crate) struct EngineHistory {
    engine: QueryEngine,
    /// Allocation address -> the Python object of that message.
    objects: Py<PyDict>,
    /// The messages that can change in place.
    watch: Arc<Watch>,
    /// The watched messages, by the address of their Python object, in the
    /// order they were first watched: the object and the allocation the
    /// history holds for it.
    open: LevelLock<Open>,
    /// A sync is running (a finaliser it sets off does not start another).
    syncing: AtomicBool,
    /// The engine history's `dropped` when `objects` last let go of the
    /// objects of messages it no longer holds ([`Self::forget_dropped`]).
    forgot: AtomicU64,
}

crate::gc::gc_class!(EngineHistory {
    traverse: [objects, open],
    clear: [open]
});

/// The watched messages of a history, by the address of the Python object.
type Open = IndexMap<usize, Opened>;

/// A message of a history that has handed out something that can change.
struct Opened {
    object: Py<PyAny>,
    held: Arc<Message>,
    /// Looks left before the next try to let the message rest
    /// ([`EngineHistory::rests`]), and how many tries failed in a row: a
    /// message a host keeps an alias of is tried less and less often, so a
    /// look at it costs what it cost before there was a rest. Leaving a try
    /// out only keeps a message watched.
    rest_in: u16,
    failed_rests: u8,
    /// Whether `held`'s blocks and reasoning items are those of the
    /// allocation the object was made over, once a look compared them
    /// (`types::message_standing_knowing`); emptied when `held` changes.
    rest_known: Option<bool>,
    /// Nothing of the host can reach the message: the history's own
    /// references are all it has, no weak reference but the persisted
    /// marker's names it, and nothing but the message reaches what it handed
    /// out (`EngineHistory::seals`). A look passes it by until the history
    /// hands the object out again (`object_of`, the marker read).
    sealed: bool,
}

crate::gc::trace_fields!(Opened { object });

/// The most looks between two tries to let a message rest.
const REST_BACKOFF_MAX: u8 = 6;

/// What a history shares with whoever has to know, without the GIL,
/// whether a sync has anything to look at.
pub(crate) struct Watch {
    /// Code of the host ran since the messages were last looked at.
    host_ran: AtomicBool,
    /// How many messages the history watches.
    open: AtomicUsize,
    /// How far into the log of hand-outs the history has read.
    seen: AtomicU64,
    /// The last look met a message that does not read back as a message
    /// (a value that is not data in its metadata): what was wrong, until a
    /// look reads every watched message again.
    failed: LevelLock<Option<String>>,
    /// `failed` is set: read without the lock.
    has_failed: AtomicBool,
}

impl Watch {
    /// A watch that has read the log up to now: a history made now holds
    /// no object yet.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            host_ran: AtomicBool::new(false),
            open: AtomicUsize::new(0),
            seen: AtomicU64::new(HANDED_OUT.load(Ordering::Acquire)),
            failed: LevelLock::new(Level::Cell, None),
            has_failed: AtomicBool::new(false),
        })
    }

    /// What the last look could not read, when it could not: the history
    /// then holds the message as it was before, which is not what the
    /// reference would read. Told to the host at the next place that can
    /// raise ([`look_failure`]).
    pub(crate) fn failure(&self) -> Option<String> {
        if !self.has_failed.load(Ordering::Acquire) {
            return None;
        }
        self.failed.with(|failed| failed.clone())
    }

    fn fail(&self, what: String) {
        self.failed.with(|failed| *failed = Some(what));
        self.has_failed.store(true, Ordering::Release);
    }

    fn clear_failure(&self) {
        if self.has_failed.swap(false, Ordering::AcqRel) {
            self.failed.with(|failed| *failed = None);
        }
    }

    /// Code of the host ran (or may have: a call from Python reached the
    /// engine): the next native read of the history looks first.
    pub(crate) fn mark(&self) {
        self.host_ran.store(true, Ordering::Release);
    }

    /// A look is made right now: the note that code of the host ran is
    /// taken by it.
    pub(crate) fn looked(&self) {
        self.host_ran.store(false, Ordering::Release);
    }

    /// Whether code of the host ran since this was last asked.
    fn take_host_ran(&self) -> bool {
        self.host_ran.load(Ordering::Acquire) && self.host_ran.swap(false, Ordering::AcqRel)
    }

    /// Whether a sync could find a message that changed: one is watched,
    /// or a message of the process has handed something out since.
    pub(crate) fn may_have_changed(&self) -> bool {
        self.open.load(Ordering::Acquire) > 0
            || self.seen.load(Ordering::Acquire) != HANDED_OUT.load(Ordering::Acquire)
    }
}

/// How many hand-outs the log keeps: a history further behind looks at all
/// of its objects instead.
const LOG_KEPT: usize = 8192;

/// How many hand-outs of messages the process has seen.
static HANDED_OUT: AtomicU64 = AtomicU64::new(0);

/// The allocations of the messages that handed something out, the last
/// [`LOG_KEPT`] of them; `first` is the number of the oldest one kept.
struct Log {
    first: u64,
    allocations: VecDeque<usize>,
}

static LOG: LevelLock<Log> = LevelLock::new(
    Level::Cell,
    Log {
        first: 0,
        allocations: VecDeque::new(),
    },
);

/// The engine's look before a native read of its history
/// (`QueryEngine::look_before_history`): when code of the host ran since
/// the last one and a message of the history could have been changed in
/// place, [`EngineHistory::sync`] of the engine `weak` refers to. Called
/// with no native lock held, on the thread that reads.
///
/// The sync needs the GIL. A thread that is not the runtime's takes it
/// here (the loop's thread polling the turn, a host thread calling in,
/// holds it already). A worker of the runtime never takes the GIL: it
/// asks the loop, through its drive's queue, and waits for the answer, as
/// it does for the loop's clock; the loop's thread never waits for a
/// worker, so the wait ends. Where neither can be done the note stays for
/// the next reader that can.
///
/// The lists of the host's the live-control queues hold are put into the
/// state in the same look, when one is held and code of the host ran
/// (`state_list::QueueWatch::due`): one hand-over to the loop for both.
pub(crate) fn look(
    watch: &Arc<Watch>,
    queues: &Arc<super::state_list::QueueWatch>,
    weak: &Arc<Py<PyAny>>,
) {
    let history = watch.take_host_ran() && watch.may_have_changed();
    // The live-control queues are looked at too, when due
    // (`state_list::QueueWatch::due`): one hand-over to the loop for both.
    let queued = queues.due();
    if !history && !queued {
        return;
    }
    let sync = {
        let weak = weak.clone();
        let settle = queued.then(|| super::state_list::settle_of(&weak));
        move |py: Python<'_>| {
            if history
                && let Ok(engine) = weak.bind(py).call0()
                && let Ok(core) = engine.cast::<super::core::QueryEngineCore>()
            {
                // No caller to raise to from inside a read: the watch keeps
                // what went wrong, and the next place that can raise does
                // (`Watch::failure`).
                let _ = core.get().sync_history(py);
            }
            if let Some(settle) = settle {
                settle(py);
            }
        }
    };
    let missed = || {
        if history {
            watch.mark();
        }
        if queued {
            queues.mark();
        }
    };
    if crate::rt::runtime::on_runtime_thread() {
        match crate::rt::drive::current_drive() {
            Some(drive) => {
                let looked = drive.on_loop_blocking(move |py| {
                    sync(py);
                    Some(())
                });
                if looked.is_none() {
                    missed();
                }
            }
            None => missed(),
        }
    } else if protocore::exec::lock::locks_held() == 0 {
        if crate::rt::gil::py_try_enter(sync).is_err() {
            missed();
        }
    } else {
        missed();
    }
}

/// The error a host meets once a look could not read a message of the
/// history ([`Watch::failure`]): the reference holds any value in a
/// message's metadata, the crate's history only data, so the history holds
/// that message as it was before, and nothing native is read past it
/// without saying so.
pub(crate) fn look_failure(what: &str) -> PyErr {
    crate::surface::unbuilt::note_unbuilt_hit();
    crate::surface::unbuilt::UnbuiltError::new_err(format!(
        "a message of engine.history changed in place no longer reads as a message ({what}): \
         a value that is not data in a message is not built yet: its native translation \
         (area engine-surface) has not landed in this wheel"
    ))
}

/// The types area's hook: `object` wrote fields into its dictionary.
pub(crate) fn note_handed_out(object: &Bound<'_, PyAny>) {
    let Some(allocation) = message_allocation(object) else {
        return;
    };
    LOG.with(|log| {
        log.allocations.push_back(key(&allocation));
        if log.allocations.len() > LOG_KEPT {
            log.allocations.pop_front();
            log.first += 1;
        }
        HANDED_OUT.fetch_add(1, Ordering::Release);
    });
}

/// A `dropped` no engine history has: the first look at a history made
/// from one (`EngineHistory::forget_dropped`) reads it whole.
fn engine_dropped_never() -> u64 {
    0
}

/// The shared messages of `history`, in order.
fn shared(history: &HistorySnapshot) -> impl Iterator<Item = &Arc<Message>> {
    (0..history.len()).filter_map(|i| history.get_shared(i))
}

pub(crate) fn key(message: &Arc<Message>) -> usize {
    Arc::as_ptr(message) as usize
}

impl EngineHistory {
    pub(crate) fn new(py: Python<'_>, engine: QueryEngine, watch: Arc<Watch>) -> Self {
        Self {
            engine,
            objects: PyDict::new(py).unbind(),
            watch,
            open: LevelLock::new(Level::Cell, IndexMap::new()),
            syncing: AtomicBool::new(false),
            forgot: AtomicU64::new(engine_dropped_never()),
        }
    }

    /// Watch `object`, the object of `held` in this history, unless it is
    /// watched already.
    fn watch(&self, object: &Bound<'_, PyAny>, held: &Arc<Message>) {
        let entry = Opened {
            object: object.clone().unbind(),
            held: held.clone(),
            rest_in: 0,
            failed_rests: 0,
            rest_known: None,
            sealed: false,
        };
        let at = object.as_ptr() as usize;
        // Not added twice; the entry not added is released after the lock.
        let spare = self.open.with(|open| {
            if open.contains_key(&at) {
                Some(entry)
            } else {
                open.insert(at, entry);
                self.watch.open.store(open.len(), Ordering::Release);
                None
            }
        });
        drop(spare);
    }

    /// Put the messages Python changed in place into the engine's history
    /// as they stand now. See the module's notes.
    ///
    /// `noted` is the persisted marker's tuple of weak references
    /// (`bind/resume/history_marker.rs`), when the engine keeps one: the
    /// only weak references a sealed message may have.
    pub(crate) fn sync(&self, py: Python<'_>, noted: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
        if !self.watch.may_have_changed() {
            // Nothing watched: nothing that fails to read either.
            self.watch.clear_failure();
            return Ok(());
        }
        if self.syncing.swap(true, Ordering::AcqRel) {
            // A finaliser the running sync set off reads the history: the
            // running sync took its entries before that code ran, so the
            // note that code of the host ran stays for the next reader.
            self.watch.mark();
            return Ok(());
        }
        struct Done<'a>(&'a AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _done = Done(&self.syncing);
        self.read_log(py)?;
        // Taken out of the lock while Python is read.
        let mut open = self.open.with(std::mem::take);
        let mut swaps: HashMap<usize, Arc<Message>> = HashMap::new();
        let mut failed = None;
        let mut noted_refs: Option<HashSet<usize>> = None;
        let mut gone_entries = Vec::new();
        let mut kept = std::mem::take(&mut open);
        let mut index = 0;
        while index < kept.len() {
            let entry = &mut kept[index];
            if entry.sealed {
                index += 1;
                continue;
            }
            match message_standing_knowing(
                entry.object.bind(py),
                &entry.held,
                &mut entry.rest_known,
            ) {
                Ok(Standing::Fixed) => {
                    gone_entries.push(kept.swap_remove_index(index));
                    continue;
                }
                // Nothing but the message holds what it handed out: taken
                // back, it stands for its own allocation until it hands
                // something out again, which the log then tells.
                Ok(Standing::Same) if self.rests(py, entry)? => {
                    gone_entries.push(kept.swap_remove_index(index));
                    continue;
                }
                Ok(Standing::Same) => {
                    entry.sealed = Self::seals(py, entry, noted, &mut noted_refs)?;
                }
                Ok(Standing::Changed(now)) => {
                    swaps.insert(key(&entry.held), now.clone());
                    entry.held = now;
                    entry.rest_known = None;
                }
                Err(err) => {
                    // What Python put there is not a message any more: it
                    // stays watched, the others are still looked at, and
                    // the first such error is what the host is told.
                    if failed.is_none() {
                        failed = Some(err);
                    }
                }
            }
            index += 1;
        }
        drop(gone_entries);
        if !swaps.is_empty() {
            let found = self.swap(&swaps);
            let objects = self.objects.bind(py);
            // A message the history no longer holds is not watched.
            let mut gone = Vec::new();
            let old_of: HashMap<usize, usize> =
                swaps.iter().map(|(old, new)| (key(new), *old)).collect();
            kept.retain(|_, entry| {
                let now = key(&entry.held);
                let Some(old) = old_of.get(&now) else {
                    return true;
                };
                let _ = objects.del_item(*old);
                if found.contains(old) {
                    let _ = objects.set_item(now, entry.object.bind(py));
                    true
                } else {
                    gone.push(entry.object.clone_ref(py));
                    false
                }
            });
            drop(gone);
        }
        // Back under the lock, with what was watched meanwhile.
        let displaced = self.open.with(|open| {
            let added = std::mem::replace(open, kept);
            let mut twice = Vec::new();
            for (at, entry) in added {
                if open.contains_key(&at) {
                    twice.push(entry);
                } else {
                    open.insert(at, entry);
                }
            }
            self.watch.open.store(open.len(), Ordering::Release);
            twice
        });
        // Released after the lock, as every Python object is.
        drop(displaced);
        match failed {
            Some(err) => {
                self.watch.fail(err.to_string());
                Err(err)
            }
            None => {
                self.watch.clear_failure();
                Ok(())
            }
        }
    }

    /// Whether nothing of the host can reach `entry`'s message, which was
    /// just found to stand for what the history holds for it: its object is
    /// referenced by the history alone (its object map and its watch); no
    /// weak reference names it but one the persisted marker `noted` holds,
    /// itself held by nothing else; and nothing but the message reaches what
    /// it handed out (`types::message_held_alone`). Then nothing changes it
    /// in place until the history hands it out again, and a look passes it
    /// by. A doubt is a `false`: the message is looked at as before.
    fn seals(
        py: Python<'_>,
        entry: &Opened,
        noted: Option<&Bound<'_, PyAny>>,
        noted_refs: &mut Option<HashSet<usize>>,
    ) -> PyResult<bool> {
        static GETWEAKREFS: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
        let object = entry.object.bind(py);
        // The history's object map and its watch.
        if crate::rt::pyobj::refcnt(object) != 2 {
            return Ok(false);
        }
        let refs = GETWEAKREFS
            .get_or_try_init(py, || -> PyResult<Py<PyAny>> {
                Ok(py.import("weakref")?.getattr("getweakrefs")?.unbind())
            })?
            .bind(py)
            .call1((object,))?;
        let refs = refs.cast_into::<PyList>()?;
        match refs.len() {
            0 => {}
            1 => {
                let Some(noted) = noted else {
                    return Ok(false);
                };
                // The marker's tuple is the engine's alone: the engine's
                // objects hold it, and the read that handed it here.
                if crate::rt::pyobj::refcnt(noted) != 2 {
                    return Ok(false);
                }
                let members = match noted_refs {
                    Some(members) => members,
                    None => {
                        let tuple = noted.cast::<pyo3::types::PyTuple>()?;
                        noted_refs.insert(tuple.iter().map(|r| r.as_ptr() as usize).collect())
                    }
                };
                let weak = refs.get_item(0)?;
                // The marker's tuple, the list and `weak` here.
                if !members.contains(&(weak.as_ptr() as usize))
                    || crate::rt::pyobj::refcnt(&weak) != 3
                {
                    return Ok(false);
                }
            }
            _ => return Ok(false),
        }
        drop(refs);
        message_held_alone(object)
    }

    /// Every watched message may be reached by the host again: the engine
    /// handed out the marker's weak references to them.
    pub(crate) fn unseal_all(&self) {
        self.open
            .with(|open| open.values_mut().for_each(|entry| entry.sealed = false));
    }

    /// Whether `entry`'s message, which stands for what the history holds
    /// for it, took back what it handed out (`types::rest_message`). Only
    /// a message that stands for its own allocation: one changed in place
    /// before stands for a value its allocation does not hold.
    fn rests(&self, py: Python<'_>, entry: &mut Opened) -> PyResult<bool> {
        if entry.rest_in > 0 {
            entry.rest_in -= 1;
            return Ok(false);
        }
        let object = entry.object.bind(py);
        let rested = message_allocation(object).is_some_and(|own| Arc::ptr_eq(&own, &entry.held))
            && rest_message(object)?;
        if !rested {
            // 1, 2, 4, ... 64 looks until the next try.
            entry.rest_in = 1u16 << entry.failed_rests;
            entry.failed_rests = (entry.failed_rests + 1).min(REST_BACKOFF_MAX);
        }
        Ok(rested)
    }

    /// Watch the objects of this history that handed something out since
    /// the log was last read.
    fn read_log(&self, py: Python<'_>) -> PyResult<()> {
        let seen = self.watch.seen.load(Ordering::Acquire);
        let (upto, fresh) = LOG.with(|log| {
            let upto = log.first + log.allocations.len() as u64;
            let fresh: Option<Vec<usize>> = (seen >= log.first).then(|| {
                let skip = usize::try_from(seen - log.first).unwrap_or(usize::MAX);
                log.allocations.iter().skip(skip).copied().collect()
            });
            (upto, fresh)
        });
        if upto == seen {
            return Ok(());
        }
        self.watch.seen.store(upto, Ordering::Release);
        let objects = self.objects.bind(py);
        let candidates: Vec<Bound<'_, PyAny>> = match fresh {
            Some(allocations) => {
                let mut found = Vec::new();
                let mut looked: HashSet<usize> = HashSet::new();
                for allocation in allocations {
                    if looked.insert(allocation)
                        && let Some(object) = objects.get_item(allocation)?
                    {
                        found.push(object);
                    }
                }
                found
            }
            // Further behind than the log keeps: every object, once.
            None => objects.values().iter().collect(),
        };
        for object in candidates {
            // The allocation the history holds for the object, when the
            // object still stands for the one it was made over.
            if let Some(held) = message_allocation(&object)
                && objects
                    .get_item(key(&held))?
                    .is_some_and(|found| found.is(&object))
            {
                self.watch(&object, &held);
            }
        }
        Ok(())
    }

    /// Put each new message of `swaps` where its old one (by allocation)
    /// stands in the engine's history, as one write; the old allocations
    /// that were there.
    fn swap(&self, swaps: &HashMap<usize, Arc<Message>>) -> HashSet<usize> {
        let mut found = HashSet::new();
        let rebuilt = self.engine.with_state_host(|s| {
            let rebuilt: HistorySnapshot = s
                .history
                .held_for_look()
                .iter_shared()
                .map(|message| match swaps.get(&key(message)) {
                    Some(new) => {
                        found.insert(key(message));
                        new.clone()
                    }
                    None => message.clone(),
                })
                .collect();
            if found.is_empty() {
                return None;
            }
            s.history.set_in_place(rebuilt.clone());
            Some(rebuilt)
        });
        // Sized as it is set, as every write of the history is.
        if let Some(rebuilt) = rebuilt {
            self.engine.estimate_history(&rebuilt);
        }
        found
    }

    /// The Python object of a message of the history, made when it has
    /// none yet: what `list(engine.history)` and a request built over the
    /// history hand the host for it.
    pub(crate) fn object_of(&self, py: Python<'_>, message: &Arc<Message>) -> PyResult<Py<PyAny>> {
        let objects = self.objects.bind(py);
        if let Some(found) = objects.get_item(key(message))? {
            // Handed out: the host can reach it from here on.
            if self.watch.open.load(Ordering::Acquire) > 0 {
                let at = found.as_ptr() as usize;
                self.open.with(|open| {
                    if let Some(entry) = open.get_mut(&at) {
                        entry.sealed = false;
                    }
                });
            }
            return Ok(found.unbind());
        }
        let made = model_to_host(py, MESSAGE, &**message)?;
        objects.set_item(key(message), &made)?;
        Ok(made)
    }

    /// The history as a reader sees it (after a look), for a reader of the
    /// engine's own that hands none of its objects to the host
    /// ([`Self::object_kept`]).
    pub(crate) fn snapshot_kept(&self) -> HistorySnapshot {
        self.snapshot()
    }

    /// The Python object of `message`, a message of the history, when one
    /// was made: unlike [`Self::object_of`] it is not handed to the host, so
    /// a message nothing of the host reaches stays passed by
    /// (`Opened::sealed`). For a comparison by identity of the engine's own.
    pub(crate) fn object_kept<'py>(
        &self,
        py: Python<'py>,
        message: &Arc<Message>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        self.objects.bind(py).get_item(key(message))
    }

    /// The Python objects of `view`, a view the turn made over this history
    /// (`_llm_history`): a message of the history is its object, as the
    /// reference's view holds the history's own objects; a message the view
    /// made itself (an evicted or trimmed copy) is a new object.
    pub(crate) fn view_objects(
        &self,
        py: Python<'_>,
        view: &[Arc<Message>],
    ) -> PyResult<Vec<Py<PyAny>>> {
        let members = self.members();
        view.iter()
            .map(|message| {
                if members.contains(&key(message)) {
                    self.object_of(py, message)
                } else {
                    model_to_host(py, MESSAGE, &**message)
                }
            })
            .collect()
    }

    /// The allocations of the messages the history holds now (keys of
    /// [`Self::object_of`]).
    pub(crate) fn members(&self) -> HashSet<usize> {
        shared(&self.snapshot()).map(key).collect()
    }

    /// The crate's message of a Python one, remembered as its object.
    ///
    /// An object the history watches is first held against what the history
    /// holds for it: when it still stands for that, that allocation is the
    /// message, and nothing is read back from Python (a history assigned its
    /// own objects again shares every message it had).
    pub(crate) fn message_of(&self, obj: &Bound<'_, PyAny>) -> PyResult<Arc<Message>> {
        let at = obj.as_ptr() as usize;
        if let Some((held, known)) = self.open.with(|open| {
            open.get_mut(&at).map(|e| {
                e.sealed = false;
                (e.held.clone(), e.rest_known)
            })
        }) {
            let mut rest_known = known;
            let same = matches!(
                message_standing_knowing(obj, &held, &mut rest_known)?,
                Standing::Same
            );
            if known.is_none() && rest_known.is_some() {
                self.open.with(|open| {
                    if let Some(entry) = open.get_mut(&at)
                        && Arc::ptr_eq(&entry.held, &held)
                    {
                        entry.rest_known = rest_known;
                    }
                });
            }
            // A watched object is the object map's for what the history
            // holds for it (`watch`, `swap` and `store` keep it so).
            if same {
                return Ok(held);
            }
        }
        let message = match shared_message(obj) {
            Some(shared) => shared,
            None => Arc::new(model_from_host::<Message>(obj, MESSAGE)?),
        };
        self.objects.bind(obj.py()).set_item(key(&message), obj)?;
        // A message that has handed something out already is watched from
        // the moment it is put in.
        if !matches!(message_standing(obj, &message)?, Standing::Fixed) {
            self.watch(obj, &message);
        }
        Ok(message)
    }

    fn snapshot(&self) -> HistorySnapshot {
        self.engine.history()
    }

    /// Store `history`, then forget the objects of allocations it no longer
    /// holds ([`Self::forget_dropped`]).
    fn store(&self, py: Python<'_>, history: HistorySnapshot) -> PyResult<()> {
        self.engine.set_history(history);
        self.forget_dropped(py)
    }

    /// Forget the objects of the allocations the engine's history no longer
    /// holds, when a write since the last time left one out
    /// (`LiveHistory::dropped`): a write from Python or one of the turn's
    /// own (a compaction, a rewrite). Only such a write leaves an object
    /// behind (an append adds one of each), so a turn that only appends pays
    /// one read of the engine's state here; a message the history let go of
    /// is then not kept alive by its object (`weakref` to it dies, as on the
    /// pin's list). Called after a write from Python and, for the turn's
    /// writes, before code of the host runs (`rt::drive`: `before_host`).
    pub(crate) fn forget_dropped(&self, py: Python<'_>) -> PyResult<()> {
        let dropped = self.engine.history_dropped();
        if self.forgot.load(Ordering::Acquire) == dropped {
            return Ok(());
        }
        self.forget_unheld(py)?;
        self.forgot.store(dropped, Ordering::Release);
        Ok(())
    }

    /// [`Self::forget_dropped`] whatever the history's `dropped` says.
    fn forget_unheld(&self, py: Python<'_>) -> PyResult<()> {
        let objects = self.objects.bind(py);
        if !objects.is_empty() {
            let kept = PyDict::new(py);
            // The allocations alone, not the messages: no look first (one
            // that puts a changed message in its place moves its object
            // along with it, `sync`).
            let snapshot = self
                .engine
                .with_state_host(|s| s.history.held_for_look().clone());
            for message in shared(&snapshot) {
                if let Some(found) = objects.get_item(key(message))? {
                    kept.set_item(key(message), found)?;
                }
            }
            if kept.len() == objects.len() {
                return Ok(());
            }
            objects.clear();
            objects.update(kept.as_mapping())?;
            // And the watch lets go of what the history let go of.
            let mut alive: HashMap<usize, usize> = HashMap::with_capacity(kept.len());
            for (allocation, object) in kept.iter() {
                alive.insert(allocation.extract::<usize>()?, object.as_ptr() as usize);
            }
            let mut gone = Vec::new();
            self.open.with(|open| {
                open.retain(|at, entry| {
                    let still = alive.get(&key(&entry.held)).copied() == Some(*at);
                    if !still {
                        gone.push(entry.object.clone_ref(py));
                    }
                    still
                });
                self.watch.open.store(open.len(), Ordering::Release);
            });
            drop(gone);
        }
        Ok(())
    }

    /// The history as a new Python list of its objects.
    pub(crate) fn to_list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let snapshot = self.snapshot();
        let mut items = Vec::with_capacity(snapshot.len());
        for message in shared(&snapshot) {
            items.push(self.object_of(py, message)?);
        }
        PyList::new(py, items)
    }

    /// Replace the history with the messages of `items` (any iterable).
    pub(crate) fn assign(&self, items: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = items.py();
        let history = self.snapshot_of(items)?;
        self.store(py, history)
    }

    /// The messages of `items` (any iterable) as a history, each remembered
    /// as its Python object, without storing it (`replace_history` stores
    /// it together with what it retires).
    pub(crate) fn snapshot_of(&self, items: &Bound<'_, PyAny>) -> PyResult<HistorySnapshot> {
        let mut history = HistorySnapshot::new();
        for item in items.try_iter()? {
            history.push(self.message_of(&item?)?);
        }
        Ok(history)
    }

    /// Run `f` on a list of the history and store what it leaves.
    fn through_list<R>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&Bound<'_, PyList>) -> PyResult<R>,
    ) -> PyResult<R> {
        let list = self.to_list(py)?;
        let out = f(&list)?;
        self.assign(list.as_any())?;
        Ok(out)
    }

    fn index_of(&self, index: isize) -> PyResult<usize> {
        let len = self.snapshot().len() as isize;
        let at = if index < 0 { index + len } else { index };
        if at < 0 || at >= len {
            return Err(PyIndexError::new_err("list index out of range"));
        }
        Ok(at as usize)
    }
}

#[pymethods]
impl EngineHistory {
    fn __len__(&self) -> usize {
        self.snapshot().len()
    }

    fn __getitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if index.is_instance_of::<PySlice>() {
            return Ok(self.to_list(py)?.as_any().get_item(index)?.unbind());
        }
        let at = self.index_of(index.extract::<isize>()?)?;
        let snapshot = self.snapshot();
        let message = snapshot
            .get_shared(at)
            .ok_or_else(|| PyIndexError::new_err("list index out of range"))?;
        self.object_of(py, message)
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        index: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.through_list(py, |list| list.as_any().set_item(index, value))
    }

    fn __delitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<()> {
        self.through_list(py, |list| list.as_any().del_item(index))
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.to_list(py)?.try_iter()?.into_any().unbind())
    }

    fn __reversed__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let list = self.to_list(py)?;
        list.reverse()?;
        Ok(list.try_iter()?.into_any().unbind())
    }

    fn __contains__(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.to_list(py)?.contains(value)
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mine = self.to_list(py)?;
        let theirs = match other.cast::<EngineHistory>() {
            Ok(h) => h.borrow().to_list(py)?.into_any(),
            Err(_) if other.is_instance_of::<PyList>() => other.clone(),
            Err(_) => return Ok(py.NotImplemented()),
        };
        Ok(mine
            .eq(theirs)?
            .into_pyobject(py)?
            .to_owned()
            .into_any()
            .unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.to_list(py)?.repr()?.to_string())
    }

    fn __bool__(&self) -> bool {
        !self.snapshot().is_empty()
    }

    fn __iadd__(slf: PyRef<'_, Self>, items: &Bound<'_, PyAny>) -> PyResult<()> {
        slf.extend(items)
    }

    fn __add__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if !other.is_instance_of::<PyList>() && other.cast::<EngineHistory>().is_err() {
            return Err(PyTypeError::new_err(format!(
                "can only concatenate list (not \"{}\") to list",
                other.get_type().name()?
            )));
        }
        let list = self.to_list(py)?;
        for item in other.try_iter()? {
            list.append(item?)?;
        }
        Ok(list.into_any().unbind())
    }

    /// `history.append(m)`: pushed onto the shared list; the estimate pays
    /// for `m` only.
    fn append(&self, message: &Bound<'_, PyAny>) -> PyResult<()> {
        let pushed = self.snapshot().pushed(self.message_of(message)?);
        self.store(message.py(), pushed)
    }

    fn extend(&self, items: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = items.py();
        let mut history = self.snapshot();
        for item in items.try_iter()? {
            history.push(self.message_of(&item?)?);
        }
        self.store(py, history)
    }

    fn insert(&self, py: Python<'_>, index: isize, message: &Bound<'_, PyAny>) -> PyResult<()> {
        self.through_list(py, |list| {
            list.call_method1("insert", (index, message)).map(|_| ())
        })
    }

    #[pyo3(signature = (index = -1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        if self.snapshot().is_empty() {
            return Err(PyIndexError::new_err("pop from empty list"));
        }
        self.through_list(py, |list| Ok(list.call_method1("pop", (index,))?.unbind()))
    }

    fn remove(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.through_list(py, |list| list.call_method1("remove", (value,)).map(|_| ()))
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        self.store(py, HistorySnapshot::new())
    }

    #[pyo3(signature = (value, *args))]
    fn index(
        &self,
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        args: &Bound<'_, pyo3::types::PyTuple>,
    ) -> PyResult<Py<PyAny>> {
        let list = self.to_list(py)?;
        let mut call = vec![value.clone()];
        call.extend(args.iter());
        Ok(list
            .call_method1("index", pyo3::types::PyTuple::new(py, call)?)?
            .unbind())
    }

    fn count(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Ok(self.to_list(py)?.call_method1("count", (value,))?.unbind())
    }

    fn reverse(&self, py: Python<'_>) -> PyResult<()> {
        self.through_list(py, |list| list.reverse())
    }

    #[pyo3(signature = (**kwargs))]
    fn sort(&self, py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        self.through_list(py, |list| list.call_method("sort", (), kwargs).map(|_| ()))
    }

    fn copy(&self, py: Python<'_>) -> PyResult<Py<PyList>> {
        Ok(self.to_list(py)?.unbind())
    }
}

/// How many messages the sequence watches, for the binding's tests.
#[cfg(feature = "rt-testing")]
#[pymethods]
impl EngineHistory {
    fn _watched(&self) -> usize {
        self.watch.open.load(Ordering::Acquire)
    }

    /// How many watched messages a look passes by (`Opened::sealed`).
    fn _sealed(&self) -> usize {
        self.open
            .with(|open| open.values().filter(|entry| entry.sealed).count())
    }

    /// The address of the allocation the engine's history holds at each
    /// place, in order.
    fn _allocations(&self) -> Vec<usize> {
        shared(&self.snapshot()).map(key).collect()
    }

    /// How many times a look compared a changed message's blocks and
    /// reasoning items with those of the allocation it was made over.
    fn _rest_compares(&self) -> u64 {
        crate::types::contracts::types::rest_compares()
    }
}
