// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether a host's `ToolDispatcher` may answer differently than when it
//! was last read, told without the GIL.
//!
//! The reference looks `_apply_consecutive_error_cap`, `_roles` and
//! `_resilience_classifier` up on the object at every application of the
//! cap. What they answer can change only when the object's instance
//! dictionary or one of its classes changes, and the interpreter tells
//! both: a type watcher (`PyType_AddWatcher`, called when a watched type or
//! a base of it is modified) and a dictionary watcher (`PyDict_AddWatcher`,
//! called on every change of a watched dictionary). Each moves one counter
//! of the process, [`generation`], so a dispatcher that kept the counter
//! of its last read knows by one atomic load that nothing it reads from
//! has changed since.
//!
//! The watchers are outside the stable ABI, so they are looked up in the
//! running interpreter (3.12 and later have them). Where they cannot be
//! found or registered, [`watch`] answers `false` and the object is read
//! again at every application.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};

use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

/// Moved by every change of a watched type or dictionary.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The counter of watched changes.
pub(super) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Tell every dispatcher that keeps a read that the object may answer
/// differently now: an input of the cap was assigned through a slot of the
/// native class, which no watcher sees.
pub(crate) fn changed() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

extern "C" fn type_changed(_type: *mut ffi::PyTypeObject) -> c_int {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    0
}

extern "C" fn dict_changed(
    _event: c_int,
    _dict: *mut ffi::PyObject,
    _key: *mut ffi::PyObject,
    _new_value: *mut ffi::PyObject,
) -> c_int {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    0
}

type TypeCallback = extern "C" fn(*mut ffi::PyTypeObject) -> c_int;
type DictCallback =
    extern "C" fn(c_int, *mut ffi::PyObject, *mut ffi::PyObject, *mut ffi::PyObject) -> c_int;
type AddTypeWatcher = unsafe extern "C" fn(TypeCallback) -> c_int;
type AddDictWatcher = unsafe extern "C" fn(DictCallback) -> c_int;
type Watch = unsafe extern "C" fn(c_int, *mut ffi::PyObject) -> c_int;

/// The interpreter's watcher functions and the ids of the two watchers.
struct Watchers {
    watch_type: Watch,
    type_id: c_int,
    watch_dict: Watch,
    dict_id: c_int,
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

fn register() -> Option<Watchers> {
    let add_type = symbol(c"PyType_AddWatcher")?;
    let watch_type = symbol(c"PyType_Watch")?;
    let add_dict = symbol(c"PyDict_AddWatcher")?;
    let watch_dict = symbol(c"PyDict_Watch")?;
    // SAFETY: each address is the interpreter's exported function of that
    // name, with the C signature its type alias spells (`Include/cpython/
    // typeobject.h` and `dictobject.h` of 3.12 and later).
    let (add_type, watch_type, add_dict, watch_dict) = unsafe {
        (
            std::mem::transmute::<*mut c_void, AddTypeWatcher>(add_type),
            std::mem::transmute::<*mut c_void, Watch>(watch_type),
            std::mem::transmute::<*mut c_void, AddDictWatcher>(add_dict),
            std::mem::transmute::<*mut c_void, Watch>(watch_dict),
        )
    };
    // SAFETY: called with the GIL held (the caller's `Python` token); the
    // callbacks are `extern "C"` functions that live for the process and
    // touch nothing but an atomic.
    let type_id = unsafe { add_type(type_changed) };
    if type_id < 0 {
        // SAFETY: the GIL is held; the failed registration set an error.
        unsafe { ffi::PyErr_Clear() };
        return None;
    }
    // SAFETY: as above.
    let dict_id = unsafe { add_dict(dict_changed) };
    if dict_id < 0 {
        // SAFETY: as above.
        unsafe { ffi::PyErr_Clear() };
        return None;
    }
    Some(Watchers {
        watch_type,
        type_id,
        watch_dict,
        dict_id,
    })
}

/// Watch the type of `object` and its instance dictionary `own`, so that a
/// change of either moves [`generation`]. Watching again after a change is
/// what keeps a type watched: the interpreter tells a watcher of a type's
/// first change after its attribute cache was last valid, and watching
/// makes the cache valid again. Whether both are watched now.
pub(super) fn watch(object: &Bound<'_, PyAny>, own: Option<&Bound<'_, PyAny>>) -> bool {
    static WATCHERS: PyOnceLock<Option<Watchers>> = PyOnceLock::new();
    let Some(watchers) = WATCHERS.get_or_init(object.py(), register) else {
        return false;
    };
    let Some(own) = own else {
        return false;
    };
    // SAFETY: the GIL is held; the type object and the dictionary are live
    // (the `Bound`s hold them), and both functions only set a bit on the
    // object (raising for an object of another kind, which is cleared).
    unsafe {
        let kind = ffi::Py_TYPE(object.as_ptr()).cast::<ffi::PyObject>();
        if ffi::PyDict_Check(own.as_ptr()) == 0 {
            return false;
        }
        if (watchers.watch_type)(watchers.type_id, kind) < 0
            || (watchers.watch_dict)(watchers.dict_id, own.as_ptr()) < 0
        {
            ffi::PyErr_Clear();
            return false;
        }
    }
    true
}
