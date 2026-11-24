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

use std::collections::VecDeque;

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
    Standing, has_no_weakrefs, message_allocation, message_held_alone, message_standing,
    message_standing_printed, rest_message, shared_message,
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
    /// The objects (by address) that took back what they handed out
    /// ([`Self::rests`]) once. A host that reads such a message again is one
    /// that reads it every round: it keeps what it handed out, sealed while
    /// nothing of the host reaches it, instead of making it again after
    /// every look.
    rested: LevelLock<AddressSet>,
    /// How many watched messages a look has to look at: those not sealed.
    /// Every place that makes one (a message watched, a sealed one handed
    /// out again) adds one; a look takes the number, looks at that many and
    /// puts back those it could not seal. A look that finds none has nothing
    /// to read but the log.
    unsealed: AtomicUsize,
}

crate::gc::gc_class!(EngineHistory {
    traverse: [objects, open],
    clear: [open]
});

/// The watched messages of a history, by the address of the Python object.
type Open = IndexMap<usize, Opened, AddressHash>;

/// A hash of an address (or any `usize` key made of addresses): one
/// multiplication and a rotation. The tables keyed by the address of a
/// message's object or allocation are read a few times per message of a
/// history on every look, every hand-out and every assignment; the standard
/// hasher's rounds were a tenth of a look at a thousand messages.
#[derive(Default, Clone, Copy)]
pub(crate) struct AddressHash;

impl std::hash::BuildHasher for AddressHash {
    type Hasher = AddressHasher;

    fn build_hasher(&self) -> AddressHasher {
        AddressHasher(0)
    }
}

pub(crate) struct AddressHasher(u64);

impl std::hash::Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        // Addresses are aligned: the low bits of the product are empty, the
        // high ones are mixed; the rotation moves them down.
        self.0.rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(*byte)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    fn write_usize(&mut self, number: usize) {
        self.0 = (self.0.rotate_left(5) ^ number as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

/// A map and a set keyed by addresses.
pub(crate) type AddressMap<V> = std::collections::HashMap<usize, V, AddressHash>;
pub(crate) type AddressSet = std::collections::HashSet<usize, AddressHash>;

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
    /// (`types::message_standing_printed`); emptied when `held` changes.
    rest_known: Option<bool>,
    /// The shape of the metadata dictionary when it was found equal to
    /// `held`'s metadata (`types::message_standing_printed`); emptied when
    /// `held` changes.
    print: Option<Arc<crate::types::model::DataPrint>>,
    /// Nothing of the host can reach the message: the history's own
    /// references are all it has, no weak reference but the persisted
    /// marker's names it, and nothing but the message reaches what it handed
    /// out (`EngineHistory::seals`). A look passes it by until the history
    /// hands the object out again (`object_of`, the marker read).
    sealed: bool,
}

crate::gc::trace_fields!(Opened { object });

/// Where a look spends its time, for the binding's tests and benches: cycle
/// counts of each part, summed over looks. Compiled only with `rt-testing`.
#[cfg(feature = "rt-testing")]
pub(crate) mod stats {
    use std::sync::atomic::{AtomicU64, Ordering};

    macro_rules! counters {
        ($($name:ident),*) => {
            $(pub(crate) static $name: AtomicU64 = AtomicU64::new(0);)*
            pub(crate) fn read() -> Vec<(&'static str, u64)> {
                vec![$((stringify!($name), $name.load(Ordering::Relaxed))),*]
            }
            pub(crate) fn reset() {
                $($name.store(0, Ordering::Relaxed);)*
            }
        };
    }
    counters!(
        SYNCS,
        LOOKED,
        SEALED_SKIPPED,
        SYNC_CYCLES,
        READ_LOG_CYCLES,
        STANDING_CYCLES,
        RESTS_CYCLES,
        SEALS_CYCLES,
        SWAP_CYCLES,
        UNSEALS,
        OBJECT_OF
    );

    pub(crate) fn now() -> u64 {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: reads the time-stamp counter.
        unsafe {
            core::arch::x86_64::_rdtsc()
        }
        #[cfg(not(target_arch = "x86_64"))]
        0
    }

    pub(crate) fn add(counter: &AtomicU64, since: u64) {
        counter.fetch_add(now().wrapping_sub(since), Ordering::Relaxed);
    }

    pub(crate) fn bump(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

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
            open: LevelLock::new(Level::Cell, Open::default()),
            syncing: AtomicBool::new(false),
            forgot: AtomicU64::new(engine_dropped_never()),
            rested: LevelLock::new(Level::Cell, AddressSet::default()),
            unsealed: AtomicUsize::new(0),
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
            print: None,
            sealed: false,
        };
        let at = object.as_ptr() as usize;
        // Not added twice; the entry not added is released after the lock.
        let spare = self.open.with(|open| {
            if open.contains_key(&at) {
                Some(entry)
            } else {
                open.insert(at, entry);
                self.unsealed.fetch_add(1, Ordering::AcqRel);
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
        #[cfg(feature = "rt-testing")]
        let sync_started = stats::now();
        #[cfg(feature = "rt-testing")]
        stats::bump(&stats::SYNCS);
        #[cfg(feature = "rt-testing")]
        let log_started = stats::now();
        self.read_log(py)?;
        #[cfg(feature = "rt-testing")]
        stats::add(&stats::READ_LOG_CYCLES, log_started);
        // Nothing but sealed messages: nothing to look at.
        let unsealed = self.unsealed.swap(0, Ordering::AcqRel);
        if unsealed == 0 {
            self.watch.clear_failure();
            return Ok(());
        }
        // A look that fails before it ends puts back what it took.
        struct Restore<'a>(&'a AtomicUsize, usize);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(self.1, Ordering::AcqRel);
            }
        }
        let mut restore = Some(Restore(&self.unsealed, unsealed));
        let mut pending = 0usize;
        // Taken out of the lock while Python is read.
        let mut open = self.open.with(std::mem::take);
        let mut swaps: AddressMap<Arc<Message>> = AddressMap::default();
        let mut failed = None;
        let mut noted_refs: Option<AddressSet> = None;
        let mut gone_entries = Vec::new();
        let mut kept = std::mem::take(&mut open);
        let mut index = 0;
        while index < kept.len() {
            let entry = &mut kept[index];
            if entry.sealed {
                #[cfg(feature = "rt-testing")]
                stats::bump(&stats::SEALED_SKIPPED);
                index += 1;
                continue;
            }
            #[cfg(feature = "rt-testing")]
            stats::bump(&stats::LOOKED);
            #[cfg(feature = "rt-testing")]
            let started = stats::now();
            let standing = message_standing_printed(
                entry.object.bind(py),
                &entry.held,
                &mut entry.rest_known,
                &mut entry.print,
            );
            #[cfg(feature = "rt-testing")]
            stats::add(&stats::STANDING_CYCLES, started);
            match standing {
                Ok(Standing::Fixed) => {
                    gone_entries.push(kept.swap_remove_index(index));
                    continue;
                }
                // Nothing but the message holds what it handed out: taken
                // back, it stands for its own allocation until it hands
                // something out again, which the log then tells.
                Ok(Standing::Same) => {
                    #[cfg(feature = "rt-testing")]
                    let started = stats::now();
                    let rested = self.rests(py, entry);
                    #[cfg(feature = "rt-testing")]
                    stats::add(&stats::RESTS_CYCLES, started);
                    match rested {
                        Ok(true) => {
                            gone_entries.push(kept.swap_remove_index(index));
                            continue;
                        }
                        Ok(false) => {
                            #[cfg(feature = "rt-testing")]
                            let started = stats::now();
                            match Self::seals(py, entry, noted, &mut noted_refs) {
                                Ok(sealed) => entry.sealed = sealed,
                                // Read as a failed look is: watched, not
                                // sealed, the first error told.
                                Err(err) => {
                                    if failed.is_none() {
                                        failed = Some(err);
                                    }
                                }
                            }
                            #[cfg(feature = "rt-testing")]
                            stats::add(&stats::SEALS_CYCLES, started);
                        }
                        Err(err) => {
                            if failed.is_none() {
                                failed = Some(err);
                            }
                        }
                    }
                }
                Ok(Standing::Changed(now)) => {
                    swaps.insert(key(&entry.held), now.clone());
                    entry.held = now;
                    entry.rest_known = None;
                    entry.print = None;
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
            if !kept[index].sealed {
                pending += 1;
            }
            index += 1;
        }
        if let Some(restore) = restore.take() {
            std::mem::forget(restore);
        }
        self.unsealed.fetch_add(pending, Ordering::AcqRel);
        drop(gone_entries);
        #[cfg(feature = "rt-testing")]
        let swap_started = stats::now();
        if !swaps.is_empty() {
            let found = self.swap(&swaps);
            let objects = self.objects.bind(py);
            // A message the history no longer holds is not watched.
            let mut gone = Vec::new();
            let old_of: AddressMap<usize> =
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
        #[cfg(feature = "rt-testing")]
        stats::add(&stats::SWAP_CYCLES, swap_started);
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
        #[cfg(feature = "rt-testing")]
        stats::add(&stats::SYNC_CYCLES, sync_started);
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
        noted_refs: &mut Option<AddressSet>,
    ) -> PyResult<bool> {
        static GETWEAKREFS: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
        let object = entry.object.bind(py);
        // The history's object map and its watch.
        if crate::rt::pyobj::refcnt(object) != 2 {
            return Ok(false);
        }
        // No weak reference at all: read from the object, without a call.
        if has_no_weakrefs(object)? == Some(true) {
            return message_held_alone(object);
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
        self.open.with(|open| {
            for entry in open.values_mut() {
                if std::mem::replace(&mut entry.sealed, false) {
                    self.unsealed.fetch_add(1, Ordering::AcqRel);
                }
            }
        });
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
        let at = object.as_ptr() as usize;
        // Took back once and read again since: kept, and sealed when it can be.
        if self.rested.with(|rested| rested.contains(&at)) {
            return Ok(false);
        }
        let rested = message_allocation(object).is_some_and(|own| Arc::ptr_eq(&own, &entry.held))
            && rest_message(object)?;
        if rested {
            self.rested.with(|rested| rested.insert(at));
        } else {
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
        // Each candidate with the allocation it was found under.
        let candidates: Vec<(Option<usize>, Bound<'_, PyAny>)> = match fresh {
            Some(allocations) => {
                let mut found = Vec::new();
                let mut looked = AddressSet::default();
                for allocation in allocations {
                    if looked.insert(allocation)
                        && let Some(object) = objects.get_item(allocation)?
                    {
                        found.push((Some(allocation), object));
                    }
                }
                found
            }
            // Further behind than the log keeps: every object, once.
            None => objects
                .values()
                .iter()
                .map(|object| (None, object))
                .collect(),
        };
        for (found_under, object) in candidates {
            // The allocation the history holds for the object, when the
            // object still stands for the one it was made over.
            if let Some(held) = message_allocation(&object)
                && (found_under == Some(key(&held))
                    || objects
                        .get_item(key(&held))?
                        .is_some_and(|found| found.is(&object)))
            {
                self.watch(&object, &held);
            }
        }
        Ok(())
    }

    /// Put each new message of `swaps` where its old one (by allocation)
    /// stands in the engine's history, as one write; the old allocations
    /// that were there.
    fn swap(&self, swaps: &AddressMap<Arc<Message>>) -> AddressSet {
        let mut found = AddressSet::default();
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
            #[cfg(feature = "rt-testing")]
            stats::bump(&stats::OBJECT_OF);
            if self.watch.open.load(Ordering::Acquire) > 0 {
                let at = found.as_ptr() as usize;
                self.open.with(|open| {
                    if let Some(entry) = open.get_mut(&at)
                        && std::mem::replace(&mut entry.sealed, false)
                    {
                        self.unsealed.fetch_add(1, Ordering::AcqRel);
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
    pub(crate) fn members(&self) -> AddressSet {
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
        if let Some((held, known, known_print)) = self.open.with(|open| {
            open.get_mut(&at).map(|e| {
                if std::mem::replace(&mut e.sealed, false) {
                    self.unsealed.fetch_add(1, Ordering::AcqRel);
                }
                (e.held.clone(), e.rest_known, e.print.clone())
            })
        }) {
            let mut rest_known = known;
            let mut print = known_print.clone();
            let same = matches!(
                message_standing_printed(obj, &held, &mut rest_known, &mut print)?,
                Standing::Same
            );
            let new_print = match (&known_print, &print) {
                (None, Some(_)) => true,
                (Some(before), Some(now)) => !Arc::ptr_eq(before, now),
                _ => false,
            };
            if (known.is_none() && rest_known.is_some()) || new_print {
                self.open.with(|open| {
                    if let Some(entry) = open.get_mut(&at)
                        && Arc::ptr_eq(&entry.held, &held)
                    {
                        if known.is_none() {
                            entry.rest_known = rest_known;
                        }
                        if new_print {
                            entry.print = print;
                        }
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

    /// `object` is the Python object of `message`, a message a resume put
    /// in the history as it was handed over: what `engine.history = [object]`
    /// does for it ([`Self::message_of`]), without reading it again.
    pub(crate) fn adopt(&self, object: &Bound<'_, PyAny>, message: &Arc<Message>) -> PyResult<()> {
        self.objects
            .bind(object.py())
            .set_item(key(message), object)?;
        // A message that has handed something out already is watched from
        // the moment it is put in.
        if !matches!(message_standing(object, message)?, Standing::Fixed) {
            self.watch(object, message);
        }
        Ok(())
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
            self.rested.with(|rested| {
                let held: AddressSet = kept
                    .values()
                    .iter()
                    .map(|object| object.as_ptr() as usize)
                    .collect();
                rested.retain(|at| held.contains(at));
            });
            let mut alive: AddressMap<usize> =
                AddressMap::with_capacity_and_hasher(kept.len(), AddressHash);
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

    /// Where the looks spent their cycles since the last reset
    /// (`stats`): the counters by name.
    fn _sync_stats(&self) -> std::collections::BTreeMap<&'static str, u64> {
        stats::read().into_iter().collect()
    }

    /// `(by print, by values)`: how many times the metadata of a message
    /// was found equal to what the history knew of it, each way.
    fn _metadata_compares(&self) -> (u64, u64) {
        crate::types::contracts::types::metadata_compares()
    }

    fn _sync_stats_reset(&self) {
        stats::reset();
    }

    /// How many times a look compared a changed message's blocks and
    /// reasoning items with those of the allocation it was made over.
    fn _rest_compares(&self) -> u64 {
        crate::types::contracts::types::rest_compares()
    }
}
