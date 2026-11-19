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
//! called on every event of a watched dictionary).
//!
//! Each dispatcher that reads its object lists the object's type and
//! dictionary ([`Registration`], an entry of a lock-free table), and an
//! event of that type or dictionary marks that entry: the dispatcher knows
//! by one atomic load that nothing it reads from changed since its last
//! read. An event marks nothing else. Above all, the events of the types
//! and dictionaries no live dispatcher reads are passed over: a dictionary
//! is cleared and freed with its object, and a class defined in a function
//! is cleared when the collector takes it, in the middle of any other
//! engine's turn, and that changes nothing a live dispatcher answers. The
//! dictionary of a live dispatcher's object is freed only when the object
//! was given another one (`obj.__dict__ = ...`): its entry is marked.
//!
//! An object given another class (`obj.__class__ = ...`) or another
//! dictionary while the old one lives on changes no watched type or
//! dictionary. The entry keeps the object's own address, the place of its
//! dictionary in it (`type.__dictoffset__`, which a class of the host with a
//! native base inherits) and both addresses it was read with, and
//! [`is_changed`] compares the object's type and dictionary pointers with
//! them: two word reads of the object, no GIL.
//!
//! The interpreter calls a type's watchers only while the type holds a
//! version tag: a change takes the tag away, and the next lookup of an
//! attribute through the type gives it a new one. From 3.13 a class is
//! given at most 1000 tags (`MAX_VERSIONS_PER_CLASS`); past that it keeps
//! none, its changes call no watcher, and a read kept for it would never
//! be marked. So a read is kept only while the type holds a tag after it
//! ([`has_version_tag`]); a type without one is read at every application,
//! as the reference reads it.
//!
//! The watchers are outside the stable ABI, so they are looked up in the
//! running interpreter (3.12 and later have them). Where they cannot be
//! found or registered, or the table is full, [`watch`] answers `None` and
//! the object is read again at every application.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

/// Mark the entries that list `address` in `field`.
fn mark(address: usize, field: fn(&Entry) -> &AtomicUsize) {
    for entry in &READ_NOW {
        if field(entry).load(Ordering::Acquire) == address {
            entry.changed.store(true, Ordering::Release);
        }
    }
}

/// Tell every dispatcher that keeps a read that its object may answer
/// differently now: an input of the cap was assigned through a slot of the
/// native class, which no watcher sees. Every entry is marked: such an
/// assignment is rare, and a dispatcher that did not need it reads once
/// more.
pub(crate) fn changed() {
    for entry in &READ_NOW {
        entry.changed.store(true, Ordering::Release);
    }
}

extern "C" fn type_changed(kind: *mut ffi::PyTypeObject) -> c_int {
    mark(kind as usize, |entry| &entry.kind);
    0
}

extern "C" fn dict_changed(
    _event: c_int,
    dict: *mut ffi::PyObject,
    _key: *mut ffi::PyObject,
    _new_value: *mut ffi::PyObject,
) -> c_int {
    mark(dict as usize, |entry| &entry.dict);
    0
}

/// How many objects can be read at once with the fast path; a dispatcher
/// beyond that is read at every application.
const READ_NOW_SLOTS: usize = 512;

/// The type and dictionary of an object a live dispatcher reads (`0` for a
/// free entry), and whether either had an event since it was read.
struct Entry {
    kind: AtomicUsize,
    dict: AtomicUsize,
    /// The object read, and where its dictionary pointer is in it.
    object: AtomicUsize,
    dict_offset: AtomicUsize,
    changed: AtomicBool,
}

/// The objects live dispatchers read. Taken and given back without a lock,
/// from any thread; looked through at an event of a watched type or
/// dictionary (with the GIL, as the interpreter tells it).
static READ_NOW: [Entry; READ_NOW_SLOTS] = [const {
    Entry {
        kind: AtomicUsize::new(0),
        dict: AtomicUsize::new(0),
        object: AtomicUsize::new(0),
        dict_offset: AtomicUsize::new(0),
        changed: AtomicBool::new(false),
    }
}; READ_NOW_SLOTS];

/// An object a dispatcher reads, an entry of [`READ_NOW`] until this is
/// dropped.
pub(super) struct Registration(usize);

impl Registration {
    /// Taken with the GIL held, as the interpreter tells its events: the
    /// entry is complete and clean before any event can mark it.
    fn take(kind: usize, dict: usize, object: usize, dict_offset: usize) -> Option<Self> {
        let index = READ_NOW.iter().position(|entry| {
            entry
                .dict
                .compare_exchange(0, dict, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        })?;
        READ_NOW[index].kind.store(kind, Ordering::Release);
        READ_NOW[index].object.store(object, Ordering::Release);
        READ_NOW[index]
            .dict_offset
            .store(dict_offset, Ordering::Release);
        READ_NOW[index].changed.store(false, Ordering::Release);
        Some(Self(index))
    }

    /// The entry's place, for [`is_changed`].
    pub(super) fn index(&self) -> usize {
        self.0
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let entry = &READ_NOW[self.0];
        entry.kind.store(0, Ordering::Release);
        entry.object.store(0, Ordering::Release);
        entry.dict_offset.store(0, Ordering::Release);
        // Last: a free entry is one whose dictionary is `0`.
        entry.dict.store(0, Ordering::Release);
    }
}

/// Whether the object of the entry at `index` (a [`Registration`] the
/// caller keeps, and so the object alive) may answer differently since it
/// was read: an event of its type or dictionary, or another type or
/// dictionary in the object now; `true` for no entry.
pub(super) fn is_changed(index: usize) -> bool {
    let Some(entry) = READ_NOW.get(index) else {
        return true;
    };
    if entry.changed.load(Ordering::Acquire) {
        return true;
    }
    let object = entry.object.load(Ordering::Acquire) as *mut ffi::PyObject;
    if object.is_null() {
        return true;
    }
    // SAFETY: the object is alive (the caller holds it, and its entry), and
    // both places are pointer-sized words inside it: its type pointer, and
    // the dictionary pointer at the offset its type gave when it was read
    // (checked then to hold the dictionary). The interpreter writes each
    // with one aligned store under the GIL; read atomically here, a read
    // racing a store sees the old or the new pointer, either of which says
    // what the object answers from at that moment.
    let (kind, dict) = unsafe {
        let kind = std::sync::atomic::AtomicPtr::from_ptr(
            std::ptr::addr_of_mut!((*object).ob_type).cast::<*mut ffi::PyTypeObject>(),
        )
        .load(Ordering::Acquire) as usize;
        let place = object
            .cast::<u8>()
            .add(entry.dict_offset.load(Ordering::Acquire))
            .cast::<*mut ffi::PyObject>();
        let dict = std::sync::atomic::AtomicPtr::from_ptr(place).load(Ordering::Acquire) as usize;
        (kind, dict)
    };
    kind != entry.kind.load(Ordering::Acquire) || dict != entry.dict.load(Ordering::Acquire)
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

/// Where `tp_version_tag` sits in a `PyTypeObject` of CPython 3.12 to 3.14:
/// after the object header (reference count, type, size) and the 45
/// pointer-sized slots from `tp_name` to `tp_del`. The struct is not part
/// of the stable ABI, so [`layout_is_known`] checks the offsets this
/// relies on against the interpreter before any is read.
const VERSION_TAG_OFFSET: usize = (3 + 45) * std::mem::size_of::<usize>();
/// Where `tp_flags` sits, by the same count (18 slots after `tp_name`).
const FLAGS_OFFSET: usize = (3 + 18) * std::mem::size_of::<usize>();
/// Where `tp_base` sits (29 slots after `tp_name`).
const BASE_OFFSET: usize = (3 + 29) * std::mem::size_of::<usize>();

/// Whether the running interpreter's `PyTypeObject` has `tp_flags` and
/// `tp_base` where [`FLAGS_OFFSET`] and [`BASE_OFFSET`] say, as the
/// layout [`VERSION_TAG_OFFSET`] is counted in has them: `type`'s flags as
/// `PyType_GetFlags` reads them, and its base, `object`.
fn layout_is_known() -> bool {
    // SAFETY: the GIL is held (the caller's); `PyType_Type` is a static
    // type object of the interpreter, larger than either offset read, and
    // the reads are of plain integers and a pointer.
    unsafe {
        let kind = std::ptr::addr_of_mut!(ffi::PyType_Type);
        let base = kind.cast::<u8>();
        let flags = base.add(FLAGS_OFFSET).cast::<std::ffi::c_ulong>().read();
        let parent = base
            .add(BASE_OFFSET)
            .cast::<*mut ffi::PyTypeObject>()
            .read();
        flags == ffi::PyType_GetFlags(kind)
            && std::ptr::eq(parent, std::ptr::addr_of_mut!(ffi::PyBaseObject_Type))
    }
}

/// Whether the type of `object` holds a version tag now, so that its next
/// change (or one of a base's: a base without a tag leaves its subclasses
/// none) calls its watchers. Read after the attributes are looked up
/// through the type, which gives it a tag when it can have one. `false`
/// where the watchers are not registered.
pub(super) fn has_version_tag(object: &Bound<'_, PyAny>) -> bool {
    if WATCHERS.get(object.py()).is_none_or(Option::is_none) {
        return false;
    }
    // SAFETY: the GIL is held; the type object is live (the `Bound` holds
    // its instance), and the layout was checked when the watchers were
    // registered: the read is the type's `tp_version_tag`.
    unsafe {
        ffi::Py_TYPE(object.as_ptr())
            .cast::<u8>()
            .add(VERSION_TAG_OFFSET)
            .cast::<u32>()
            .read()
            != 0
    }
}

/// The watchers, once registered.
static WATCHERS: PyOnceLock<Option<Watchers>> = PyOnceLock::new();

fn register() -> Option<Watchers> {
    if !layout_is_known() {
        return None;
    }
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
/// change of either marks the entry this returns ([`Registration`]), which
/// the caller keeps for as long as it reads them; `None` when they cannot be
/// watched. Watching again after a change is what keeps a type watched: the
/// interpreter tells a watcher of a type's first change after its attribute
/// cache was last valid, and watching makes the cache valid again.
pub(super) fn watch(
    object: &Bound<'_, PyAny>,
    own: Option<&Bound<'_, PyAny>>,
) -> Option<Registration> {
    let watchers = WATCHERS.get_or_init(object.py(), register).as_ref()?;
    let own = own?;
    // Where the object keeps its dictionary: a class of the host with the
    // native base inherits the base's place. Kept only when the place holds
    // `own` now.
    let dict_offset = object
        .get_type()
        .getattr("__dictoffset__")
        .ok()?
        .extract::<usize>()
        .ok()
        .filter(|offset| *offset >= std::mem::size_of::<ffi::PyObject>())?;
    // SAFETY: the GIL is held and the object is live; the offset is the one
    // its type gives for its dictionary pointer, inside the object.
    let held = unsafe {
        object
            .as_ptr()
            .cast::<u8>()
            .add(dict_offset)
            .cast::<*mut ffi::PyObject>()
            .read()
    };
    if !std::ptr::eq(held, own.as_ptr()) {
        return None;
    }
    // SAFETY: the GIL is held; the type object and the dictionary are live
    // (the `Bound`s hold them), and both functions only set a bit on the
    // object (raising for an object of another kind, which is cleared).
    unsafe {
        let kind = ffi::Py_TYPE(object.as_ptr()).cast::<ffi::PyObject>();
        if ffi::PyDict_Check(own.as_ptr()) == 0 {
            return None;
        }
        if (watchers.watch_type)(watchers.type_id, kind) < 0
            || (watchers.watch_dict)(watchers.dict_id, own.as_ptr()) < 0
        {
            ffi::PyErr_Clear();
            return None;
        }
    }
    Registration::take(
        // SAFETY: as above; only the address is kept.
        unsafe { ffi::Py_TYPE(object.as_ptr()) } as usize,
        own.as_ptr() as usize,
        object.as_ptr() as usize,
        dict_offset,
    )
}
