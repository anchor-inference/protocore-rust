// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the cyclic garbage collector sees of the native objects.
//!
//! A native object that holds Python objects (`Py<…>`) is a container to
//! CPython only if its class says what it holds (`__traverse__`); otherwise
//! a cycle through it - an engine whose provider, tool or dispatcher keeps a
//! reference back to the engine - is never collected, which pure Python
//! collects. Each such class visits what it holds through [`Trace`], and
//! [`gc_class!`] writes its `__traverse__` (and `__clear__`, where one is
//! given) from the list of its fields.
//!
//! **What is visited.** A traversal must visit exactly the references the
//! object owns: a reference visited that something else owns would let the
//! collector clear objects that are still reachable. So:
//!
//! * a `Py<T>` field is the object's own reference;
//! * an `Arc<T>` is followed only while it is the object's alone
//!   (`Arc::strong_count == 1`): a value shared with a running turn, a task
//!   of the runtime or another object is something else's too, and is left
//!   out, which keeps what it holds alive as a reference from outside does;
//! * a [`LevelLock`] is read only when the thread holds no native lock and
//!   the lock is free (the collector may run on any allocation, under a lock
//!   of the same thread too);
//! * the host objects behind an engine's ports are visited through the
//!   engine's [`HostRefs`], and only while no drive runs on the engine.
//!
//! Leaving a reference out is safe only when it is left out in every pass of
//! the collection; visiting one too many never is. When in doubt a field is
//! left out.
//!
//! **One answer per collection.** CPython traverses a container more than
//! once in one collection: `subtract_refs` takes the references it visits
//! off its children's counts, and `move_unreachable` rescues the children
//! it visits when it is reachable. A child visited in the first pass and
//! not in the second stays in the garbage although the container holds it,
//! and the collector clears it - a host object in a store loses its
//! `__dict__` while the store still lends it out. The rules above read
//! state the runtime's workers change without the GIL (they take native
//! locks and clone `Arc`s while the collector runs), so each answer is
//! taken once per collection and kept ([`decided`]): the module's hook in
//! `gc.callbacks` ([`install`]) opens a collection at `start` and closes it
//! at `stop`. An answer about an `Arc` is kept with a weak count of its
//! allocation ([`decided_pinned`]): finalizers run Python between the
//! collector's passes and may drop the object and make another in its
//! place, and the pinned allocation is never given to the new one, so an
//! answer keyed by an address is only ever read for the allocation it was
//! taken from. A lock is read once per collection, without waiting: the
//! first time the collection asks, and only if it is free then; what that
//! read visited is kept, each object with a reference of the collection's
//! own, and visited in every later pass, whoever holds the lock by then -
//! once more in each pass that counts the kept reference, so a cycle through
//! the lock is still freed ([`traverse_locked`]). A lock found busy is not read in the whole
//! collection. Either way the answer cannot change between passes, a holder
//! that waits for the GIL included, and a lock made at a freed one's address
//! is answered with what was kept of the freed one - visits its own kept
//! references account for - and its own contents left out. Outside
//! a collection the hook opened (a host that took the hook out of
//! `gc.callbacks`) each traversal answers for itself, as it did before.
//!
//! **Not traversed on purpose.** The objects a class body makes once and
//! keeps for the class's life - a field's descriptor and `FieldInfo`, a
//! stand-in of an unbuilt name (`_Unbuilt`), a native `async def`
//! (`async_method`) - hold the class's own metadata, and a cycle through one
//! is the class's own, freed with it or never. They have no `__traverse__`,
//! so their references to Python objects are not visited. PyO3 0.30 still
//! makes every `#[pyclass]` instance an object of the collector (its own
//! `tp_traverse` visits the type), so these hundreds of objects are tracked from
//! import on, 1 078 of them (`test_bridge_gc_footprint.py`); before 0.30 a
//! class with nothing to visit was not tracked at all. The bench's collector
//! targets (`gc full collect`, `gc tracked objects`) hold with them tracked.
//!
//! **`__clear__` and the runtime's threads.** A traversal and a clear run with
//! the GIL, on the thread that collects. Nothing a worker of the runtime reads
//! is reached through a pointer into a Python object's memory: a worker holds
//! its own `Arc` of what it reads (the crate's engine, a port, a host object),
//! so a clear that drops the object's own handles only lowers counts, and the
//! memory a worker reads is freed when its own handle goes. A `Py` dropped by
//! a worker without the GIL is released by PyO3 the next time the GIL is
//! taken. A clear never takes a lock that may be held (it uses
//! [`LevelLock::try_with`] with no lock of the thread held) and never panics:
//! what it cannot take now it leaves.
//!
//! **A panic in a traversal.** PyO3 aborts the process when a panic leaves a
//! `__traverse__` (the collector cannot take an exception). Every traversal
//! of the crate runs inside [`guarded`]: a panic is caught there, the rest of
//! that object's references are left unvisited (which only keeps them alive,
//! as leaving a reference out always does) and the collection goes on. The
//! count of such panics is [`traverse_panics`].

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use protocore::exec::lock::{Level, LevelLock, locks_held};
use pyo3::prelude::*;
use pyo3::types::PyModule;
use pyo3::{PyTraverseError, PyVisit};

/// Panics caught in a traversal since the module was loaded.
static TRAVERSE_PANICS: AtomicU64 = AtomicU64::new(0);

/// Run the body of a `__traverse__`, catching a panic in it.
///
/// A panic that left `__traverse__` would abort the interpreter (PyO3 cannot
/// raise from the collector). Caught here, it ends this object's traversal
/// early: the references not yet visited stay unvisited, so the collector
/// treats them as reachable from outside and keeps them, which is the safe
/// side. The panic message still goes to the panic hook (stderr).
pub(crate) fn guarded(
    body: impl FnOnce() -> Result<(), PyTraverseError>,
) -> Result<(), PyTraverseError> {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(outcome) => outcome,
        Err(_) => {
            TRAVERSE_PANICS.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }
}

/// How many traversals panicked (and were cut short by [`guarded`]).
#[cfg(feature = "rt-testing")]
pub(crate) fn traverse_panics() -> u64 {
    TRAVERSE_PANICS.load(Ordering::Relaxed)
}

/// The collection under way, as the hook in `gc.callbacks` counts them: odd
/// while one runs (between its `start` and its `stop`), even otherwise.
static COLLECTION: AtomicU64 = AtomicU64::new(0);

/// What a traversal asks of the decisions of the collection under way.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Question {
    /// Whether an `Arc` is followed.
    Arc(usize),
    /// Whether a lock is read.
    Lock(usize),
    /// Whether a host object of an engine's ports is visited.
    Host(usize),
    /// Whether the host objects of an engine are visited.
    Engine(usize),
}

struct Decisions {
    collection: u64,
    answers: HashMap<Question, bool>,
    /// A weak count of each allocation a question about an `Arc` names,
    /// held until the collection ends: the allocation cannot be freed
    /// meanwhile, so no other `Arc` takes its address and inherits its
    /// answer ([`decided_pinned`]).
    pins: Vec<Box<dyn std::any::Any>>,
    /// What the first read of each lock in the collection visited, by the
    /// lock's address, each object with a reference of its own
    /// ([`traverse_locked`]). Dropped by the hook only, with the GIL and
    /// outside any traversal: a drop may free an object.
    snapshots: HashMap<usize, Vec<Py<PyAny>>>,
    /// Snapshots of a collection the hook did not see end, for the hook to
    /// drop.
    retired: Vec<HashMap<usize, Vec<Py<PyAny>>>>,
}

thread_local! {
    /// The answers of the collection this thread runs. Only the thread that
    /// holds the GIL collects; the answers are dropped when its collection
    /// ends, and are never read in another one.
    static DECISIONS: RefCell<Decisions> = RefCell::new(Decisions {
        collection: 0,
        answers: HashMap::new(),
        pins: Vec::new(),
        snapshots: HashMap::new(),
        retired: Vec::new(),
    });
}

/// Whether a collection the hook opened is under way.
#[cfg(feature = "rt-testing")]
pub(crate) fn in_collection() -> bool {
    collection().is_some()
}

/// The collection under way, if the hook opened one.
fn collection() -> Option<u64> {
    let now = COLLECTION.load(Ordering::Acquire);
    (now % 2 == 1).then_some(now)
}

/// The answer to `question` in the collection under way: `now()` the first
/// time it is asked in it, the same answer every later time. Outside a
/// collection the hook opened, `now()` each time. The second value says
/// whether this is the first time.
fn decided(question: Question, now: impl FnOnce() -> bool) -> (bool, bool) {
    decided_pinned(question, || None, now)
}

/// [`decided`] for a question keyed by the address of an allocation that
/// can be freed while the collection runs (a finalizer the collector calls
/// between its passes runs Python, which may drop the object and make a new
/// one in its place): `pin` gives what keeps the allocation from being
/// freed - a `Weak` of the `Arc` - and it is held, with the answer, until
/// the collection ends. A key is then the same allocation in every pass, so
/// an answer is never read for an object it was not taken from.
fn decided_pinned(
    question: Question,
    pin: impl FnOnce() -> Option<Box<dyn std::any::Any>>,
    now: impl FnOnce() -> bool,
) -> (bool, bool) {
    let Some(current) = collection() else {
        return (now(), true);
    };
    let (known, stale) = DECISIONS.with(|d| {
        let mut d = d.borrow_mut();
        let mut stale = Vec::new();
        if d.collection != current {
            d.collection = current;
            d.answers.clear();
            stale = std::mem::take(&mut d.pins);
            let snapshots = std::mem::take(&mut d.snapshots);
            if !snapshots.is_empty() {
                d.retired.push(snapshots);
            }
        }
        (d.answers.get(&question).copied(), stale)
    });
    // Released outside the borrow: a pin's drop frees an allocation, never
    // runs Python.
    drop(stale);
    if let Some(answer) = known {
        return (answer, false);
    }
    let answer = now();
    let pinned = pin();
    DECISIONS.with(|d| {
        let mut d = d.borrow_mut();
        d.answers.insert(question, answer);
        if let Some(pinned) = pinned {
            d.pins.push(pinned);
        }
    });
    (answer, true)
}

/// `gc.callbacks` hook: open a collection at `start`, close it at `stop`.
#[pyfunction]
#[pyo3(name = "_gc_phase")]
fn gc_phase(phase: &str, _info: &Bound<'_, PyAny>) {
    // What a collection kept goes at its end, and anything a collection the
    // hook did not see end left goes at the next start: with the GIL, and
    // outside any traversal.
    if matches!(phase, "start" | "stop") {
        let kept = DECISIONS.with(|d| {
            let mut d = d.borrow_mut();
            (
                std::mem::take(&mut d.snapshots),
                std::mem::take(&mut d.retired),
            )
        });
        drop(kept);
    }
    match phase {
        "start" => {
            let _ = COLLECTION.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(if n % 2 == 0 { n + 1 } else { n + 2 })
            });
        }
        "stop" => {
            let _ = COLLECTION.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(if n % 2 == 1 { n + 1 } else { n })
            });
            let (answers, pins) = DECISIONS.with(|d| {
                let mut d = d.borrow_mut();
                (std::mem::take(&mut d.answers), std::mem::take(&mut d.pins))
            });
            drop(answers);
            drop(pins);
        }
        _ => {}
    }
}

/// Put the hook that tells traversals one collection from the next into
/// `gc.callbacks`.
pub(crate) fn install(m: &Bound<'_, PyModule>) -> PyResult<()> {
    install_reader(m.py())?;
    let hook = wrap_pyfunction!(gc_phase, m)?;
    let _ = HOOK.set(m.py(), hook.clone().into_any().unbind());
    m.py()
        .import("gc")?
        .getattr("callbacks")?
        .call_method1("append", (hook,))?;
    Ok(())
}

/// The hook [`install`] put into `gc.callbacks`.
static HOOK: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();

/// Whether the hook is in `gc.callbacks` now (`runtime_info()`): a host
/// that took it out gets each traversal's own answer in every pass again.
pub(crate) fn hook_installed(py: Python<'_>) -> PyResult<bool> {
    let Some(hook) = HOOK.get(py) else {
        return Ok(false);
    };
    for callback in py.import("gc")?.getattr("callbacks")?.try_iter()? {
        if callback?.is(hook.bind(py)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a native value holds of Python, for the collector.
pub(crate) trait Trace {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError>;
}

impl<T> Trace for Py<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(self)
    }
}

/// Holds nothing of Python (the key beside a value).
impl Trace for String {
    fn trace(&self, _visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        Ok(())
    }
}

impl<T: Trace> Trace for Option<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        match self {
            Some(value) => value.trace(visit),
            None => Ok(()),
        }
    }
}

impl<T: Trace + ?Sized> Trace for Box<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        (**self).trace(visit)
    }
}

impl<T: Trace> Trace for [T] {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.iter().try_for_each(|value| value.trace(visit))
    }
}

impl<T: Trace, const N: usize> Trace for [T; N] {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.as_slice().trace(visit)
    }
}

impl<T: Trace> Trace for Vec<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.as_slice().trace(visit)
    }
}

impl<T: Trace> Trace for VecDeque<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.iter().try_for_each(|value| value.trace(visit))
    }
}

impl<K, V: Trace, S> Trace for HashMap<K, V, S> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.values().try_for_each(|value| value.trace(visit))
    }
}

impl<K, V: Trace, S> Trace for indexmap::IndexMap<K, V, S> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.values().try_for_each(|value| value.trace(visit))
    }
}

impl<A: Trace, B: Trace> Trace for (A, B) {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.0.trace(visit)?;
        self.1.trace(visit)
    }
}

impl<T: Trace> Trace for OnceLock<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        match self.get() {
            Some(value) => value.trace(visit),
            None => Ok(()),
        }
    }
}

/// A cell of Python objects a traversal can read: a `OnceLock` that is never
/// waited on. A `PyOnceLock` needs an interpreter token to read, which a
/// traversal does not have, and a plain `OnceLock::get_or_init` would wait,
/// holding the GIL, for another thread whose initialiser released it. This
/// one is filled by [`TracedCell::get_or_try_init`]: the value is made
/// outside the cell, the first to arrive is kept and a loser's is dropped.
pub(crate) struct TracedCell<T>(OnceLock<T>);

impl<T> TracedCell<T> {
    pub(crate) const fn new() -> Self {
        Self(OnceLock::new())
    }

    pub(crate) fn get(&self) -> Option<&T> {
        self.0.get()
    }

    /// The value, made by `make` if the cell is empty. `make` may run on two
    /// threads at once; one value is kept.
    pub(crate) fn get_or_try_init<E>(&self, make: impl FnOnce() -> Result<T, E>) -> Result<&T, E> {
        if let Some(value) = self.0.get() {
            return Ok(value);
        }
        let made = make()?;
        let _ = self.0.set(made);
        Ok(self.0.get().expect("the cell was just filled"))
    }

    /// Fill the cell if it is empty; the value given back when it was not.
    pub(crate) fn set(&self, value: T) -> Result<(), T> {
        self.0.set(value)
    }
}

impl<T: Trace> Trace for TracedCell<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        self.0.trace(visit)
    }
}

/// Whether an `Arc` is followed in this collection: while the object holds
/// the one strong count when first asked ([`decided`]).
pub(crate) fn follows<T: ?Sized + 'static>(arc: &Arc<T>) -> bool {
    let key = Arc::as_ptr(arc).cast::<()>() as usize;
    decided_pinned(
        Question::Arc(key),
        || Some(Box::new(Arc::downgrade(arc))),
        || Arc::strong_count(arc) == 1,
    )
    .0
}

/// Whether the host objects behind the ports of an engine are visited in
/// this collection: while no drive ran on it when first asked (`idle`,
/// [`decided`]). The engine is named by its [`HostRefs`], whose allocation
/// is pinned for the collection: an engine made in the place of one a
/// finalizer dropped has other `HostRefs`, and its own answer.
pub(crate) fn engine_ports_visited_of(refs: &Arc<HostRefs>, idle: impl FnOnce() -> bool) -> bool {
    let key = Arc::as_ptr(refs) as usize;
    decided_pinned(
        Question::Engine(key),
        || Some(Box::new(Arc::downgrade(refs))),
        idle,
    )
    .0
}

/// Followed only while the object holds the one strong count.
impl<T: Trace + ?Sized + 'static> Trace for Arc<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        if follows(self) {
            (**self).trace(visit)
        } else {
            Ok(())
        }
    }
}

/// Read only by a thread that holds no lock, and only when it was free the
/// first time this collection asked; then what that read visited is visited
/// in every pass ([`traverse_locked`]).
impl<T: Trace> Trace for LevelLock<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        let key = std::ptr::from_ref(self) as usize;
        traverse_locked(key, visit, |visit| {
            self.try_with(|value| value.trace(visit))
        })
    }
}

/// Run `f`, which reads the native lock at `key` with `try_with` and visits
/// what it holds through the visitor it is given, the way a traversal may:
/// not at all while the thread holds a native lock, with the release hook
/// of the lock held back (`exec::lock::without_unlock_hook`), and the same
/// way in every pass of a collection without waiting for the lock: the
/// first time the collection asks, `f` runs (on a visitor that records what
/// it visits, [`read_recorded`]); a lock it found busy is not read in this
/// collection, and what it visited in a lock it found free is kept, each
/// object with a reference of its own, and visited again in every later
/// pass - whoever holds the lock by then, and whatever it holds.
///
/// Visiting the kept objects is visiting what the lock held when the
/// collection first read it: within one pass of the collector nothing frees
/// an object (a thread without the GIL that drops one under the lock only
/// defers the decrement), and the kept references keep every one of them
/// alive until the collection ends. The visits keep the counts the collector
/// takes balanced. The first traversal comes after the collector copied the
/// counts (`update_refs`) and before the kept references were made, so each
/// object is visited once, for the lock's reference. Every count the
/// collector takes after it - the one CPython takes again after the
/// finalizers ran (`handle_resurrected_objects`), on every collection - has
/// the kept reference in it: a later traversal visits each kept object for
/// it, and again for the lock's own reference when a read without waiting
/// finds the lock still holding the object. Visited once there, a cycle
/// through the lock would look referenced from outside and be put back into
/// the old generation by every collection, never freed. A lock busy in that
/// read has its own references left out, which only keeps its objects alive
/// for this collection. An object the lock took after the first read is
/// never visited in the collection: a later pass that finds the lock busy
/// could not visit it again. The answer, read or not, holds for the whole
/// collection, a holder of the lock that waits for the GIL included.
pub(crate) fn traverse_locked(
    key: usize,
    visit: &PyVisit<'_>,
    mut f: impl FnMut(&PyVisit<'_>) -> Option<Result<(), PyTraverseError>>,
) -> Result<(), PyTraverseError> {
    // Stable for a whole collection: the collector runs on one thread, and
    // the locks that thread holds stay held while it collects.
    if locks_held() > 0 {
        return Ok(());
    }
    protocore::exec::lock::without_unlock_hook(|| {
        if collection().is_none() {
            return f(visit).unwrap_or(Ok(()));
        }
        let mut read = None;
        let (was_read, first_time) = decided(Question::Lock(key), || {
            read = read_recorded(&mut f);
            read.is_some()
        });
        if first_time {
            // The first traversal: the counts the collector took
            // (`update_refs`) were taken before the kept references were
            // made, so each object is visited once, for the lock's own.
            let Some((objects, outcome)) = read else {
                return Ok(());
            };
            let kept = keep(&objects);
            DECISIONS.with(|d| {
                d.borrow_mut().snapshots.insert(key, kept);
            });
            visit_kept(key, visit)?;
            return outcome;
        }
        if !was_read {
            return Ok(());
        }
        // A later traversal: every count the collector takes from now on
        // has the kept reference in it, so that one is visited, and the
        // lock's own is visited again for each kept object the lock still
        // holds, which a read without waiting tells; a lock busy now is not
        // read, and its own references are left out (the safe side: they
        // only keep the objects alive in this collection).
        visit_kept(key, visit)?;
        let held = DECISIONS.with(|d| {
            d.borrow()
                .snapshots
                .get(&key)
                .is_some_and(|k| !k.is_empty())
        });
        if !held {
            return Ok(());
        }
        let Some((now, outcome)) = read_recorded(&mut f) else {
            return Ok(());
        };
        visit_still_held(key, &now, visit)?;
        outcome
    })
}

/// Visit what the first read of the lock at `key` kept, if it read it.
fn visit_kept(key: usize, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
    DECISIONS.with(|d| {
        let d = d.borrow();
        match d.snapshots.get(&key) {
            Some(kept) => kept.iter().try_for_each(|obj| visit.call(obj)),
            None => Ok(()),
        }
    })
}

/// Visit, once for each reference the lock at `key` holds now, the kept
/// objects it still holds: the multiset common to what the first read kept
/// and what a read now (`now`) visited. An object the lock took since the
/// first read is left out - a later pass of the collection may find the
/// lock busy and could not visit it again.
fn visit_still_held(
    key: usize,
    now: &[std::ptr::NonNull<pyo3::ffi::PyObject>],
    visit: &PyVisit<'_>,
) -> Result<(), PyTraverseError> {
    if now.is_empty() {
        return Ok(());
    }
    let mut now: Vec<usize> = now.iter().map(|o| o.as_ptr() as usize).collect();
    now.sort_unstable();
    DECISIONS.with(|d| {
        let d = d.borrow();
        let Some(kept) = d.snapshots.get(&key) else {
            return Ok(());
        };
        // A kept object is alive (the collection's own reference keeps it),
        // so its address names no other object in `now`.
        let mut order: Vec<&Py<PyAny>> = kept.iter().collect();
        order.sort_unstable_by_key(|o| o.as_ptr() as usize);
        let (mut i, mut j) = (0, 0);
        while i < order.len() && j < now.len() {
            match (order[i].as_ptr() as usize).cmp(&now[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    visit.call(order[i])?;
                    i += 1;
                    j += 1;
                }
            }
        }
        Ok(())
    })
}

/// A reference of the collection's own to each of `objects`.
fn keep(objects: &[std::ptr::NonNull<pyo3::ffi::PyObject>]) -> Vec<Py<PyAny>> {
    // SAFETY: a traversal runs on the thread that collects, which holds the
    // GIL; the token only makes the new references (an increment each).
    let py = unsafe { crate::rt::gil::held() };
    objects
        .iter()
        // SAFETY: each pointer was handed to the visitor by a traversal of
        // this pass, so the object is alive; the increment is the new
        // reference's.
        .map(|obj| unsafe {
            pyo3::ffi::Py_IncRef(obj.as_ptr());
            Bound::from_owned_ptr(py, obj.as_ptr()).unbind()
        })
        .collect()
}

/// The object whose traversal runs a lock's first read on a visitor that
/// records what is visited ([`read_recorded`]), and its `tp_traverse`.
struct Reader {
    object: usize,
    traverse: pyo3::ffi::traverseproc,
}

static READER: OnceLock<Reader> = OnceLock::new();

/// The body a [`LockReader`]'s traversal runs, while a read is under way.
type ReadBody = dyn FnMut(&PyVisit<'_>) + 'static;

thread_local! {
    /// The body of the read under way on this thread, innermost first.
    static READING: std::cell::Cell<Option<*mut ReadBody>> = const { std::cell::Cell::new(None) };
    /// Whether the visits reaching [`record`] now are the body's.
    static RECORDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A native object of no content whose traversal is the read under way.
#[pyclass(frozen, module = "protocore._rs", name = "_LockReader")]
struct LockReader;

#[pymethods]
impl LockReader {
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        crate::gc::guarded(|| {
            if let Some(body) = READING.with(std::cell::Cell::get) {
                let was = RECORDING.with(|r| r.replace(true));
                // SAFETY: `read_recorded` set the body for the length of the
                // traversal it runs, which this is.
                unsafe { (*body)(&visit) };
                RECORDING.with(|r| r.set(was));
            }
            Ok(())
        })
    }
}

fn install_reader(py: Python<'_>) -> PyResult<()> {
    let reader = Py::new(py, LockReader)?.into_any();
    // SAFETY: `reader` is a live object of a class with a traversal.
    let slot = unsafe {
        pyo3::ffi::PyType_GetSlot(
            pyo3::ffi::Py_TYPE(reader.as_ptr()),
            pyo3::ffi::Py_tp_traverse,
        )
    };
    if slot.is_null() {
        return Err(pyo3::exceptions::PyRuntimeError::new_err(
            "the lock reader has no traversal",
        ));
    }
    // SAFETY: the slot `Py_tp_traverse` holds a `traverseproc`.
    let traverse =
        unsafe { std::mem::transmute::<*mut std::ffi::c_void, pyo3::ffi::traverseproc>(slot) };
    // Kept for the life of the process.
    let object = reader.into_ptr() as usize;
    let _ = READER.set(Reader { object, traverse });
    Ok(())
}

/// The visitor of a read: note each object the body visits.
unsafe extern "C" fn record(
    object: *mut pyo3::ffi::PyObject,
    arg: *mut std::ffi::c_void,
) -> std::os::raw::c_int {
    if RECORDING.with(std::cell::Cell::get)
        && let Some(object) = std::ptr::NonNull::new(object)
    {
        // SAFETY: `arg` is the list `read_recorded` passed, alive for the
        // traversal that calls this.
        unsafe { (*arg.cast::<Vec<std::ptr::NonNull<pyo3::ffi::PyObject>>>()).push(object) };
    }
    0
}

/// The objects a read visited, in order.
type Recorded = Vec<std::ptr::NonNull<pyo3::ffi::PyObject>>;

/// Run `f` on a visitor that records what it visits: the objects and `f`'s
/// outcome, or `None` when `f` did not read (the lock was busy, or there is
/// no reader).
fn read_recorded(
    f: &mut dyn FnMut(&PyVisit<'_>) -> Option<Result<(), PyTraverseError>>,
) -> Option<(Recorded, Result<(), PyTraverseError>)> {
    let reader = READER.get()?;
    let mut outcome = None;
    let mut objects: Vec<std::ptr::NonNull<pyo3::ffi::PyObject>> = Vec::new();
    {
        let mut body = |visit: &PyVisit<'_>| outcome = Some(f(visit));
        let body: *mut (dyn FnMut(&PyVisit<'_>) + '_) = &mut body;
        // SAFETY: the body is reached through `READING` only while the
        // traversal below runs, within this block, where it lives.
        let body = unsafe {
            std::mem::transmute::<*mut (dyn FnMut(&PyVisit<'_>) + '_), *mut ReadBody>(body)
        };
        let previous = READING.with(|r| r.replace(Some(body)));
        // SAFETY: the reader is a live object of the class this traversal
        // is of; `record` takes `objects` as its argument.
        unsafe {
            (reader.traverse)(
                reader.object as *mut pyo3::ffi::PyObject,
                record,
                std::ptr::from_mut(&mut objects).cast(),
            )
        };
        READING.with(|r| r.set(previous));
    }
    match outcome {
        Some(Some(result)) => Some((objects, result)),
        _ => None,
    }
}

/// What a clear does to a value: drop what it holds of Python, when it can
/// without waiting. A field a clear cannot empty (a `Py` that is never
/// absent) is not given to it.
pub(crate) trait Clear {
    fn clear(&mut self);
}

impl<T> Clear for Option<T> {
    fn clear(&mut self) {
        drop(self.take());
    }
}

impl<T> Clear for Vec<T> {
    fn clear(&mut self) {
        drop(std::mem::take(self));
    }
}

impl<T> Clear for VecDeque<T> {
    fn clear(&mut self) {
        drop(std::mem::take(self));
    }
}

impl<K, V, S: Default> Clear for HashMap<K, V, S> {
    fn clear(&mut self) {
        drop(std::mem::take(self));
    }
}

impl<K, V, S: Default> Clear for indexmap::IndexMap<K, V, S> {
    fn clear(&mut self) {
        drop(std::mem::take(self));
    }
}

/// Emptied when it can be taken at once with no lock of the thread held;
/// what it held is released after the lock.
impl<T: Default> Clear for LevelLock<T> {
    fn clear(&mut self) {
        clear_shared(self);
    }
}

/// [`Clear`] of a lock reached through a shared reference (a frozen class):
/// the value is taken whole (a default left in its place) and released
/// after the lock.
pub(crate) fn clear_shared<T: Default>(lock: &LevelLock<T>) {
    if locks_held() > 0 {
        return;
    }
    let taken = lock.try_with(std::mem::take);
    drop(taken);
}

/// The host objects behind the ports of one engine.
///
/// Every host object a port of the engine is built from ([`host_ref`],
/// `HostObj::new`) is noted here while the engine builds its ports
/// ([`Adopt`]): an `Arc` of the port's own reference, held weakly. The
/// engine's traversal visits one while the port's `Arc` is its only strong
/// count - nothing but the port holds it, no call into it is under way -
/// and no drive runs on the engine.
pub(crate) struct HostRefs {
    refs: LevelLock<Vec<Weak<Py<PyAny>>>>,
}

impl HostRefs {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            refs: LevelLock::new(Level::Cell, Vec::new()),
        })
    }

    fn note(&self, obj: &Arc<Py<PyAny>>) {
        let weak = Arc::downgrade(obj);
        self.refs.with(|refs| {
            refs.retain(|r| r.strong_count() > 0);
            if !refs.iter().any(|r| r.ptr_eq(&weak)) {
                refs.push(weak);
            }
        });
    }

    /// Visit the host objects only a port of the engine holds (each asked
    /// once per collection, [`decided`]).
    pub(crate) fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        let key = std::ptr::from_ref(&self.refs) as usize;
        traverse_locked(key, visit, |visit| {
            self.refs.try_with(|refs| {
                for weak in refs.iter() {
                    let host = Question::Host(weak.as_ptr() as usize);
                    let pin = || Some(Box::new(weak.clone()) as Box<dyn std::any::Any>);
                    if !decided_pinned(host, pin, || weak.strong_count() == 1).0 {
                        continue;
                    }
                    // The upgrade adds a count for the visit and gives it
                    // back; it never drops the last one (the port has it).
                    // A port that let go of the object since the first pass
                    // left its drop to the next holder of the GIL: nothing
                    // reads the object but that drop.
                    if let Some(obj) = weak.upgrade() {
                        visit.call(&*obj)?;
                    }
                }
                Ok(())
            })
        })
    }
}

thread_local! {
    /// The engine whose ports this thread is building.
    static ADOPTING: RefCell<Option<Arc<HostRefs>>> = const { RefCell::new(None) };
}

/// While it lives, the host objects ports are built from on this thread are
/// noted in `refs`; the previous scope comes back when it goes.
pub(crate) struct Adopt {
    previous: Option<Arc<HostRefs>>,
}

impl Adopt {
    pub(crate) fn enter(refs: &Arc<HostRefs>) -> Self {
        let previous = ADOPTING.with(|a| a.borrow_mut().replace(refs.clone()));
        Self { previous }
    }
}

impl Drop for Adopt {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ADOPTING.with(|a| *a.borrow_mut() = previous);
    }
}

/// Note `obj`, the reference a port keeps of a host object, in the engine
/// whose ports are being built on this thread, if any.
pub(crate) fn note(obj: &Arc<Py<PyAny>>) {
    ADOPTING.with(|a| {
        if let Some(refs) = a.borrow().as_ref() {
            refs.note(obj);
        }
    });
}

/// The reference a port keeps of the host object `obj`, noted ([`note`]).
pub(crate) fn host_ref(obj: &Bound<'_, PyAny>) -> Arc<Py<PyAny>> {
    let shared = Arc::new(obj.clone().unbind());
    note(&shared);
    shared
}

/// [`Trace`] of a plain struct from the fields that hold Python objects.
macro_rules! trace_fields {
    ($ty:ty { $($f:ident),* $(,)? }) => {
        impl $crate::gc::Trace for $ty {
            fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
                $( $crate::gc::Trace::trace(&self.$f, visit)?; )*
                Ok(())
            }
        }
    };
}
pub(crate) use trace_fields;

/// `__traverse__` (and `__clear__`) of a native class from its fields:
///
/// ```ignore
/// gc_class!(MyClass { traverse: [a, b, c] });
/// gc_class!(MyClass { traverse: [a, b], clear: [b] });        // &mut self
/// gc_class!(MyClass { traverse: [a, b], clear_shared: [b] }); // frozen: LevelLock fields
/// ```
macro_rules! gc_class {
    ($ty:ty { traverse: [$($t:ident),* $(,)?] $(,)? }) => {
        #[pyo3::pymethods]
        impl $ty {
            fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| {
                    $( $crate::gc::Trace::trace(&self.$t, &visit)?; )*
                    let _ = &visit;
                    Ok(())
                })
            }
        }
    };
    ($ty:ty { traverse: [$($t:ident),* $(,)?], clear: [$($c:ident),* $(,)?] $(,)? }) => {
        #[pyo3::pymethods]
        impl $ty {
            fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| {
                    $( $crate::gc::Trace::trace(&self.$t, &visit)?; )*
                    let _ = &visit;
                    Ok(())
                })
            }

            fn __clear__(&mut self) {
                $( $crate::gc::Clear::clear(&mut self.$c); )*
            }
        }
    };
    ($ty:ty { traverse: [$($t:ident),* $(,)?], clear_shared: [$($c:ident),* $(,)?] $(,)? }) => {
        #[pyo3::pymethods]
        impl $ty {
            fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| {
                    $( $crate::gc::Trace::trace(&self.$t, &visit)?; )*
                    let _ = &visit;
                    Ok(())
                })
            }

            fn __clear__(&self) {
                $( $crate::gc::clear_shared(&self.$c); )*
            }
        }
    };
}
pub(crate) use gc_class;
