// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether the level of a logger native code writes to may have changed
//! since the bridge last read it, told without asking `logging`.
//!
//! Every change of a level in `logging` goes through
//! `Manager._clear_cache()`, which empties the `_cache` dictionary of every
//! logger: `Logger.setLevel` (and so `caplog.set_level`), `logging.disable`,
//! the removal of a level. A dictionary watcher (`PyDict_AddWatcher`) on the
//! `_cache` of each logger the bridge reads hears that, and only then does
//! the next step of a turn read the levels again. A logger whose cache
//! cannot be watched (another `Logger` class, an interpreter without
//! watchers) leaves the levels read at every step, as before.
//!
//! A cache the bridge watches holds an entry: `PyDict_Clear` of an empty
//! dictionary tells no watcher, so after each read [`watch`] asks
//! `isEnabledFor` of the logger, which fills it.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

/// Set by an event of a watched cache other than an entry added, and while
/// a logger the bridge reads is not watched.
static STALE: AtomicBool = AtomicBool::new(true);

/// `PyDict_EVENT_ADDED` (the first event of `PY_FOREACH_DICT_EVENT`, 3.12
/// to 3.14): `isEnabledFor` caching an answer, no change of a level.
const DICT_EVENT_ADDED: c_int = 0;

extern "C" fn cache_changed(
    event: c_int,
    _dict: *mut ffi::PyObject,
    _key: *mut ffi::PyObject,
    _new_value: *mut ffi::PyObject,
) -> c_int {
    if event != DICT_EVENT_ADDED {
        STALE.store(true, Ordering::Release);
    }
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
    // touches nothing but an atomic.
    let id = unsafe { add(cache_changed) };
    if id < 0 {
        // SAFETY: the GIL is held; the failed registration set an error.
        unsafe { ffi::PyErr_Clear() };
        return None;
    }
    Some(Watcher { watch_dict, id })
}

/// Begin a read of the levels: whether one is needed, and from here on a
/// change is told to the next one.
pub(super) fn begin_read() -> bool {
    STALE.swap(false, Ordering::AcqRel)
}

/// Make a level change after the read is ever told: `false` (and the next
/// read not skipped) when `logger`'s cache cannot be watched.
pub(super) fn watch(logger: &Bound<'_, PyAny>, level: u8) -> bool {
    static WATCHER: PyOnceLock<Option<Watcher>> = PyOnceLock::new();
    let watched = (|| -> PyResult<bool> {
        let Some(watcher) = WATCHER.get_or_init(logger.py(), register) else {
            return Ok(false);
        };
        let Ok(cache) = logger.getattr("_cache") else {
            return Ok(false);
        };
        if !cache.is_exact_instance_of::<pyo3::types::PyDict>() {
            return Ok(false);
        }
        logger.call_method1("isEnabledFor", (level.max(1),))?;
        // A disabled logger caches nothing, and an empty cache tells nothing.
        if cache.len()? == 0 {
            return Ok(false);
        }
        // SAFETY: the GIL is held and the dictionary is live (the `Bound`
        // holds it); the function only sets a bit on it.
        if unsafe { (watcher.watch_dict)(watcher.id, cache.as_ptr()) } < 0 {
            // SAFETY: as above; the failed call set an error.
            unsafe { ffi::PyErr_Clear() };
            return Ok(false);
        }
        Ok(true)
    })()
    .unwrap_or(false);
    if !watched {
        STALE.store(true, Ordering::Release);
    }
    watched
}

/// A logger whose level could not be read: the next step reads again.
pub(super) fn watch_failed() {
    STALE.store(true, Ordering::Release);
}
