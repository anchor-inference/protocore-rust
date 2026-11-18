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
//!   the lock is free at once (a traversal never waits: the collector may run
//!   on any allocation, under a lock of the same thread too);
//! * the host objects behind an engine's ports are visited through the
//!   engine's [`HostRefs`], and only while no drive runs on the engine.
//!
//! Leaving a reference out is always safe (the collector keeps the cycle);
//! visiting one too many is not. When in doubt a field is left out.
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

/// Followed only while the object holds the one strong count.
impl<T: Trace + ?Sized> Trace for Arc<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        if Arc::strong_count(self) == 1 {
            (**self).trace(visit)
        } else {
            Ok(())
        }
    }
}

/// Read only when it can be read at once by a thread that holds no lock.
impl<T: Trace> Trace for LevelLock<T> {
    fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        if locks_held() > 0 {
            return Ok(());
        }
        protocore::exec::lock::without_unlock_hook(|| {
            self.try_with(|value| value.trace(visit)).unwrap_or(Ok(()))
        })
    }
}

/// Run `f`, which reads a native lock with `try_with`, the way a traversal
/// may: not at all while the thread holds a native lock, and with the
/// release hook of the lock held back (`exec::lock::without_unlock_hook`).
pub(crate) fn traverse_locked(
    f: impl FnOnce() -> Option<Result<(), PyTraverseError>>,
) -> Result<(), PyTraverseError> {
    if locks_held() > 0 {
        return Ok(());
    }
    protocore::exec::lock::without_unlock_hook(f).unwrap_or(Ok(()))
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

    /// Visit the host objects only a port of the engine holds.
    pub(crate) fn trace(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        if locks_held() > 0 {
            return Ok(());
        }
        protocore::exec::lock::without_unlock_hook(|| {
            self.refs
                .try_with(|refs| {
                    for weak in refs.iter() {
                        if weak.strong_count() != 1 {
                            continue;
                        }
                        // The upgrade adds a count for the visit and gives it
                        // back; it never drops the last one (the port has it).
                        if let Some(obj) = weak.upgrade() {
                            visit.call(&*obj)?;
                        }
                    }
                    Ok(())
                })
                .unwrap_or(Ok(()))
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
