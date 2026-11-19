// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a logger native code writes to answers `isEnabledFor`, told without
//! asking `logging`: a copy of the logger's `_cache`.
//!
//! `Logger.isEnabledFor(level)` answers from `self._cache[level]` when the
//! cache has an answer for `level`, and otherwise works it out from the
//! logger's level as it is at that moment (its own, its parents',
//! `manager.disable`) and puts the answer in the cache. Every change of a
//! level made through `logging` (`setLevel`, `caplog.set_level`,
//! `logging.disable`) empties every cache; an assignment (`logger.level =
//! ...`, `logger.parent = ...`, `root.level = ...`) empties none, so a level
//! with an answer keeps it and one without is worked out from the new level.
//!
//! A dictionary watcher (`PyDict_AddWatcher`) on the `_cache` of each logger
//! the bridge writes to keeps a [`Mirror`] of it: an answer added (`True` or
//! `False` for a level) is copied, any other event (emptied, changed,
//! freed) forgets them all, and so does an assignment of `_cache` in the
//! logger's `__dict__` (watched too): the new dictionary is mirrored at the
//! next delivery, which finds `_cache` is not the dictionary it copies
//! ([`Mirror::mirrors`]). A record native code writes is built only when
//! the mirror has no answer for its level or the answer is `True`; its
//! delivery asks `isEnabledFor` itself, as the reference's `logger.warning`
//! does, which fills the cache - and the mirror - for that level. So a record
//! is dropped without the GIL exactly when the reference's call would have
//! found `False` in the cache. A logger whose cache cannot be watched (another
//! `Logger` class, an interpreter without watchers) has no mirror: each of its
//! records is built and its delivery asks.
//!
//! Levels from 0 to 127 are mirrored; a record of another level is built.

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwapOption;
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

/// `PyDict_EVENT_ADDED` (the first event of `PY_FOREACH_DICT_EVENT`, 3.12
/// to 3.14): an answer added to the cache.
const DICT_EVENT_ADDED: c_int = 0;

/// The levels a mirror has an answer for (`known`) and the answers
/// (`enabled`), one bit per level from 0 to 127.
pub(super) struct Mirror {
    known: [AtomicU64; 2],
    enabled: [AtomicU64; 2],
    /// The address of the dictionary mirrored.
    cache: usize,
}

impl Mirror {
    fn new(cache: usize) -> Self {
        Self {
            known: [AtomicU64::new(0), AtomicU64::new(0)],
            enabled: [AtomicU64::new(0), AtomicU64::new(0)],
            cache,
        }
    }

    /// Whether this mirrors `cache` (the logger's `_cache` now).
    pub(super) fn mirrors(&self, cache: &Bound<'_, PyAny>) -> bool {
        self.cache == cache.as_ptr() as usize
    }

    fn slot(level: i64) -> Option<(usize, u64)> {
        let level = usize::try_from(level).ok().filter(|l| *l < 128)?;
        Some((level / 64, 1u64 << (level % 64)))
    }

    fn learn(&self, level: i64, enabled: bool) {
        let Some((word, bit)) = Self::slot(level) else {
            return;
        };
        if enabled {
            self.enabled[word].fetch_or(bit, Ordering::AcqRel);
        } else {
            self.enabled[word].fetch_and(!bit, Ordering::AcqRel);
        }
        self.known[word].fetch_or(bit, Ordering::AcqRel);
    }

    fn forget(&self) {
        for word in &self.known {
            word.store(0, Ordering::Release);
        }
    }

    /// Whether a record of `level` may be enabled: no answer in the cache
    /// for it, or `True`.
    pub(super) fn may_be_enabled(&self, level: u8) -> bool {
        let Some((word, bit)) = Self::slot(i64::from(level)) else {
            return true;
        };
        if self.known[word].load(Ordering::Acquire) & bit == 0 {
            return true;
        }
        self.enabled[word].load(Ordering::Acquire) & bit != 0
    }
}

/// What a watched dictionary is to a mirror.
#[derive(Clone)]
enum Watched {
    /// The logger's `_cache` it copies.
    Cache(Arc<Mirror>),
    /// The `__dict__` of the logger: a `_cache` assigned there is another
    /// dictionary, which the mirror does not copy.
    Owner(Arc<Mirror>),
}

/// The mirror of each watched cache, and of each watched logger's
/// `__dict__`, by the dictionary's address.
static MIRRORS: ArcSwapOption<HashMap<usize, Watched>> = ArcSwapOption::const_empty();

/// `PyDict_EVENT_DEALLOCATED` (the sixth event, 3.12 to 3.14).
const DICT_EVENT_DEALLOCATED: c_int = 5;

/// Whether `key` is the string `_cache`.
///
/// # Safety
///
/// With the GIL held; `key` null or a live object.
unsafe fn is_cache_key(key: *mut ffi::PyObject) -> bool {
    // SAFETY: the caller's contract; the comparison only reads the string.
    unsafe {
        !key.is_null()
            && ffi::PyUnicode_Check(key) != 0
            && ffi::PyUnicode_CompareWithASCIIString(key, c"_cache".as_ptr()) == 0
    }
}

/// Stop answering for the dictionary at `address`, freed: a dictionary made
/// at its address later is not watched, and has no mirror.
fn unwatch(address: usize) {
    let mirrors = MIRRORS.rcu(|map| {
        let mut map = map.as_deref().cloned().unwrap_or_default();
        map.remove(&address);
        Some(Arc::new(map))
    });
    drop(mirrors);
}

extern "C" fn cache_changed(
    event: c_int,
    dict: *mut ffi::PyObject,
    key: *mut ffi::PyObject,
    new_value: *mut ffi::PyObject,
) -> c_int {
    let mirrors = MIRRORS.load();
    let Some(watched) = mirrors.as_ref().and_then(|m| m.get(&(dict as usize))) else {
        return 0;
    };
    let mirror = match watched {
        Watched::Cache(mirror) => mirror,
        Watched::Owner(mirror) => {
            // SAFETY: a dictionary watcher runs with the GIL held, and the
            // key of an event is null or live.
            if event == DICT_EVENT_DEALLOCATED || key.is_null() || unsafe { is_cache_key(key) } {
                mirror.forget();
            }
            if event == DICT_EVENT_DEALLOCATED {
                drop(mirrors);
                unwatch(dict as usize);
            }
            return 0;
        }
    };
    if event == DICT_EVENT_DEALLOCATED {
        mirror.forget();
        drop(mirrors);
        unwatch(dict as usize);
        return 0;
    }
    if event != DICT_EVENT_ADDED || key.is_null() || new_value.is_null() {
        mirror.forget();
        return 0;
    }
    // SAFETY: the interpreter calls a dictionary watcher with the GIL held
    // and live key and value; `PyLong_AsLongLong` of an `int` only reads it.
    let level = unsafe {
        if ffi::PyLong_Check(key) == 0 {
            mirror.forget();
            return 0;
        }
        let level = ffi::PyLong_AsLongLong(key);
        if level == -1 && !ffi::PyErr_Occurred().is_null() {
            ffi::PyErr_Clear();
            mirror.forget();
            return 0;
        }
        level
    };
    // SAFETY: `Py_True` is the interpreter's static `True`.
    let enabled = std::ptr::eq(new_value, unsafe { ffi::Py_True() });
    mirror.learn(level, enabled);
    0
}

type DictCallback =
    extern "C" fn(c_int, *mut ffi::PyObject, *mut ffi::PyObject, *mut ffi::PyObject) -> c_int;
type AddDictWatcher = unsafe extern "C" fn(DictCallback) -> c_int;
type Watch = unsafe extern "C" fn(c_int, *mut ffi::PyObject) -> c_int;

struct Watcher {
    watch_dict: Watch,
    id: c_int,
}

#[cfg(target_os = "linux")]
fn symbol(name: &std::ffi::CStr) -> Option<*mut c_void> {
    // SAFETY: `dlsym` is given the pseudo-handle of the global symbol scope
    // and a NUL-terminated name; it only looks the name up.
    let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!address.is_null()).then_some(address)
}

#[cfg(not(target_os = "linux"))]
fn symbol(_name: &std::ffi::CStr) -> Option<*mut c_void> {
    None
}

fn register() -> Option<Watcher> {
    let add = symbol(c"PyDict_AddWatcher")?;
    let watch_dict = symbol(c"PyDict_Watch")?;
    // SAFETY: each address is the interpreter's exported function of that
    // name, with the C signature its type alias spells (`Include/cpython/
    // dictobject.h` of 3.12 and later).
    let (add, watch_dict) = unsafe {
        (
            std::mem::transmute::<*mut c_void, AddDictWatcher>(add),
            std::mem::transmute::<*mut c_void, Watch>(watch_dict),
        )
    };
    // SAFETY: called with the GIL held (the caller's `Python` token); the
    // callback is an `extern "C"` function that lives for the process and
    // reads only atomics and the event's own objects.
    let id = unsafe { add(cache_changed) };
    if id < 0 {
        // SAFETY: the GIL is held; the failed registration set an error.
        unsafe { ffi::PyErr_Clear() };
        return None;
    }
    Some(Watcher { watch_dict, id })
}

/// The mirror of `logger`'s cache, watched from now on and filled with the
/// answers it holds; `None` when the cache cannot be watched.
pub(super) fn mirror(logger: &Bound<'_, PyAny>) -> Option<Arc<Mirror>> {
    static WATCHER: PyOnceLock<Option<Watcher>> = PyOnceLock::new();
    let watcher = WATCHER.get_or_init(logger.py(), register).as_ref()?;
    let cache = logger.getattr("_cache").ok()?;
    let cache = cache.cast_exact::<pyo3::types::PyDict>().ok()?;
    let address = cache.as_ptr() as usize;
    if let Some(Watched::Cache(found)) = MIRRORS.load().as_ref().and_then(|m| m.get(&address)) {
        return Some(found.clone());
    }
    // The logger's own `__dict__`, where an assignment of `_cache` puts
    // another dictionary in its place.
    let owner = logger
        .getattr("__dict__")
        .ok()
        .and_then(|d| d.cast_into_exact::<pyo3::types::PyDict>().ok())?;
    let made = Arc::new(Mirror::new(address));
    let owner_address = owner.as_ptr() as usize;
    let mirrors = MIRRORS.rcu(|map| {
        let mut map = map.as_deref().cloned().unwrap_or_default();
        map.insert(address, Watched::Cache(made.clone()));
        map.insert(owner_address, Watched::Owner(made.clone()));
        Some(Arc::new(map))
    });
    drop(mirrors);
    // SAFETY: the GIL is held and both dictionaries are live (the `Bound`s
    // hold them); the function only sets a bit on each.
    let watched = unsafe {
        (watcher.watch_dict)(watcher.id, cache.as_ptr()) >= 0
            && (watcher.watch_dict)(watcher.id, owner.as_ptr()) >= 0
    };
    if !watched {
        // SAFETY: as above; the failed call set an error.
        unsafe { ffi::PyErr_Clear() };
        return None;
    }
    // What the cache holds already, read after the watch so nothing added
    // in between is missed.
    for (key, value) in cache.iter() {
        match (key.extract::<i64>(), value.is_truthy()) {
            (Ok(level), Ok(enabled)) => made.learn(level, enabled),
            _ => {
                made.forget();
                break;
            }
        }
    }
    Some(made)
}

/// Forget what every mirror holds: the next record of each level is built,
/// and its delivery asks `logging` again.
pub(super) fn forget_all() {
    if let Some(mirrors) = MIRRORS.load().as_ref() {
        for watched in mirrors.values() {
            if let Watched::Cache(mirror) = watched {
                mirror.forget();
            }
        }
    }
}
