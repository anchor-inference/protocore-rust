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
//! taken from. A lock that was free in the first pass is waited for in the
//! next ones (its holder is a worker, which never waits for the GIL while
//! it holds a native lock), so what it guards is read in every pass. Outside
//! a collection the hook opened (a host that took the hook out of
//! `gc.callbacks`) each traversal answers for itself, as it did before.
//!
//! **Not traversed on purpose.** The objects a class body makes once and
//! keeps for the class's life - a field's descriptor and `FieldInfo`, a
//! stand-in of an unbuilt name (`_Unbuilt`), a native `async def`
//! (`async_method`) - hold the class's own metadata. Hundreds of them exist
//! from import on; tracked, they would only make every full collection
//! longer and move when one runs, and a cycle through one is the class's
//! own, freed with it or never. (A traversal makes a class's instances
//! containers of the collector for good.)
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

/// How long a traversal waits for a lock it read in an earlier pass of the
/// same collection. Its holder is a worker that does not wait for the GIL,
/// so the wait ends in the time the worker keeps the lock; the bound is only
/// for a holder that waits for the GIL all the same (a thread of the host
/// that dropped a Python object under a native lock and ran a finalizer):
/// past it the lock is left unread, as it was before collections kept their
/// answers.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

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
}

thread_local! {
    /// The answers of the collection this thread runs. Only the thread that
    /// holds the GIL collects; the answers are dropped when its collection
    /// ends, and are never read in another one.
    static DECISIONS: RefCell<Decisions> = RefCell::new(Decisions {
        collection: 0,
        answers: HashMap::new(),
        pins: Vec::new(),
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
    let hook = wrap_pyfunction!(gc_phase, m)?;
    m.py()
        .import("gc")?
        .getattr("callbacks")?
        .call_method1("append", (hook,))?;
    Ok(())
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

/// Whether the host objects behind the ports of the engine at `key` are
/// visited in this collection: while no drive ran on it when first asked
/// (`idle`, [`decided`]).
pub(crate) fn engine_ports_visited(key: usize, idle: impl FnOnce() -> bool) -> bool {
    decided(Question::Engine(key), idle).0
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
/// first time this collection asked.
impl<T: Trace> Trace for LevelLock<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        let key = std::ptr::from_ref(self) as usize;
        traverse_locked_at(key, || self.try_with(|value| value.trace(visit)))
    }
}

/// Run `f`, which reads the native lock at `key` with `try_with`, the way a
/// traversal may: not at all while the thread holds a native lock, with the
/// release hook of the lock held back (`exec::lock::without_unlock_hook`),
/// and the same way in every pass of a collection: a lock `f` found free the
/// first time is waited for in the next passes, one it found busy is not
/// read again.
pub(crate) fn traverse_locked_at(
    key: usize,
    mut f: impl FnMut() -> Option<Result<(), PyTraverseError>>,
) -> Result<(), PyTraverseError> {
    // Stable for a whole collection: the collector runs on one thread, and
    // the locks that thread holds stay held while it collects.
    if locks_held() > 0 {
        return Ok(());
    }
    protocore::exec::lock::without_unlock_hook(|| {
        let mut first = None;
        let (read, first_time) = decided(Question::Lock(key), || {
            first = f();
            first.is_some()
        });
        if first_time {
            return first.unwrap_or(Ok(()));
        }
        if !read {
            return Ok(());
        }
        let start = std::time::Instant::now();
        loop {
            if let Some(out) = f() {
                return out;
            }
            if start.elapsed() > LOCK_WAIT {
                return Ok(());
            }
            std::thread::yield_now();
        }
    })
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
        traverse_locked_at(key, || {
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
