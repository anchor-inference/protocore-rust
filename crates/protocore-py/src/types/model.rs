// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The base of a native model: `frozen_py_model!` makes a Rust data type a
//! Python class that answers as a frozen Pydantic model of the pin does -
//! construction and `model_validate` (a `pydantic.ValidationError` on bad
//! input), attribute reads, `model_dump` / `model_dump_json` with the
//! reference's keywords, `model_copy`, `model_validate_json`, `model_fields`,
//! `model_json_schema`, equality, hashing, copying and pickling. What a class
//! declares comes from the generated catalog (`model_catalog.rs`, read off the
//! pin), what a value holds from the Rust type's serde form, and the keyword
//! handling from `pydantic.rs`. A concrete model is its area's: this file only
//! gives it the base, and an area builds one without editing it:
//!
//! ```ignore
//! frozen_py_model!(
//!     PyInvariant, "_Invariant", "protocore.contracts.config", Invariant,
//!     interned = [],
//!     host = ["predicate"],            // fields serde cannot hold
//!     validate = invariant_checks,     // fn(&Invariant) -> Result<(), String>
//! );
//! frozen_py_model!(
//!     PyGroupInvariant, "GroupInvariant", "protocore.contracts.config", GroupInvariantDoc,
//!     interned = [], host = ["predicate"], validate = group_checks,
//!     extends = PyInvariant,           // issubclass(GroupInvariant, _Invariant)
//! );
//! crate::model_class_meta!(PyInvariant, "_Invariant");
//! ```
//!
//! What the base does, and how it matches Pydantic:
//!
//! - **Field reads** come from the instance `__dict__`, as Pydantic's do: the
//!   first read of an instance writes every declared field there (one
//!   serialisation of the Rust value), and every later read is a dictionary
//!   hit with no call into the extension. `model_copy`, `model_validate` and
//!   `model_validate_json` write the fields as they build the instance.
//! - **Host fields** (`host = [...]`) are fields the Rust type does not hold
//!   (a callable, an arbitrary object, `arbitrary_types_allowed`): the
//!   constructor takes them out of the input before serde reads it, keeps the
//!   Python objects ([`HostFields`]) and fills a missing one from the
//!   catalog's default. A dump leaves out a field the catalog declares with
//!   `exclude=True`; any other host field is dumped as the object (python
//!   mode) or as its JSON value (json mode, a `PydanticSerializationError`
//!   when it has none).
//! - **Validation** beyond the types (bounds, cross-field rules: Pydantic's
//!   validators) is the `validate` function; constructors and validators run
//!   it, `model_copy` does not.
//! - **`model_copy(update=...)` does not validate**, as in Pydantic v2: an
//!   updated value of the field's type goes into the Rust value unchecked, so
//!   the native code reads it too; a value serde cannot hold for that field
//!   is kept as a Python object for Python to read and dump (the Rust value
//!   keeps the field's previous value, and [`HostFields::diverged`] says so).
//! - **Inheritance** (`extends = Parent`): the class is a subclass of the
//!   parent's Python class, so `isinstance` and `issubclass` answer as the
//!   pin's do. The parent part of an instance holds the parent's fields, read
//!   from the same input; one level of `extends` is supported, and the parent
//!   is itself declared with `frozen_py_model!`.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use serde_json::Value;

/// Python objects a model holds for fields its Rust value does not.
///
/// A clone is a snapshot: a copy that replaces one builds a new set, and an
/// assignment to a field of a mutable model ([`HostFields::assign`]) changes
/// this instance's set only.
#[derive(Default)]
pub struct HostFields(arc_swap::ArcSwapOption<HostPairs>);

impl Clone for HostFields {
    fn clone(&self) -> Self {
        Self(arc_swap::ArcSwapOption::new(self.0.load_full()))
    }
}

type HostPairs = Vec<(String, Py<PyAny>)>;

/// The host objects, while this instance holds the set alone: a copy that
/// shares the set with another instance leaves it to neither (`crate::gc`).
impl crate::gc::Trace for HostFields {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        let held = self.0.load();
        match held.as_ref() {
            Some(pairs) if crate::gc::follows(pairs) => {
                pairs.iter().try_for_each(|(_, value)| visit.call(value))
            }
            _ => Ok(()),
        }
    }
}

/// Whether a value a field handed to Python may no longer be what the
/// model's Rust value holds: a container that takes changes in place, or a
/// sequence or nested model that holds one. Text, numbers, members of an
/// enumeration, moments and a nested model nobody has read are what they
/// were.
/// The instance dictionary of `obj`, read the way attribute lookup finds it
/// (`PyObject_GenericGetDict`) without looking `__dict__` up through the
/// class: the readers that ask it of every message of a history ask it
/// thousands of times.
pub fn instance_dict<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyDict>> {
    let py = obj.py();
    // SAFETY: `obj` is a live object for the duration of the call; the
    // function returns a new reference or null with an exception set.
    let raw = unsafe { pyo3::ffi::PyObject_GenericGetDict(obj.as_ptr(), std::ptr::null_mut()) };
    if raw.is_null() {
        return Err(PyErr::fetch(py));
    }
    // SAFETY: a new, non-null reference handed over to the bound pointer.
    let dict = unsafe { Bound::from_owned_ptr(py, raw) };
    dict.cast_into::<PyDict>().map_err(Into::into)
}

/// The instance dictionary of an instance of the native class `T` itself if
/// it has one, without making one: an instance nothing has read a field of
/// has none, and a reader asking of every message of a history would
/// otherwise give each an empty one. The dictionary sits at the class's
/// `__dictoffset__`, as the interpreter's own lookup finds it; an instance of
/// any other class is asked the generic way.
pub fn existing_instance_dict<'py, T: pyo3::PyTypeInfo>(
    obj: &Bound<'py, PyAny>,
    offset: &pyo3::sync::PyOnceLock<isize>,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    let py = obj.py();
    let offset = *offset.get_or_try_init(py, || -> PyResult<isize> {
        py.get_type::<T>()
            .getattr(pyo3::intern!(py, "__dictoffset__"))?
            .extract::<isize>()
    })?;
    if offset <= 0 || !obj.is_exact_instance_of::<T>() {
        return instance_dict(obj).map(Some);
    }
    // SAFETY: `obj` is an instance of `T` itself, whose layout carries the
    // dictionary slot at the positive offset its class publishes; the slot
    // holds null or a borrowed reference to the instance's dictionary.
    let held = unsafe {
        let slot = obj
            .as_ptr()
            .cast::<u8>()
            .offset(offset)
            .cast::<*mut pyo3::ffi::PyObject>();
        *slot
    };
    if held.is_null() {
        return Ok(None);
    }
    // SAFETY: a live object owned by `obj`; the bound takes its own reference.
    let dict = unsafe { Bound::from_borrowed_ptr(py, held) };
    Ok(Some(dict.cast_into::<PyDict>()?))
}

/// Whether `obj` is plain JSON data equal to `value`, read without building
/// anything: `false` for anything else (a tuple, bytes, a set, an object),
/// which the caller then reads the full way.
pub fn holds_exactly(obj: &Bound<'_, PyAny>, value: &Value) -> bool {
    protocore::exec::stack::grow(|| {
        use pyo3::types::{PyBool, PyFloat, PyInt, PyList, PyString};
        match value {
            Value::Null => obj.is_none(),
            Value::Bool(flag) => {
                obj.is_exact_instance_of::<PyBool>() && obj.is_truthy().is_ok_and(|b| b == *flag)
            }
            Value::String(text) => obj
                .cast_exact::<PyString>()
                .is_ok_and(|held| held.to_str().is_ok_and(|held| held == text)),
            Value::Number(number) => {
                if obj.is_exact_instance_of::<PyInt>() {
                    match (number.as_i64(), number.as_u64()) {
                        (Some(n), _) => obj.extract::<i64>().is_ok_and(|held| held == n),
                        (None, Some(n)) => obj.extract::<u64>().is_ok_and(|held| held == n),
                        _ => false,
                    }
                } else if obj.is_exact_instance_of::<PyFloat>() {
                    number.is_f64()
                        && obj
                            .extract::<f64>()
                            .is_ok_and(|held| Some(held) == number.as_f64())
                } else {
                    false
                }
            }
            Value::Array(items) => obj.cast_exact::<PyList>().is_ok_and(|list| {
                list.len() == items.len()
                    && list
                        .iter()
                        .zip(items)
                        .all(|(held, item)| holds_exactly(&held, item))
            }),
            Value::Object(map) => obj
                .cast_exact::<PyDict>()
                .is_ok_and(|dict| holds_map_exactly(dict, map)),
        }
    })
}

/// [`holds_exactly`] for a mapping.
///
/// Read through the interpreter's own accessors, without a reference taken
/// for any key or value, and with the map's keys in step with the
/// dictionary's: a dictionary that holds what the map holds almost always
/// holds it in the map's order (the map was read from it), so no key is
/// looked up. A dictionary in another order is not the data the map holds:
/// its keys are listed in that order by a dump. One nested deeper than
/// [`FAST_DEPTH`], or with a key that is not an exact text, is read the
/// general way, which also compares the order.
pub fn holds_map_exactly(dict: &Bound<'_, PyDict>, map: &serde_json::Map<String, Value>) -> bool {
    // SAFETY: `dict` is a live dictionary under the GIL held by the bound
    // reference; no Python code runs while the borrowed items are read.
    match unsafe { quick_map(dict.as_ptr(), map, 0) } {
        Some(answer) => answer,
        None => holds_map_exactly_general(dict, map),
    }
}

/// Whether `a` and `b` hold the same data with the keys of every mapping in
/// the same order. `==` of two maps ignores the order, and the order is data
/// here: a dump lists a dictionary's keys as it holds them, so a dictionary
/// whose keys were moved in place is not what the Rust value holds.
///
/// Walked with a stack of its own, so a value nested as deep as a document
/// can be nests no frames.
pub fn same_in_order(a: &Value, b: &Value) -> bool {
    let mut pairs = vec![(a, b)];
    while let Some((a, b)) = pairs.pop() {
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                for ((key_x, x), (key_y, y)) in x.iter().zip(y.iter()) {
                    if key_x != key_y {
                        return false;
                    }
                    pairs.push((x, y));
                }
            }
            (Value::Array(x), Value::Array(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                pairs.extend(x.iter().zip(y.iter()));
            }
            _ => {
                if a != b {
                    return false;
                }
            }
        }
    }
    true
}

/// [`same_in_order`] for two maps.
pub fn same_map_in_order(
    a: &serde_json::Map<String, Value>,
    b: &serde_json::Map<String, Value>,
) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|((key_a, a), (key_b, b))| key_a == key_b && same_in_order(a, b))
}

/// How deep the quick comparison goes before it leaves a value to the general one.
const FAST_DEPTH: usize = 24;

/// Whether the dictionary `object` holds exactly `map`'s data in `map`'s
/// order; `None` when it cannot tell (a key that is not text, a value too deep).
///
/// # Safety
/// `object` is a live object and the GIL is held; nothing runs Python code
/// while this reads.
unsafe fn quick_map(
    object: *mut pyo3::ffi::PyObject,
    map: &serde_json::Map<String, Value>,
    depth: usize,
) -> Option<bool> {
    use pyo3::ffi;
    if depth > FAST_DEPTH {
        return None;
    }
    // SAFETY: the caller's.
    unsafe {
        if ffi::Py_TYPE(object) != std::ptr::addr_of_mut!(ffi::PyDict_Type) {
            return Some(false);
        }
        if usize::try_from(ffi::PyDict_Size(object)).ok() != Some(map.len()) {
            return Some(false);
        }
        let mut at: ffi::Py_ssize_t = 0;
        let mut key = std::ptr::null_mut();
        let mut value = std::ptr::null_mut();
        for (name, expected) in map {
            if ffi::PyDict_Next(object, &mut at, &mut key, &mut value) == 0 {
                return Some(false);
            }
            match quick_text(key) {
                Some(text) if text == name => {}
                // Another key at this place: the data is not held in the
                // order the map holds it, and the order is data (a dump of
                // the dictionary lists the keys in it).
                Some(_) => return Some(false),
                // Not text: the general comparison says.
                None => return None,
            }
            match quick_value(value, expected, depth + 1) {
                Some(true) => {}
                other => return other,
            }
        }
        Some(true)
    }
}

/// The text of an exact `str`, `None` for another object (or a text that
/// holds a lone surrogate, which has no UTF-8 form).
///
/// # Safety
/// `object` is a live object and the GIL is held.
unsafe fn quick_text<'a>(object: *mut pyo3::ffi::PyObject) -> Option<&'a str> {
    use pyo3::ffi;
    // SAFETY: the caller's; the buffer belongs to `object` (cached in it) and
    // is read before anything can free it.
    unsafe {
        if ffi::Py_TYPE(object) != std::ptr::addr_of_mut!(ffi::PyUnicode_Type) {
            return None;
        }
        let mut len: ffi::Py_ssize_t = 0;
        let bytes = ffi::PyUnicode_AsUTF8AndSize(object, &mut len);
        if bytes.is_null() {
            ffi::PyErr_Clear();
            return None;
        }
        std::str::from_utf8(std::slice::from_raw_parts(
            bytes.cast::<u8>(),
            usize::try_from(len).ok()?,
        ))
        .ok()
    }
}

/// [`quick_map`] for any value: `Some(false)` is a difference, `None` that
/// the general comparison has to say.
///
/// # Safety
/// As [`quick_map`].
unsafe fn quick_value(
    object: *mut pyo3::ffi::PyObject,
    expected: &Value,
    depth: usize,
) -> Option<bool> {
    use pyo3::ffi;
    // SAFETY: the caller's.
    unsafe {
        let kind = ffi::Py_TYPE(object);
        match expected {
            Value::Null => Some(object == ffi::Py_None()),
            Value::Bool(flag) => Some(
                kind == std::ptr::addr_of_mut!(ffi::PyBool_Type)
                    && (object == ffi::Py_True()) == *flag,
            ),
            // Not an exact `str`, or no UTF-8 form: the general one says.
            Value::String(text) => quick_text(object).map(|held| held == text),
            Value::Number(number) => {
                if kind == std::ptr::addr_of_mut!(ffi::PyLong_Type) {
                    let (wanted, read) = match (number.as_i64(), number.as_u64()) {
                        (Some(n), _) => (i128::from(n), i128::from(ffi::PyLong_AsLongLong(object))),
                        (None, Some(n)) => (
                            i128::from(n),
                            i128::from(ffi::PyLong_AsUnsignedLongLong(object)),
                        ),
                        _ => return Some(false),
                    };
                    if !ffi::PyErr_Occurred().is_null() {
                        // Out of range of a 64-bit number: not this one.
                        ffi::PyErr_Clear();
                        return Some(false);
                    }
                    Some(wanted == read)
                } else if kind == std::ptr::addr_of_mut!(ffi::PyFloat_Type) {
                    Some(number.is_f64() && Some(ffi::PyFloat_AsDouble(object)) == number.as_f64())
                } else {
                    Some(false)
                }
            }
            Value::Array(items) => {
                if kind != std::ptr::addr_of_mut!(ffi::PyList_Type) {
                    return Some(false);
                }
                if usize::try_from(ffi::PyList_Size(object)).ok() != Some(items.len()) {
                    return Some(false);
                }
                if depth > FAST_DEPTH {
                    return None;
                }
                for (at, item) in items.iter().enumerate() {
                    let held = ffi::PyList_GetItem(object, at as ffi::Py_ssize_t);
                    match quick_value(held, item, depth + 1) {
                        Some(true) => {}
                        other => return other,
                    }
                }
                Some(true)
            }
            Value::Object(map) => quick_map(object, map, depth),
        }
    }
}

/// The shape of a mapping of plain data as it was when it was found equal
/// to a Rust value: which dictionaries and lists, in which order, holding
/// which objects. The objects at the leaves (`None`, exact `str`, `int`,
/// `bool` and `float`, which nothing changes in place) are held, so the
/// same object at a place is the same value. A mapping with the same shape
/// and the same leaf objects holds what it held, with no comparison of
/// values.
pub struct DataPrint(Vec<PrintNode>);

enum PrintNode {
    Leaf(Py<PyAny>),
    Dict(usize),
    List(usize),
}

/// How many nodes a print keeps, and how deep it goes.
const PRINT_NODES: usize = 96;
const PRINT_DEPTH: usize = 8;

impl DataPrint {
    /// The print of `dict`, which the caller found equal to a Rust value;
    /// `None` when it holds anything but plain data (or is larger than a
    /// print is for).
    pub fn of(dict: &Bound<'_, PyDict>) -> Option<Self> {
        let mut nodes = Vec::new();
        // SAFETY: `dict` is live under the GIL; no Python code runs.
        unsafe { Self::take(dict.py(), dict.as_ptr(), &mut nodes, 0)? };
        Some(Self(nodes))
    }

    /// # Safety
    /// `object` is a live object and the GIL is held; nothing runs Python code.
    unsafe fn take(
        py: Python<'_>,
        object: *mut pyo3::ffi::PyObject,
        nodes: &mut Vec<PrintNode>,
        depth: usize,
    ) -> Option<()> {
        use pyo3::ffi;
        if depth > PRINT_DEPTH || nodes.len() > PRINT_NODES {
            return None;
        }
        // SAFETY: the caller's; borrowed items of live containers.
        unsafe {
            let kind = ffi::Py_TYPE(object);
            if kind == std::ptr::addr_of_mut!(ffi::PyDict_Type) {
                nodes.push(PrintNode::Dict(
                    usize::try_from(ffi::PyDict_Size(object)).ok()?,
                ));
                let mut at: ffi::Py_ssize_t = 0;
                let mut key = std::ptr::null_mut();
                let mut value = std::ptr::null_mut();
                while ffi::PyDict_Next(object, &mut at, &mut key, &mut value) != 0 {
                    if !is_plain_leaf(key) {
                        return None;
                    }
                    nodes.push(PrintNode::Leaf(Bound::from_borrowed_ptr(py, key).unbind()));
                    Self::take(py, value, nodes, depth + 1)?;
                }
            } else if kind == std::ptr::addr_of_mut!(ffi::PyList_Type) {
                let len = usize::try_from(ffi::PyList_Size(object)).ok()?;
                nodes.push(PrintNode::List(len));
                for at in 0..len {
                    Self::take(
                        py,
                        ffi::PyList_GetItem(object, at as ffi::Py_ssize_t),
                        nodes,
                        depth + 1,
                    )?;
                }
            } else if is_plain_leaf(object) {
                nodes.push(PrintNode::Leaf(
                    Bound::from_borrowed_ptr(py, object).unbind(),
                ));
            } else {
                return None;
            }
        }
        Some(())
    }

    /// Whether `dict` has the shape and the leaf objects this print has.
    pub fn matches(&self, dict: &Bound<'_, PyDict>) -> bool {
        let mut at = 0;
        // SAFETY: `dict` is live under the GIL; no Python code runs.
        let same = unsafe { self.same(dict.as_ptr(), &mut at, 0) };
        same && at == self.0.len()
    }

    /// # Safety
    /// As [`Self::take`].
    unsafe fn same(&self, object: *mut pyo3::ffi::PyObject, at: &mut usize, depth: usize) -> bool {
        use pyo3::ffi;
        // A print is no deeper than `PRINT_DEPTH`; a walk is no deeper than its print.
        if depth > PRINT_DEPTH {
            return false;
        }
        let Some(node) = self.0.get(*at) else {
            return false;
        };
        *at += 1;
        // SAFETY: the caller's.
        unsafe {
            match node {
                PrintNode::Leaf(held) => held.as_ptr() == object,
                PrintNode::Dict(len) => {
                    if ffi::Py_TYPE(object) != std::ptr::addr_of_mut!(ffi::PyDict_Type)
                        || usize::try_from(ffi::PyDict_Size(object)).ok() != Some(*len)
                    {
                        return false;
                    }
                    let mut next: ffi::Py_ssize_t = 0;
                    let mut key = std::ptr::null_mut();
                    let mut value = std::ptr::null_mut();
                    for _ in 0..*len {
                        if ffi::PyDict_Next(object, &mut next, &mut key, &mut value) == 0 {
                            return false;
                        }
                        match self.0.get(*at) {
                            Some(PrintNode::Leaf(held)) if held.as_ptr() == key => *at += 1,
                            _ => return false,
                        }
                        if !self.same(value, at, depth + 1) {
                            return false;
                        }
                    }
                    true
                }
                PrintNode::List(len) => {
                    if ffi::Py_TYPE(object) != std::ptr::addr_of_mut!(ffi::PyList_Type)
                        || usize::try_from(ffi::PyList_Size(object)).ok() != Some(*len)
                    {
                        return false;
                    }
                    for index in 0..*len {
                        if !self.same(
                            ffi::PyList_GetItem(object, index as ffi::Py_ssize_t),
                            at,
                            depth + 1,
                        ) {
                            return false;
                        }
                    }
                    true
                }
            }
        }
    }
}

/// Whether `object` is `None` or exactly a `str`, `int`, `bool` or `float`.
///
/// # Safety
/// `object` is a live object and the GIL is held.
unsafe fn is_plain_leaf(object: *mut pyo3::ffi::PyObject) -> bool {
    use pyo3::ffi;
    // SAFETY: the caller's; the type objects are the interpreter's statics.
    unsafe {
        let kind = ffi::Py_TYPE(object);
        object == ffi::Py_None()
            || kind == std::ptr::addr_of_mut!(ffi::PyUnicode_Type)
            || kind == std::ptr::addr_of_mut!(ffi::PyLong_Type)
            || kind == std::ptr::addr_of_mut!(ffi::PyBool_Type)
            || kind == std::ptr::addr_of_mut!(ffi::PyFloat_Type)
    }
}

fn holds_map_exactly_general(
    dict: &Bound<'_, PyDict>,
    map: &serde_json::Map<String, Value>,
) -> bool {
    if dict.len() != map.len() {
        return false;
    }
    let mut expected = map.iter();
    dict.iter().all(|(key, held)| {
        let Some((name, value)) = expected.next() else {
            return false;
        };
        key.cast_exact::<pyo3::types::PyString>()
            .ok()
            .and_then(|key| key.to_str().ok().map(|key| key == name))
            .unwrap_or(false)
            && holds_exactly(&held, value)
    })
}

pub fn may_have_changed(value: &Bound<'_, PyAny>, depth: usize) -> PyResult<bool> {
    crate::rt::depth::level(value.py(), c" while reading a field", || {
        use pyo3::types::{PyBool, PyByteArray, PyFloat, PyInt, PyList, PySet, PyString, PyTuple};
        if value.is_none()
            || value.is_exact_instance_of::<PyString>()
            || value.is_exact_instance_of::<PyInt>()
            || value.is_exact_instance_of::<PyBool>()
            || value.is_exact_instance_of::<PyFloat>()
        {
            return Ok(false);
        }
        if depth > crate::types::model::CHANGE_SCAN_DEPTH {
            return Ok(true);
        }
        if value.is_instance_of::<PyDict>()
            || value.is_instance_of::<PyList>()
            || value.is_instance_of::<PySet>()
            || value.is_instance_of::<PyByteArray>()
        {
            return Ok(true);
        }
        if let Ok(items) = value.cast::<PyTuple>() {
            for item in items.iter() {
                if may_have_changed(&item, depth + 1)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        // A nested model: what its own fields have handed out. Anything else
        // (a member of an enumeration, a moment) holds nothing that changes.
        if !is_model_type(&value.get_type())? {
            return Ok(false);
        }
        let Ok(fields) = instance_dict(value) else {
            return Ok(false);
        };
        for item in fields.values().iter() {
            if may_have_changed(&item, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

/// Whether instances of `kind` are models (they have `model_dump`), asked
/// once per type.
pub(crate) fn is_model_type(kind: &Bound<'_, pyo3::types::PyType>) -> PyResult<bool> {
    thread_local! {
        static KNOWN: std::cell::RefCell<std::collections::HashMap<usize, bool>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    let key = kind.as_ptr() as usize;
    if let Some(known) = KNOWN.with(|all| all.borrow().get(&key).copied()) {
        return Ok(known);
    }
    let model = kind.hasattr(pyo3::intern!(kind.py(), "model_dump"))?;
    // The type is kept alive with the entry, so its address is not reused.
    std::mem::forget(kind.clone().unbind());
    KNOWN.with(|all| all.borrow_mut().insert(key, model));
    Ok(model)
}

/// How deep [`may_have_changed`] looks before it assumes a change.
const CHANGE_SCAN_DEPTH: usize = 32;

/// What a caller did to the fields of a mutable model: the names it assigned
/// to, in order, and the declared fields it deleted.
#[derive(Default, Clone)]
struct Touched {
    assigned: Vec<String>,
    deleted: Vec<String>,
}

/// The fields a caller assigned to on a mutable model, in order, and the
/// declared fields it deleted. A clone is a snapshot. One cell, so an
/// instance that was touched by neither pays one atomic load to be cloned.
#[derive(Default)]
pub struct Assigned(arc_swap::ArcSwapOption<Touched>);

impl Clone for Assigned {
    fn clone(&self) -> Self {
        Self(arc_swap::ArcSwapOption::new(self.0.load_full()))
    }
}

impl Assigned {
    fn touched(&self) -> Touched {
        self.0.load().as_deref().cloned().unwrap_or_default()
    }

    /// Whether nothing was assigned and nothing deleted (no allocation).
    pub fn is_untouched(&self) -> bool {
        self.0
            .load()
            .as_deref()
            .is_none_or(|touched| touched.assigned.is_empty() && touched.deleted.is_empty())
    }

    /// Every field assigned to.
    pub fn names(&self) -> Vec<String> {
        self.0
            .load()
            .as_deref()
            .map(|touched| touched.assigned.clone())
            .unwrap_or_default()
    }

    /// Record an assignment to `name`, which puts back a field that was
    /// deleted. Under the GIL: one writer at a time.
    pub fn add(&self, name: &str) {
        let mut touched = self.touched();
        let mut changed = false;
        if !touched.assigned.iter().any(|known| known == name) {
            touched.assigned.push(name.to_string());
            changed = true;
        }
        let before = touched.deleted.len();
        touched.deleted.retain(|known| known != name);
        if changed || touched.deleted.len() != before {
            self.0.store(Some(std::sync::Arc::new(touched)));
        }
    }

    /// The declared fields deleted from the instance (Pydantic's `del`: the
    /// field leaves the instance dictionary, and `model_fields_set` keeps it).
    pub fn deleted(&self) -> Vec<String> {
        self.0
            .load()
            .as_deref()
            .map(|touched| touched.deleted.clone())
            .unwrap_or_default()
    }

    /// Whether any field was deleted (no allocation).
    pub fn has_deleted(&self) -> bool {
        self.0
            .load()
            .as_deref()
            .is_some_and(|touched| !touched.deleted.is_empty())
    }

    /// Whether `name` was deleted.
    pub fn is_deleted(&self, name: &str) -> bool {
        self.0
            .load()
            .as_deref()
            .is_some_and(|touched| touched.deleted.iter().any(|known| known == name))
    }

    /// Record the deletion of `name`.
    pub fn delete(&self, name: &str) {
        let mut touched = self.touched();
        if !touched.deleted.iter().any(|known| known == name) {
            touched.deleted.push(name.to_string());
            self.0.store(Some(std::sync::Arc::new(touched)));
        }
    }

    /// Forget the deletion of `name`.
    pub fn undelete(&self, name: &str) {
        if self.is_deleted(name) {
            let mut touched = self.touched();
            touched.deleted.retain(|known| known != name);
            self.0.store(Some(std::sync::Arc::new(touched)));
        }
    }
}

/// The dump keywords with the fields an instance deleted added to `exclude`
/// (a set, or a mapping): `None` when it deleted none.
pub fn with_deleted_excluded<'py>(
    py: Python<'py>,
    kwargs: Option<&Bound<'py, PyDict>>,
    assigned: &Assigned,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    if !assigned.has_deleted() {
        return Ok(None);
    }
    let deleted = assigned.deleted();
    let merged = match kwargs {
        Some(given) => given.copy()?,
        None => PyDict::new(py),
    };
    let exclude = match merged.get_item("exclude")? {
        Some(held) if !held.is_none() => {
            if let Ok(mapping) = held.cast::<PyDict>() {
                let copy = mapping.copy()?;
                for name in &deleted {
                    copy.set_item(name, true)?;
                }
                copy.into_any()
            } else {
                let set =
                    pyo3::types::PySet::new(py, held.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
                for name in &deleted {
                    set.add(name)?;
                }
                set.into_any()
            }
        }
        _ => pyo3::types::PySet::new(py, &deleted)?.into_any(),
    };
    merged.set_item("exclude", exclude)?;
    Ok(Some(merged))
}

/// The private attributes of one instance (Pydantic's
/// `__pydantic_private__`): a dictionary of Python objects, the instance's
/// own. Set once, while the instance is made, and never replaced, so it needs
/// no interior mutability (a lock-free cell costs every instance a cleanup
/// when it is dropped, private attributes or not). A clone shares the
/// dictionary; a copy replaces it with one of its own.
#[derive(Default, Clone)]
pub struct Private(Option<std::sync::Arc<Py<PyDict>>>);

/// The dictionary of private attributes, while this instance holds it alone.
impl crate::gc::Trace for Private {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::Trace::trace(&self.0, visit)
    }
}

impl Private {
    /// Whether the dictionary has been made.
    pub fn is_set(&self) -> bool {
        self.0.is_some()
    }

    /// The dictionary, if it has been made.
    pub fn dict<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyDict>> {
        self.0.as_deref().map(|held| held.bind(py).clone())
    }

    /// Hold `dict` as the instance's private attributes.
    pub fn set(&mut self, dict: &Bound<'_, PyDict>) {
        self.0 = Some(std::sync::Arc::new(dict.clone().unbind()));
    }

    /// The private attributes of a copy of an instance holding these: the
    /// dictionary copied one level deep, or wholly (sharing `memo`).
    pub fn copied<'py>(
        &self,
        py: Python<'py>,
        deep: bool,
        memo: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Option<Bound<'py, PyDict>>> {
        let Some(dict) = self.dict(py) else {
            return Ok(None);
        };
        Ok(Some(match deep {
            true => deep_copied(&dict, memo)?,
            false => dict.copy()?,
        }))
    }
}

/// `value` made immutable, recursively, as the pin's `freeze_json` does: a
/// `dict` becomes a `MappingProxyType` over a dict of frozen values, a `list` a
/// `tuple` of frozen values; anything else (a tuple included) is returned as it
/// is.
pub fn freeze_json<'py>(py: Python<'py>, value: Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    crate::rt::depth::level(py, c" while freezing a value", || {
        static PROXY: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
        if let Ok(dict) = value.cast::<PyDict>() {
            let frozen = PyDict::new(py);
            for (key, item) in dict.iter() {
                frozen.set_item(key, freeze_json(py, item)?)?;
            }
            let proxy = PROXY.get_or_try_init(py, || -> PyResult<_> {
                Ok(py.import("types")?.getattr("MappingProxyType")?.unbind())
            })?;
            return proxy.bind(py).call1((frozen,));
        }
        if let Ok(items) = value.cast::<pyo3::types::PyList>() {
            let frozen = items
                .iter()
                .map(|item| freeze_json(py, item))
                .collect::<PyResult<Vec<_>>>()?;
            return Ok(pyo3::types::PyTuple::new(py, frozen)?.into_any());
        }
        Ok(value)
    })
}

/// Whether two instance dictionaries hold equal fields, the attributes with a
/// leading underscore (which are no fields) left out.
pub fn equal_without_underscored(a: &Bound<'_, PyDict>, b: &Bound<'_, PyDict>) -> PyResult<bool> {
    fn fields<'py>(dict: &Bound<'py, PyDict>) -> PyResult<Option<Bound<'py, PyDict>>> {
        let mut any = false;
        let only = PyDict::new(dict.py());
        for (key, value) in dict.iter() {
            if key
                .cast::<PyString>()
                .is_ok_and(|k| k.to_str().is_ok_and(|k| k.starts_with('_')))
            {
                any = true;
            } else {
                only.set_item(key, value)?;
            }
        }
        Ok(any.then_some(only))
    }
    match (fields(a)?, fields(b)?) {
        (None, None) => Ok(false),
        (x, y) => x
            .unwrap_or_else(|| a.clone())
            .eq(y.unwrap_or_else(|| b.clone())),
    }
}

/// What assigning `value` to `name` does when the class holds a property of
/// that name, as Pydantic's `__setattr__` does it: the setter runs, and a
/// property without one is an `AttributeError` titled with the class. `false`
/// where the class has no such property; the caller goes on. The properties
/// the extension gives its classes (`model_fields_set`, `model_extra`) are
/// the pin's properties without a setter.
pub fn assign_to_property(
    obj: &Bound<'_, PyAny>,
    title: &str,
    name: &str,
    value: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let py = obj.py();
    let Ok(held) = obj.get_type().getattr(name) else {
        return Ok(false);
    };
    if held.is_instance(&py.import("builtins")?.getattr("property")?)? {
        let setter = held.getattr("fset")?;
        if setter.is_none() {
            return Err(no_setter(title, name));
        }
        setter.call1((obj, value))?;
        return Ok(true);
    }
    if held.is_instance(&py.import("types")?.getattr("GetSetDescriptorType")?)? {
        return Err(no_setter(title, name));
    }
    Ok(false)
}

fn no_setter(title: &str, name: &str) -> PyErr {
    pyo3::exceptions::PyAttributeError::new_err(format!(
        "property '{name}' of '{title}' object has no setter"
    ))
}

/// `object.__setattr__(obj, name, value)` (the interpreter's generic
/// assignment, past the class's own `__setattr__`): what Pydantic does with a
/// name that is no field.
pub fn generic_setattr(
    obj: &Bound<'_, PyAny>,
    name: &str,
    value: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let name = PyString::new(obj.py(), name);
    crate::rt::pyobj::generic_setattr(obj, name.as_any(), Some(value))
}

/// `object.__delattr__(obj, name)`, its `AttributeError` titled with the class.
pub fn generic_delattr(obj: &Bound<'_, PyAny>, title: &str, name: &str) -> PyResult<()> {
    let py = obj.py();
    let key = PyString::new(py, name);
    match crate::rt::pyobj::generic_setattr(obj, key.as_any(), None) {
        Ok(()) => Ok(()),
        Err(error) => match error.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) {
            true => Err(missing_private(title, name)),
            false => Err(error),
        },
    }
}

/// A fresh empty `dict`: the factory of the commonest private attribute.
pub fn empty_dict(py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(PyDict::new(py).into_any().unbind())
}

/// The error of reading a private attribute that was never set.
pub fn missing_private(title: &str, name: &str) -> PyErr {
    pyo3::exceptions::PyAttributeError::new_err(format!(
        "'{title}' object has no attribute '{name}'"
    ))
}

/// Fields named with the values a caller gave for them.
pub type Given<'py> = Vec<(String, Bound<'py, PyAny>)>;

impl HostFields {
    /// The object held for `name`, if one is.
    pub fn get<'py>(&self, py: Python<'py>, name: &str) -> Option<Bound<'py, PyAny>> {
        self.0
            .load()
            .as_deref()?
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.bind(py).clone())
    }

    /// Whether every field held is one of `names` (no allocation).
    pub fn holds_only(&self, names: &[&str]) -> bool {
        self.0
            .load()
            .as_deref()
            .is_none_or(|all| all.iter().all(|(name, _)| names.contains(&name.as_str())))
    }

    /// Every field held, in the order they were set.
    pub fn names(&self) -> Vec<String> {
        self.0
            .load()
            .as_deref()
            .map(|all| all.iter().map(|(name, _)| name.clone()).collect())
            .unwrap_or_default()
    }

    /// Fields held here that the Rust value also declares: a `model_copy`
    /// put a value there that serde could not read as the field's type, or a
    /// caller assigned one to a mutable model.
    pub fn diverged(&self, declared_host: &[&str]) -> Vec<String> {
        self.names()
            .into_iter()
            .filter(|name| !declared_host.contains(&name.as_str()))
            .collect()
    }

    /// How many of the objects this instance holds are `object`, counted
    /// exactly: the references a model keeps itself to what it handed out,
    /// beside its instance dictionary's. `None` when the set may be another
    /// instance's too (a clone of this one shares it until either changes),
    /// so the count does not tell who else reaches the object.
    pub fn refs_to(&self, object: *mut pyo3::ffi::PyObject) -> Option<usize> {
        let held = self.0.load();
        match held.as_ref() {
            None => Some(0),
            // The swap itself holds one; a guard that took a full
            // reference makes it two, and the answer is then `None`.
            Some(pairs) => (std::sync::Arc::strong_count(pairs) == 1).then(|| {
                pairs
                    .iter()
                    .filter(|(_, value)| value.as_ptr() == object)
                    .count()
            }),
        }
    }

    /// The same set without the fields `names`.
    pub fn without(&self, py: Python<'_>, names: &[&str]) -> Self {
        if names.is_empty() {
            return self.clone();
        }
        let pairs: Vec<(String, Bound<'_, PyAny>)> = self
            .0
            .load()
            .as_deref()
            .map(|all| {
                all.iter()
                    .filter(|(k, _)| !names.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.bind(py).clone()))
                    .collect()
            })
            .unwrap_or_default();
        Self::of(py, pairs)
    }

    fn of(py: Python<'_>, pairs: Vec<(String, Bound<'_, PyAny>)>) -> Self {
        if pairs.is_empty() {
            return Self::default();
        }
        let _ = py;
        Self(arc_swap::ArcSwapOption::new(Some(std::sync::Arc::new(
            pairs.into_iter().map(|(k, v)| (k, v.unbind())).collect(),
        ))))
    }

    /// The same set with `updates` replacing or adding fields.
    pub fn with(&self, py: Python<'_>, updates: Vec<(String, Bound<'_, PyAny>)>) -> Self {
        let mut pairs: Vec<(String, Bound<'_, PyAny>)> = self
            .0
            .load()
            .as_deref()
            .map(|all| {
                all.iter()
                    .map(|(k, v)| (k.clone(), v.bind(py).clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (name, value) in updates {
            match pairs.iter_mut().find(|(k, _)| *k == name) {
                Some(slot) => slot.1 = value,
                None => pairs.push((name, value)),
            }
        }
        Self::of(py, pairs)
    }
}

/// The input of a constructor with the host fields taken out of it.
///
/// `input` is the keywords or the mapping a validator was handed; the host
/// fields it names are returned as objects, the rest as the document serde
/// reads. A host field the input leaves out takes the catalog's default; one
/// without a default is the error Pydantic gives for a missing field.
/// The fields that refuse a non-finite float anywhere under them, as the
/// reference's validators do (JSON would write it as `null`).
const FINITE_ONLY: &[(&str, &str)] = &[
    ("ToolResultImage", "metadata"),
    ("ToolResultBlock", "metadata"),
    ("Message", "metadata"),
    ("ToolResult", "ui_payload"),
    ("Event", "payload"),
];

thread_local! {
    /// Whether the last input `split_host` read without host fields was a
    /// mapping of plain data.
    static LAST_PLAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The record of what a caller supplied in `input`, which `split_host` just
/// read into `document`: off the document when the input was plain data.
pub fn given_of(
    input: &Bound<'_, PyAny>,
    document: &Value,
) -> PyResult<crate::types::pydantic::GivenFields> {
    if LAST_PLAIN.with(|last| last.replace(false)) {
        return Ok(crate::types::pydantic::GivenFields::from_plain(document));
    }
    crate::types::pydantic::GivenFields::from_py(input)
}

/// [`split_host`], with the `mirror` fields kept in both: the document holds
/// them for the Rust value, and the Python objects given for them are held
/// as they were given, so a read hands back the caller's own objects (a
/// list of the caller's messages) while a dump writes the Rust value's.
pub fn split_host_mirrored<'py>(
    py: Python<'py>,
    model: &str,
    host: &[&str],
    mirror: &[&str],
    input: Option<&Bound<'py, PyAny>>,
) -> PyResult<(Value, HostFields)> {
    split_host_mirrored_in(py, None, model, host, mirror, input)
}

/// [`split_host_mirrored`] with the class's own checks, when it has them.
pub(crate) fn split_host_mirrored_in<'py>(
    py: Python<'py>,
    checks: Option<&crate::types::model_input::ClassChecks>,
    model: &str,
    host: &[&str],
    mirror: &[&str],
    input: Option<&Bound<'py, PyAny>>,
) -> PyResult<(Value, HostFields)> {
    // A field the reference judges as it is given, before anything reads it
    // more kindly (the mirrored mapping below takes any object).
    if let Some(input) = input {
        for (owner, field) in FINITE_ONLY {
            if *owner == model {
                crate::types::pydantic::reject_non_finite_in(py, model, field, input)?;
            }
        }
    }
    let (document, held) = match split_host(py, checks, model, host, input) {
        Ok(split) => split,
        Err(error) => match lenient_mirrors(py, model, mirror, input)? {
            // A mapping a mirrored field holds is a `dict[str, Any]` of the
            // reference, which takes any object: the Rust value gets what of
            // it is data (`None` for the rest), and the field reads back the
            // caller's objects.
            Some(lenient) => split_host(py, checks, model, host, Some(&lenient))?,
            None => return Err(error),
        },
    };
    if mirror.is_empty() {
        return Ok((document, held));
    }
    let Some(mapping) = input.and_then(|i| i.cast::<PyDict>().ok()) else {
        return Ok((document, held));
    };
    Ok((
        document,
        held.with(py, mirrored_fields(model, mirror, mapping)?),
    ))
}

/// What the mirrored fields `mirror` of `model` hold for the values
/// `mapping` gives them: the caller's own objects, for the fields given
/// what is already the declared models.
pub(crate) fn mirrored_fields<'py>(
    model: &str,
    mirror: &[&str],
    mapping: &Bound<'py, PyDict>,
) -> PyResult<Vec<(String, Bound<'py, PyAny>)>> {
    let mut kept = Vec::new();
    for name in mirror {
        // Only what is already the declared models: anything else is read
        // as the field declares it, from the Rust value.
        if let Some(value) = mapping.get_item(name)?
            && (!value.is_instance_of::<PyDict>() || declares_a_mapping(model, name))
            && let Some(held) = mirrored(&value)?
        {
            // A field the reference's validator turns into a tuple holds one.
            let frozen = crate::types::model_meta::FROZEN_SEQUENCES
                .iter()
                .any(|(owner, field)| *owner == model && field == name);
            let held = match held.cast::<pyo3::types::PyList>() {
                Ok(list) if frozen => list.to_tuple().into_any(),
                _ => held,
            };
            kept.push((name.to_string(), held));
        }
    }
    Ok(kept)
}

/// Whether field `name` of `model` is declared a mapping (`dict[...]`): only
/// then is a mapping given for it the field's value. A mapping given for a
/// model field (`LLMResponse.message`) is read as that model.
fn declares_a_mapping(model: &str, name: &str) -> bool {
    crate::types::model_catalog::MODELS
        .iter()
        .find(|spec| spec.name == model)
        .and_then(|spec| spec.fields.iter().find(|field| field.name == name))
        .is_some_and(|field| field.annotation.starts_with("dict[") || field.annotation == "dict")
}

/// Whether field `name` of `model` is declared a tuple (`tuple[...]`).
fn declares_a_tuple(model: &str, name: &str) -> bool {
    crate::types::model_catalog::MODELS
        .iter()
        .find(|spec| spec.name == model)
        .and_then(|spec| spec.fields.iter().find(|field| field.name == name))
        .is_some_and(|field| field.annotation.starts_with("tuple[") || field.annotation == "tuple")
}

/// What a host field holds for `value`: the object as it was given, except
/// that a field the reference declares a tuple holds one whatever sequence
/// it was given - a list above all, which is what a JSON document and a
/// dump read back give (`ToolResult.evidence_records: tuple[Any, ...]`).
/// Pydantic reads a list, a set or a frozenset into such a field as a
/// tuple of the same items; two models that differ only in which of them
/// they were given are equal.
fn held_as_declared<'py>(
    model: &str,
    name: &str,
    value: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::types::{PyFrozenSet, PyList, PySet, PyTuple};
    if !declares_a_tuple(model, name) {
        return Ok(value);
    }
    if let Ok(list) = value.cast_exact::<PyList>() {
        return Ok(list.to_tuple().into_any());
    }
    if value.is_instance_of::<PySet>() || value.is_instance_of::<PyFrozenSet>() {
        let items = value.try_iter()?.collect::<PyResult<Vec<_>>>()?;
        return Ok(PyTuple::new(value.py(), items)?.into_any());
    }
    Ok(value)
}

/// Whether `value` holds anything but JSON data as JSON reads it back (exact
/// `dict` with text keys, `list`, `str`, `int`, a finite `float`, `bool`, `None`): a
/// tuple, bytes, a set, a member of an enumeration, any other object.
fn holds_more_than_data(value: &Bound<'_, PyAny>, depth: usize) -> PyResult<bool> {
    crate::rt::depth::level(value.py(), c" while reading a field", || {
        use pyo3::types::{PyBool, PyFloat, PyInt, PyList, PyString};
        // A float that is not finite is more than the document holds: JSON has
        // `null` for it, the reference keeps it.
        if value.is_exact_instance_of::<PyFloat>() {
            return Ok(!value.extract::<f64>()?.is_finite());
        }
        if value.is_none()
            || value.is_exact_instance_of::<PyString>()
            || value.is_exact_instance_of::<PyBool>()
            || value.is_exact_instance_of::<PyInt>()
        {
            return Ok(false);
        }
        if depth > crate::types::model::CHANGE_SCAN_DEPTH {
            return Ok(true);
        }
        if let Ok(dict) = value.cast_exact::<PyDict>() {
            for (key, item) in dict.iter() {
                if !key.is_exact_instance_of::<PyString>()
                    || holds_more_than_data(&item, depth + 1)?
                {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if let Ok(list) = value.cast_exact::<PyList>() {
            for item in list.iter() {
                if holds_more_than_data(&item, depth + 1)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        Ok(true)
    })
}

/// Pydantic's dump of a `dict[str, Any]` value, in `mode`, made by
/// Pydantic itself (`TypeAdapter(dict[str, Any])`), so a value that is not data dumps as
/// the reference dumps it: kept as the object in python mode; bytes as text,
/// a set as a list, and an unknown object refused in JSON mode.
fn dump_any<'py>(value: &Bound<'py, PyAny>, json: bool) -> PyResult<Bound<'py, PyAny>> {
    static ADAPTER: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let py = value.py();
    // The field's own type: the mapping is the one level Pydantic does not
    // count against its 255 of depth, as the mirrored fields are all mappings
    // (`mapping_mirrors`).
    let adapter = ADAPTER.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let pydantic = py.import("pydantic")?;
        let typing = py.import("typing")?;
        let mapping = py.get_type::<PyDict>().get_item((
            py.get_type::<pyo3::types::PyString>(),
            typing.getattr("Any")?,
        ))?;
        Ok(pydantic.getattr("TypeAdapter")?.call1((mapping,))?.unbind())
    })?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("mode", if json { "json" } else { "python" })?;
    // The serializer of `pydantic_core` recurses on the stack by itself (a level to a thousand bytes or more, up to the
    // 255 levels it writes), after this crate's own frames, which a debug build makes several times the size of
    // an optimised one: below `RED_ZONE` the call is made on a heap segment, as a walk the crate makes itself.
    protocore::exec::stack::deep(|| {
        adapter
            .bind(py)
            .call_method("dump_python", (value,), Some(&kwargs))
    })
}

/// The mirrored `dict[str, Any]` fields of an instance that hold more than
/// data, with the objects they hold. A dump of the Rust value writes such a
/// field otherwise than the reference (bytes as base64, a set as a list, an
/// unknown object as `null`), so the dump writes these from the objects.
fn mirrored_beyond_data<'py>(
    mapping_mirrors: &[&'static str],
    obj: &Bound<'py, PyAny>,
    host: &HostFields,
) -> PyResult<Vec<(&'static str, Bound<'py, PyAny>)>> {
    let py = obj.py();
    let mut found = Vec::new();
    if mapping_mirrors.is_empty() {
        return Ok(found);
    }
    let dict = instance_dict(obj)?;
    for name in mapping_mirrors {
        let held = match dict.get_item(*name)? {
            Some(value) => Some(value),
            None => host.get(py, name),
        };
        if let Some(held) = held
            && holds_more_than_data(&held, 0)?
        {
            found.push((*name, held));
        }
    }
    Ok(found)
}

/// The mirrored fields of `model` its reference declares as a mapping
/// (`dict[str, Any]`), in `mirror`'s order.
pub fn mapping_mirrors(model: &str, mirror: &[&'static str]) -> Vec<&'static str> {
    mirror
        .iter()
        .copied()
        .filter(|name| declares_a_mapping(model, name))
        .collect()
}

/// Refuse a selection that reaches into a field the dump writes from its
/// objects: the selection is applied to the Rust value's dump only.
fn refuse_selection_into(
    model: &str,
    name: &str,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<()> {
    let Some(kwargs) = kwargs else {
        return Ok(());
    };
    for keyword in ["include", "exclude"] {
        let Some(selection) = kwargs.get_item(keyword)? else {
            continue;
        };
        let Ok(selection) = selection.cast::<PyDict>() else {
            continue;
        };
        if let Some(under) = selection.get_item(name)?
            && (under.is_instance_of::<PyDict>()
                || under.is_instance_of::<pyo3::types::PySet>()
                || under.is_instance_of::<pyo3::types::PyList>())
        {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "{model}.{name} holds values that are not JSON data; a native model cannot apply \
                 `{keyword}` inside it"
            )));
        }
    }
    Ok(())
}

/// A python-mode or JSON-mode `model_dump` with every mirrored
/// `dict[str, Any]` field that holds more than data written from its objects.
pub fn dump_beyond_data(
    py: Python<'_>,
    model: &str,
    mirror: &[&'static str],
    obj: &Bound<'_, PyAny>,
    host: &HostFields,
    dumped: Py<PyAny>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let found = mirrored_beyond_data(mirror, obj, host)?;
    if found.is_empty() {
        return Ok(dumped);
    }
    let json = kwargs
        .and_then(|k| k.get_item("mode").ok().flatten())
        .is_some_and(|mode| mode.extract::<String>().is_ok_and(|mode| mode == "json"));
    let Ok(out) = dumped.bind(py).cast::<PyDict>() else {
        return Ok(dumped);
    };
    for (name, held) in found {
        if !out.contains(name)? {
            continue;
        }
        refuse_selection_into(model, name, kwargs)?;
        out.set_item(name, dump_any(&held, json)?)?;
    }
    Ok(dumped)
}

/// The same for `model_dump_json`: the document rewritten where a field is.
pub fn dump_json_beyond_data(
    py: Python<'_>,
    model: &str,
    mirror: &[&'static str],
    obj: &Bound<'_, PyAny>,
    host: &HostFields,
    text: String,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<String> {
    let found = mirrored_beyond_data(mirror, obj, host)?;
    if found.is_empty() {
        return Ok(text);
    }
    let mut document = crate::types::pydantic::document_of_text(py, &text)?;
    let Some(object) = document.as_object_mut() else {
        return Ok(text);
    };
    let mut changed = false;
    for (name, held) in found {
        let Some(slot) = object.get_mut(name) else {
            continue;
        };
        refuse_selection_into(model, name, kwargs)?;
        let written = dump_any(&held, true).map_err(|err| {
            // Named by what raised it, as Pydantic names it: its own refusal
            // of an object it cannot write, a `ValueError` for a value
            // nested past the 255 levels its writer reaches.
            let kind = err.get_type(py).name().map_or_else(
                |_| "PydanticSerializationError".to_string(),
                |name| name.to_string(),
            );
            let message = format!("Error serializing to JSON: {kind}: {}", err.value(py));
            match py
                .import("pydantic_core")
                .and_then(|m| m.getattr("PydanticSerializationError"))
                .and_then(|cls| cls.call1((message.clone(),)))
            {
                Ok(error) => PyErr::from_value(error),
                Err(_) => pyo3::exceptions::PyValueError::new_err(message),
            }
        })?;
        *slot = crate::types::pydantic::json_from_py(&written)?;
        changed = true;
    }
    if !changed {
        return Ok(text);
    }
    let indent = kwargs
        .and_then(|k| k.get_item("indent").ok().flatten())
        .and_then(|v| v.extract::<usize>().ok());
    let ascii = kwargs
        .and_then(|k| k.get_item("ensure_ascii").ok().flatten())
        .is_some_and(|v| v.is_truthy().unwrap_or(false));
    let options = crate::types::pydantic::JsonLayout {
        indent,
        ensure_ascii: ascii,
    };
    crate::types::pydantic::write_json_layout(&document, &options)
}

/// `input` with every mirrored mapping that is not data made data, or
/// `None` when there is none such.
fn lenient_mirrors<'py>(
    py: Python<'py>,
    model: &str,
    mirror: &[&str],
    input: Option<&Bound<'py, PyAny>>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(mapping) = input.and_then(|i| i.cast::<PyDict>().ok()) else {
        return Ok(None);
    };
    let mut lenient: Option<Bound<'py, PyDict>> = None;
    for name in mirror {
        let Some(value) = mapping.get_item(name)? else {
            continue;
        };
        let Ok(inner) = value.cast::<PyDict>() else {
            continue;
        };
        if !declares_a_mapping(model, name) {
            continue;
        }
        if crate::types::pydantic::py_to_value_below(
            inner.as_any(),
            crate::types::pydantic::FIELD_LEVELS,
        )
        .is_ok()
        {
            continue;
        }
        let data = Value::Object(crate::types::pydantic::lenient_map(inner)?);
        let copy = match &lenient {
            Some(copy) => copy.clone(),
            None => mapping.copy()?,
        };
        copy.set_item(name, crate::types::pydantic::json_to_py(py, &data)?)?;
        lenient = Some(copy);
    }
    Ok(lenient.map(Bound::into_any))
}

/// What a mirrored field holds for `value`, as Pydantic would: a model as
/// it is; a list or tuple of nothing but models as a new one of the same
/// models; a mapping as a new mapping of the same values (an `Any` value
/// is kept as the object it is). Anything else is read from the Rust value.
fn mirrored<'py>(value: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    if let Ok(mapping) = value.cast::<PyDict>() {
        return Ok(Some(mapping.copy()?.into_any()));
    }
    let items: Vec<Bound<'py, PyAny>> = match value.cast::<pyo3::types::PyList>() {
        Ok(list) => list.iter().collect(),
        Err(_) => match value.cast::<pyo3::types::PyTuple>() {
            Ok(tuple) => tuple.iter().collect(),
            Err(_) => {
                return Ok(is_model_type(&value.get_type())?.then(|| value.clone()));
            }
        },
    };
    for item in &items {
        if !is_model_type(&item.get_type())? {
            return Ok(None);
        }
    }
    match value.is_instance_of::<pyo3::types::PyList>() {
        true => Ok(Some(
            pyo3::types::PyList::new(value.py(), items)?.into_any(),
        )),
        false => Ok(Some(
            pyo3::types::PyTuple::new(value.py(), items)?.into_any(),
        )),
    }
}

pub fn split_host<'py>(
    py: Python<'py>,
    checks: Option<&crate::types::model_input::ClassChecks>,
    model: &str,
    host: &[&str],
    input: Option<&Bound<'py, PyAny>>,
) -> PyResult<(Value, HostFields)> {
    // A `datetime` field given an object rather than text (`model_datetime`):
    // the document reads what Pydantic reads of it, and a `datetime` object
    // is held as given.
    if let Some(given) = input
        && let Some((stood_in, held)) = crate::types::model_datetime::split(py, model, given)?
    {
        let (document, fields) =
            split_host_dated(py, checks, model, host, Some(stood_in.as_any()))?;
        return Ok((document, fields.with(py, held)));
    }
    split_host_dated(py, checks, model, host, input)
}

fn split_host_dated<'py>(
    py: Python<'py>,
    checks: Option<&crate::types::model_input::ClassChecks>,
    model: &str,
    host: &[&str],
    input: Option<&Bound<'py, PyAny>>,
) -> PyResult<(Value, HostFields)> {
    // A float field given `inf`, `-inf` or `nan` (see `model_non_finite`).
    if let Some(given) = input
        && let Some((stood_in, held)) = crate::types::model_non_finite::split(
            py,
            checks,
            model,
            &crate::types::model_input::called_as(model),
            given,
        )?
    {
        let (document, fields) = split_host_with(py, model, host, Some(stood_in.as_any()))?;
        return Ok((document, fields.with(py, held)));
    }
    split_host_with(py, model, host, input)
}

fn split_host_with<'py>(
    py: Python<'py>,
    model: &str,
    host: &[&str],
    input: Option<&Bound<'py, PyAny>>,
) -> PyResult<(Value, HostFields)> {
    let _ = crate::types::pydantic::take_lossy();
    let read = split_host_read(py, model, host, input)?;
    // The document wrote a non-finite float as `null`. The reference keeps
    // the float in a field that takes arbitrary data, so the field holds what
    // the caller gave (`model_non_finite`).
    if let Some(given) = input
        && crate::types::pydantic::take_lossy()
        && let Some((stood_in, held)) =
            crate::types::model_non_finite::hold_in_containers(py, model, given)?
    {
        let (document, fields) = split_host_read(py, model, host, Some(stood_in.as_any()))?;
        return Ok((document, fields.with(py, held)));
    }
    Ok(read)
}

fn split_host_read<'py>(
    py: Python<'py>,
    model: &str,
    host: &[&str],
    input: Option<&Bound<'py, PyAny>>,
) -> PyResult<(Value, HostFields)> {
    // A field the reference reads back from canonical JSON (see
    // `model_json_object`): replaced by what it holds, or refused.
    let canonical;
    let input = match input {
        Some(given) => match crate::types::model_json_object::canonicalise(py, model, given)? {
            Some(replaced) => {
                canonical = replaced;
                Some(canonical.as_any())
            }
            None => Some(given),
        },
        None => None,
    };
    LAST_PLAIN.with(|last| last.set(false));
    let Some(input) = input else {
        return Ok((
            Value::Object(serde_json::Map::new()),
            host_defaults(py, model, host, &[])?,
        ));
    };
    if host.is_empty() {
        let (document, plain) = crate::types::pydantic::py_to_value_plain(input)?;
        LAST_PLAIN.with(|last| last.set(plain && input.is_instance_of::<PyDict>()));
        return Ok((document, HostFields::default()));
    }
    let Ok(mapping) = input.cast::<PyDict>() else {
        return Ok((
            crate::types::pydantic::py_to_value(input)?,
            HostFields::default(),
        ));
    };
    let rest = PyDict::new(py);
    let mut given: Vec<(String, Bound<'py, PyAny>)> = Vec::new();
    for (key, value) in mapping.iter() {
        match key.extract::<String>() {
            Ok(name) if host.contains(&name.as_str()) => {
                let held = held_as_declared(model, &name, value)?;
                given.push((name, held));
            }
            _ => rest.set_item(key, value)?,
        }
    }
    let defaults = host_defaults(py, model, host, &given)?;
    let mut pairs = given;
    for name in defaults.names() {
        if let Some(value) = defaults.get(py, &name) {
            pairs.push((name, value));
        }
    }
    Ok((
        crate::types::pydantic::py_to_value(rest.as_any())?,
        HostFields::of(py, pairs),
    ))
}

fn host_defaults<'py>(
    py: Python<'py>,
    model: &str,
    host: &[&str],
    given: &[(String, Bound<'py, PyAny>)],
) -> PyResult<HostFields> {
    let mut pairs = Vec::new();
    if host.iter().all(|name| given.iter().any(|(k, _)| k == name)) {
        return Ok(HostFields::default());
    }
    let declared = crate::types::model_meta::declared_fields(py, model)?;
    let declared = declared.bind(py);
    for name in host {
        if given.iter().any(|(k, _)| k == name) {
            continue;
        }
        let Some(info) = declared.get_item(name)? else {
            return Err(pyo3::exceptions::PyKeyError::new_err(format!(
                "{model} declares no field {name}"
            )));
        };
        // What the catalog declares, not what a caller assigned to the
        // class's `FieldInfo` and has not rebuilt (a rebuild's default, a
        // subclass's own copy, is put into the input by `model_api::merged`
        // before this reads it).
        let info = info.cast::<crate::types::model_meta::PyFieldInfo>()?;
        match info.get().catalog_resolve(py)? {
            Some(default) => pairs.push(((*name).to_string(), default.into_bound(py))),
            None => {
                return Err(crate::types::pydantic::pydantic_field_error(
                    py,
                    model,
                    name,
                    "Field required",
                ));
            }
        }
    }
    Ok(HostFields::of(py, pairs))
}

/// `__dict__` as Pydantic's model hands it to `vars()`: every declared field
/// in the order the class declares them, then whatever else the instance
/// holds (the fields a Python subclass declares, in its order).
pub fn declared_dict<'py>(model: &str, dict: Bound<'py, PyDict>) -> PyResult<Bound<'py, PyDict>> {
    let py = dict.py();
    let layout = crate::types::model_fields::layout(py, model);
    let in_order = dict
        .keys()
        .iter()
        .zip(layout.keys.iter())
        .all(|(held, key)| held.is(key.bind(py)));
    if in_order {
        return Ok(dict);
    }
    let items: Vec<(Bound<'py, PyAny>, Bound<'py, PyAny>)> = dict.items().extract()?;
    dict.clear();
    for key in &layout.keys {
        if let Some((_, value)) = items
            .iter()
            .find(|(held, _)| held.eq(key.bind(py)).unwrap_or(false))
        {
            dict.set_item(key.bind(py), value)?;
        }
    }
    for (key, value) in &items {
        if !dict.contains(key)? {
            dict.set_item(key, value)?;
        }
    }
    Ok(dict)
}

/// Write `values` into the instance dictionary of `obj`, where a field read
/// finds them without calling into the extension.
pub fn fill_fields<S: AsRef<str>>(
    obj: &Bound<'_, PyAny>,
    values: Vec<(S, Py<PyAny>)>,
) -> PyResult<()> {
    let py = obj.py();
    let dict = instance_dict(obj)?;
    for (name, value) in values {
        dict.set_item(PyString::intern(py, name.as_ref()), value)?;
    }
    Ok(())
}

/// What is told when an instance writes fields into its dictionary: from
/// then on Python holds the objects of those fields and can change a
/// container among them in place, without a call the extension sees.
type HandedOut = for<'a, 'py> fn(&'a Bound<'py, PyAny>);

static HANDED_OUT: std::sync::OnceLock<HandedOut> = std::sync::OnceLock::new();

/// Tell `hook` every time an instance hands fields out (the first read of
/// an instance, and a field held back until it is asked for). One hook for
/// the process: who holds instances in a native form too and has to look at
/// them again.
pub(crate) fn on_handed_out(hook: HandedOut) {
    let _ = HANDED_OUT.set(hook);
}

/// Tell the hook of [`on_handed_out`] that `obj` handed its fields out.
pub fn handed_out(obj: &Bound<'_, PyAny>) {
    if let Some(hook) = HANDED_OUT.get() {
        hook(obj);
    }
}

/// The field `name` of `obj`, after writing every field into its instance
/// dictionary if that has not been done yet.
pub fn read_field(
    model: &str,
    obj: &Bound<'_, PyAny>,
    name: &str,
    values: impl Fn() -> PyResult<Vec<(&'static str, Py<PyAny>)>>,
) -> PyResult<Py<PyAny>> {
    let py = obj.py();
    let dict = instance_dict(obj)?;
    let layout = crate::types::model_fields::layout(py, model);
    let declared = layout.declares(name);
    // A field a caller can change in place (a mapping, a sequence) read on an
    // instance nothing has read: only that field is made. The model's other
    // fields are not read with it, and a read of one of them later makes it
    // as a field held back until now is made.
    let found = match dict.is_empty() && !(declared && layout.is_container(name)) {
        // The first read: every field nobody can change goes into the
        // dictionary, and the one asked for.
        true => {
            let found =
                crate::types::model_fields::fill_unheld(&dict, model, values()?, Some(name))?;
            handed_out(obj);
            found
        }
        false => match dict.get_item(name)? {
            Some(value) => return Ok(value.unbind()),
            // A field held back until now: handed out from here on.
            None if declared => {
                let one = crate::types::model_fields::only_field(name, &values)?;
                let found = crate::types::model_fields::fill_unheld(&dict, model, one, Some(name))?;
                handed_out(obj);
                found
            }
            None => None,
        },
    };
    match found {
        Some(value) => Ok(value),
        None => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
            "'{}' object has no attribute '{name}'",
            obj.get_type().name()?
        ))),
    }
}

/// The fields in the instance dictionary of `obj`, writing them first if the
/// instance has not been read yet.
pub fn current_fields(
    model: &str,
    obj: &Bound<'_, PyAny>,
    values: impl FnOnce() -> PyResult<Vec<(&'static str, Py<PyAny>)>>,
) -> PyResult<Vec<(String, Py<PyAny>)>> {
    let dict = instance_dict(obj)?;
    // Everything, held-back fields included: they are handed out now.
    let all = values()?;
    let missing: Vec<_> = all
        .into_iter()
        .filter(|(name, _)| !dict.contains(*name).unwrap_or(true))
        .collect();
    let handed = !missing.is_empty();
    crate::types::model_fields::fill(&dict, model, missing)?;
    if handed {
        handed_out(obj);
    }
    dict.iter()
        .map(|(k, v)| Ok((k.extract::<String>()?, v.unbind())))
        .collect()
}

/// The instance dictionary of `obj` copied, with `update` written over the
/// fields it holds - what `model_copy` gives the copy to read.
pub fn copied_fields<'py>(
    model: &str,
    obj: &Bound<'py, PyAny>,
    update: Option<&Bound<'py, PyDict>>,
    values: impl FnOnce() -> PyResult<Vec<(&'static str, Py<PyAny>)>>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = obj.py();
    let dict = instance_dict(obj)?;
    if dict.is_empty() {
        crate::types::model_fields::fill_unheld(&dict, model, values()?, None)?;
        handed_out(obj);
    }
    // What this instance has handed out, shared with the copy as Pydantic's
    // shallow copy shares it; what it has not, the copy reads from the
    // Rust value they share.
    let copied = dict.copy()?;
    if let Some(update) = update {
        let declared = &crate::types::model_fields::layout(py, model).names;
        for (key, value) in update.iter() {
            if copied.contains(&key)?
                || key
                    .extract::<String>()
                    .is_ok_and(|k| declared.contains(&k.as_str()))
            {
                copied.set_item(key, value)?;
            }
        }
    }
    Ok(copied)
}

thread_local! {
    /// The value the next constructor call on this thread builds instead of
    /// reading its keywords: how a copy of an instance of a Python subclass
    /// is made an instance of that subclass ([`prepare_instance`]).
    static PREPARED: std::cell::RefCell<Option<Box<dyn std::any::Any>>> =
        const { std::cell::RefCell::new(None) };
}

/// Have the next constructor call of the model `T` on this thread build `value`.
pub fn prepare_instance<T: 'static>(value: T) {
    PREPARED.with(|slot| *slot.borrow_mut() = Some(Box::new(value)));
}

/// The value [`prepare_instance`] left for the model `T`, taken.
pub fn take_prepared_instance<T: 'static>() -> Option<T> {
    PREPARED.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.take()?.downcast::<T>() {
            Ok(value) => Some(*value),
            Err(other) => {
                *slot = Some(other);
                None
            }
        }
    })
}

/// The instance dictionary of `obj` with every declared field in it - what a
/// Pydantic model's `__dict__` holds, and what its equality, hash and copies
/// read. A field held back until now is handed out from here on.
pub fn materialized<'py>(
    model: &str,
    obj: &Bound<'py, PyAny>,
    exact: bool,
    values: impl FnOnce() -> PyResult<Vec<(&'static str, Py<PyAny>)>>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = obj.py();
    let dict = instance_dict(obj)?;
    let layout = crate::types::model_fields::layout(py, model);
    // The dictionary of an instance of the native class itself holds nothing
    // but declared fields, so a full one holds them all.
    let mut complete = exact && dict.len() >= layout.keys.len();
    if !complete {
        complete = true;
        for key in &layout.keys {
            if !dict.contains(key.bind(py))? {
                complete = false;
                break;
            }
        }
    }
    if !complete {
        let missing: Vec<_> = values()?
            .into_iter()
            .filter(|(name, _)| !dict.contains(*name).unwrap_or(true))
            .collect();
        let handed = !missing.is_empty();
        crate::types::model_fields::fill(&dict, model, missing)?;
        // Python reads them from the dictionary from here on, as from every
        // other place that fills it.
        if handed {
            handed_out(obj);
        }
    }
    Ok(dict)
}

/// `dict` copied the way `copy.deepcopy` copies it, sharing `memo`.
pub fn deep_copied<'py>(
    dict: &Bound<'py, PyDict>,
    memo: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = dict.py();
    let memo = match memo {
        Some(memo) if !memo.is_none() => memo,
        _ => PyDict::new(py).into_any(),
    };
    py.import("copy")?
        .getattr("deepcopy")?
        .call1((dict, memo))?
        .cast_into::<PyDict>()
        .map_err(Into::into)
}

/// Write `update` over the fields `dict` holds, as `model_copy` does: a name
/// the model declares, or one the dictionary already holds (a field a Python
/// subclass declares).
pub fn apply_update(
    model: &str,
    dict: &Bound<'_, PyDict>,
    update: Option<&Bound<'_, PyDict>>,
) -> PyResult<()> {
    let Some(update) = update else {
        return Ok(());
    };
    let py = dict.py();
    let declared = &crate::types::model_fields::layout(py, model).names;
    for (key, value) in update.iter() {
        if dict.contains(&key)?
            || key
                .extract::<String>()
                .is_ok_and(|k| declared.contains(&k.as_str()))
        {
            dict.set_item(key, value)?;
        }
    }
    Ok(())
}

/// The hash of a frozen model as Pydantic computes it: the values of its
/// fields, in the order they are declared, as one tuple. A field holding
/// something unhashable (a `dict`) makes the model unhashable, with the
/// `TypeError` Python gives for that value.
pub fn fields_hash(model: &str, dict: &Bound<'_, PyDict>) -> PyResult<isize> {
    let py = dict.py();
    let layout = crate::types::model_fields::layout(py, model);
    let mut values: Vec<Bound<'_, PyAny>> = Vec::with_capacity(dict.len());
    for key in &layout.keys {
        if let Some(value) = dict.get_item(key.bind(py))? {
            values.push(value);
        }
    }
    if dict.len() > values.len() {
        // The fields a Python subclass declares, after the native ones.
        let mut extra: Vec<(String, Bound<'_, PyAny>)> = Vec::new();
        for (key, value) in dict.iter() {
            let name = key.extract::<String>()?;
            if !layout.names.contains(&name.as_str()) && !name.starts_with('_') {
                extra.push((name, value));
            }
        }
        extra.sort_by(|a, b| a.0.cmp(&b.0));
        values.extend(extra.into_iter().map(|(_, value)| value));
    }
    pyo3::types::PyTuple::new(py, values)?.hash()
}

/// The record `model_construct` keeps of the fields it was given: the names
/// in `fields_set` when the caller names them, otherwise every name given.
pub fn constructed_given(
    values: &Bound<'_, PyDict>,
    fields_set: Option<&Bound<'_, PyAny>>,
) -> PyResult<crate::types::pydantic::GivenFields> {
    let Some(fields_set) = fields_set.filter(|names| !names.is_none()) else {
        return crate::types::pydantic::GivenFields::from_kwargs(Some(values));
    };
    let named = PyDict::new(values.py());
    for name in fields_set.try_iter()? {
        let name = name?;
        match values.get_item(&name)? {
            Some(value) => named.set_item(&name, value)?,
            None => named.set_item(&name, true)?,
        }
    }
    crate::types::pydantic::GivenFields::from_kwargs(Some(&named))
}

/// The values given to `model_construct` that are scalars of another type
/// than the one the field reads back as (a `str` for a `StrEnum` field): they
/// are held as the objects given, as Pydantic stores them unconverted.
pub fn construct_retyped<'py>(
    py: Python<'py>,
    given: &Bound<'py, PyDict>,
    read: &[(&'static str, Py<PyAny>)],
) -> PyResult<Vec<(String, Bound<'py, PyAny>)>> {
    let mut retyped = Vec::new();
    for (name, value) in read {
        let Some(supplied) = given.get_item(*name)? else {
            continue;
        };
        let value = value.bind(py);
        if supplied.is_instance_of::<pyo3::types::PyString>()
            && !supplied.get_type().is(value.get_type())
            && !value.is_none()
            && !value.is_instance_of::<pyo3::types::PyDict>()
        {
            retyped.push((name.to_string(), supplied));
        }
    }
    Ok(retyped)
}

/// The error `model_construct` raises for values the Rust value cannot hold.
pub fn construct_refused(py: Python<'_>, model: &str, err: PyErr) -> PyErr {
    pyo3::exceptions::PyTypeError::new_err(format!(
        "{model}.model_construct() cannot build a native model out of these values: every \
         required field must be given and every value must be one its field can hold ({})",
        err.value(py)
    ))
}

/// Refuse a `model_construct` value the Rust value would hold as something
/// else. Pydantic stores such a value unconverted and dumps it as it is; a
/// native model dumps its Rust value, so a stamp given as text would dump as a
/// `datetime`. Rather than answer differently, the call says so. A list and a
/// tuple of the same items are the same value here.
pub fn construct_holds_as_given(
    py: Python<'_>,
    model: &str,
    given: &Bound<'_, PyDict>,
    read: Vec<(&'static str, Py<PyAny>)>,
) -> PyResult<()> {
    fn as_items<'py>(value: &Bound<'py, PyAny>) -> Option<Bound<'py, pyo3::types::PyTuple>> {
        if let Ok(list) = value.cast::<pyo3::types::PyList>() {
            return Some(list.to_tuple());
        }
        value.cast::<pyo3::types::PyTuple>().ok().cloned()
    }
    for (name, value) in read {
        let Some(supplied) = given.get_item(name)? else {
            continue;
        };
        let value = value.bind(py);
        let same = match (as_items(&supplied), as_items(value)) {
            (Some(a), Some(b)) => a.eq(b)?,
            _ => supplied.eq(value)?,
        };
        if !same {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "{model}.model_construct() was given {name}={} where the field holds {}: a native \
                 model holds its fields as their declared types, so model_construct takes values \
                 already of those types",
                supplied.repr()?,
                value.repr()?
            )));
        }
    }
    Ok(())
}

/// The models whose python-mode dump is not simply what their fields hold:
/// a serialiser of the reference leaves a field out or respells it, or a
/// computed field joins them.
const DUMPS_OTHERWISE: &[&str] = &[
    "TextBlock",
    "ToolResultImage",
    "ToolResultBlock",
    "Message",
    "RequirementsManifest",
    "EvidenceRecord",
];

/// Whether a plain `model_dump()` of `model` is its fields as they are held.
pub fn dumps_as_held(model: &str) -> bool {
    !DUMPS_OTHERWISE.contains(&model) && crate::types::model_meta::excluded_fields(model).is_empty()
}

/// A plain python-mode dump read off a complete instance dictionary: every
/// declared field in declaration order, a container copied (a caller editing
/// the dump does not edit the model). `None` where a field holds something
/// other than plain data - a model, an object of a type this does not know -
/// which the full dump answers for.
pub fn plain_dump(
    py: Python<'_>,
    model: &str,
    dict: &Bound<'_, PyDict>,
) -> PyResult<Option<Py<PyAny>>> {
    let layout = crate::types::model_fields::layout(py, model);
    let out = PyDict::new(py);
    for key in &layout.keys {
        let key = key.bind(py);
        let Some(value) = dict.get_item(key)? else {
            return Ok(None);
        };
        let Some(copy) = plain_copy(&value, 0)? else {
            return Ok(None);
        };
        out.set_item(key, copy)?;
    }
    Ok(Some(out.into_any().unbind()))
}

fn plain_copy<'py>(value: &Bound<'py, PyAny>, depth: usize) -> PyResult<Option<Bound<'py, PyAny>>> {
    crate::rt::depth::level(value.py(), c" while copying a field", || {
        use pyo3::types::{
            PyBool, PyBytes, PyDate, PyDelta, PyFloat, PyInt, PyList, PyTime, PyTuple,
        };
        if value.is_none()
            || value.is_instance_of::<PyString>()
            || value.is_instance_of::<PyBool>()
            || value.is_instance_of::<PyInt>()
            || value.is_instance_of::<PyFloat>()
            || value.is_instance_of::<PyDate>()
            || value.is_instance_of::<PyTime>()
            || value.is_instance_of::<PyDelta>()
            || value.is_instance_of::<PyBytes>()
        {
            return Ok(Some(value.clone()));
        }
        if depth >= CHANGE_SCAN_DEPTH {
            return Ok(None);
        }
        let py = value.py();
        if let Ok(list) = value.cast::<PyList>() {
            let mut items = Vec::with_capacity(list.len());
            for item in list.iter() {
                let Some(copy) = plain_copy(&item, depth + 1)? else {
                    return Ok(None);
                };
                items.push(copy);
            }
            return Ok(Some(PyList::new(py, items)?.into_any()));
        }
        if let Ok(tuple) = value.cast::<PyTuple>() {
            let mut items = Vec::with_capacity(tuple.len());
            for item in tuple.iter() {
                let Some(copy) = plain_copy(&item, depth + 1)? else {
                    return Ok(None);
                };
                items.push(copy);
            }
            return Ok(Some(PyTuple::new(py, items)?.into_any()));
        }
        if let Ok(mapping) = value.cast::<PyDict>() {
            let out = PyDict::new(py);
            for (key, item) in mapping.iter() {
                let Some(copy) = plain_copy(&item, depth + 1)? else {
                    return Ok(None);
                };
                out.set_item(key, copy)?;
            }
            return Ok(Some(out.into_any()));
        }
        Ok(None)
    })
}

/// How the document of an instance of one native class is read straight off
/// its Rust value: the document, and the record of what its caller supplied
/// (`None`: no record was kept). `None` overall leaves the instance to be
/// read through its dump.
/// One private attribute of a model: its name and the function that makes
/// its default for a new instance.
pub type PrivateDefault = (&'static str, fn(Python<'_>) -> PyResult<Py<PyAny>>);

pub type NativeRead = fn(&Bound<'_, PyAny>, NativePart) -> Option<PyResult<Value>>;

/// What [`native_read`] reads of an instance.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NativePart {
    /// The document its JSON dump would give.
    Document,
    /// The record of what its caller supplied (null: none was kept).
    Record,
    /// Not a read: the record of a model that was made as a field of another
    /// is the one the other holds under that field (the parent and the path
    /// are `pydantic::take_under`'s).
    Under,
}

thread_local! {
    /// The native classes whose instances [`native_read`] reads, on this
    /// thread (each registers itself the first time it makes an instance
    /// here; an instance of one that has not is read through its dump).
    static NATIVE_READS: std::cell::RefCell<Vec<(usize, NativeRead)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Make instances of the class at `class` readable by [`native_read`].
pub fn register_native_read(class: usize, read: NativeRead) {
    NATIVE_READS.with(|all| {
        let mut all = all.borrow_mut();
        if !all.iter().any(|(known, _)| *known == class) {
            all.push((class, read));
        }
    });
}

/// The document and record of `obj` when it is an instance of a native
/// class itself (not a Python subclass of one), read off its Rust value
/// without asking the instance for a dump.
pub fn native_read(obj: &Bound<'_, PyAny>, part: NativePart) -> Option<PyResult<Value>> {
    let class = obj.get_type().as_ptr() as usize;
    let read = NATIVE_READS.with(|all| {
        all.borrow()
            .iter()
            .find(|(known, _)| *known == class)
            .map(|(_, read)| *read)
    })?;
    read(obj, part)
}

/// Make `dict` the instance dictionary of `obj` (a new instance, nothing
/// read from it yet), past the model's own `__setattr__`.
pub fn replace_dict(obj: &Bound<'_, PyAny>, dict: &Bound<'_, PyDict>) -> PyResult<()> {
    // SAFETY: both pointers are live objects held by the bound references
    // for the duration of the call; the generic setter takes its own
    // reference to `dict` and checks that it is a dictionary.
    let rc = unsafe {
        pyo3::ffi::PyObject_GenericSetDict(obj.as_ptr(), dict.as_ptr(), std::ptr::null_mut())
    };
    if rc != 0 {
        return Err(PyErr::fetch(obj.py()));
    }
    Ok(())
}

/// Whether dump keywords ask for the JSON mode.
pub fn dump_mode_is_json(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<bool> {
    let Some(mode) = kwargs.map(|k| k.get_item("mode")).transpose()?.flatten() else {
        return Ok(false);
    };
    Ok(mode.extract::<String>().is_ok_and(|mode| mode == "json"))
}

/// Write every entry of `values` into the instance dictionary of `obj`.
pub fn fill_from(obj: &Bound<'_, PyAny>, values: &Bound<'_, PyDict>) -> PyResult<()> {
    let py = obj.py();
    let _ = py;
    instance_dict(obj)?.update(values.as_mapping())
}

/// Every declared field of `model` with the value a Python reader gets: the
/// host objects where the model holds one, the Rust value read back as the
/// field's declared type otherwise (`model_fields.rs`). `special` answers a
/// field first (an interned enumeration member); `None` falls through.
pub fn field_values<T: serde::Serialize>(
    py: Python<'_>,
    model: &str,
    inner: &T,
    host: &HostFields,
    special: impl Fn(&str, &Bound<'_, PyAny>) -> Option<PyResult<Py<PyAny>>>,
) -> PyResult<Vec<(&'static str, Py<PyAny>)>> {
    crate::types::model_fields::field_values(py, model, inner, host, &special)
}

/// Put the host fields into a python-mode dump, and take out what the catalog
/// excludes. `kwargs` are the caller's dump keywords.
pub fn host_dump(
    py: Python<'_>,
    cls: &Bound<'_, pyo3::types::PyType>,
    model: &str,
    dumped: Py<PyAny>,
    host: &HostFields,
    given: &crate::types::pydantic::GivenFields,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let keywords = DumpKeywords::read(py, cls, model, given, kwargs)?;
    // A python-mode dump holds what each field declares (a tuple, an
    // enumeration member), whichever module the Rust type lives in.
    let dumped = match keywords.json {
        true => dumped,
        false => crate::types::model_meta::as_declared(py, dumped, model)?,
    };
    let excluded = crate::types::model_meta::excluded_fields(model);
    if host.names().is_empty() && excluded.is_empty() {
        return Ok(dumped);
    }
    let bound = dumped.bind(py);
    let Ok(mapping) = bound.cast::<PyDict>() else {
        return Ok(dumped);
    };
    let out = PyDict::new(py);
    for (name, _annotation, _module) in crate::types::model_meta::declared(model) {
        if excluded.contains(&name) {
            continue;
        }
        if let Some(value) = host.get(py, name) {
            if !keywords.keeps(py, name, &value)? {
                continue;
            }
            let value = match keywords.json {
                // A non-finite float of a field typed as numbers stays a
                // float in a python-mode dump of JSON mode, as Pydantic
                // writes it (an `Any` writes `None`).
                true if crate::types::model_non_finite::typed_as_floats(model, name) => value,
                true => {
                    crate::types::pydantic::json_to_py(py, &host_json(py, model, name, &value)?)?
                        .into_bound(py)
                }
                false => value,
            };
            out.set_item(name, value)?;
        } else if let Some(value) = mapping.get_item(name)? {
            out.set_item(name, value)?;
        }
    }
    // Anything the dump holds that the catalog does not declare (an alias, a
    // computed field) keeps its place at the end.
    for (key, value) in mapping.iter() {
        if !out.contains(&key)? && !excluded.iter().any(|e| key.eq(*e).unwrap_or(false)) {
            out.set_item(key, value)?;
        }
    }
    Ok(out.into_any().unbind())
}

/// The same for a JSON dump: the document is read back, changed and written
/// again with the caller's `indent`, only when there is something to change.
pub fn host_dump_json(
    py: Python<'_>,
    cls: &Bound<'_, pyo3::types::PyType>,
    model: &str,
    text: String,
    host: &HostFields,
    given: &crate::types::pydantic::GivenFields,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<String> {
    let excluded = crate::types::model_meta::excluded_fields(model);
    let shown: Vec<String> = host
        .names()
        .into_iter()
        .filter(|name| !excluded.contains(&name.as_str()))
        .collect();
    let drops = !excluded.is_empty() && excluded.iter().any(|e| text.contains(&format!("\"{e}\"")));
    if shown.is_empty() && !drops {
        return Ok(text);
    }
    let keywords = DumpKeywords::read(py, cls, model, given, kwargs)?;
    let mut document = crate::types::pydantic::document_of_text(py, &text)?;
    let Some(object) = document.as_object_mut() else {
        return Ok(text);
    };
    for name in &excluded {
        object.shift_remove(*name);
    }
    let mut ordered = serde_json::Map::new();
    for (name, _annotation, _module) in crate::types::model_meta::declared(model) {
        if let Some(value) = host.get(py, name) {
            if excluded.contains(&name) || !keywords.keeps(py, name, &value)? {
                continue;
            }
            // What the document holds for the field is the Rust value's,
            // not the object the instance holds: the object is written.
            object.shift_remove(name);
            ordered.insert(name.to_string(), host_json(py, model, name, &value)?);
        } else if let Some(value) = object.shift_remove(name) {
            ordered.insert(name.to_string(), value);
        }
    }
    ordered.extend(std::mem::take(object));
    let document = Value::Object(ordered);
    let indent = kwargs
        .and_then(|k| k.get_item("indent").ok().flatten())
        .and_then(|v| v.extract::<usize>().ok());
    let ascii = kwargs
        .and_then(|k| k.get_item("ensure_ascii").ok().flatten())
        .is_some_and(|v| v.is_truthy().unwrap_or(false));
    crate::types::pydantic::write_json_layout(
        &document,
        &crate::types::pydantic::JsonLayout {
            indent,
            ensure_ascii: ascii,
        },
    )
}

fn host_json(py: Python<'_>, model: &str, name: &str, value: &Bound<'_, PyAny>) -> PyResult<Value> {
    crate::types::pydantic::json_from_py(value).map_err(|_| {
        let message = format!(
            "Unable to serialize unknown type: {} (field {name} of {model})",
            value
                .get_type()
                .name()
                .map(|n| n.to_string())
                .unwrap_or_default()
        );
        match py
            .import("pydantic_core")
            .and_then(|m| m.getattr("PydanticSerializationError"))
            .and_then(|kind| kind.call1((message.clone(),)))
        {
            Ok(error) => PyErr::from_value(error),
            Err(_) => pyo3::exceptions::PyValueError::new_err(message),
        }
    })
}

/// The dump keywords that decide whether a host field is in a dump.
struct DumpKeywords {
    json: bool,
    include: Option<Py<PyAny>>,
    exclude: Option<Py<PyAny>>,
    exclude_none: bool,
    /// `exclude_unset`: the fields the caller supplied, when it asks for it
    /// and a record of them was kept.
    set_only: Option<Vec<String>>,
    /// `exclude_defaults`: the class dumped and the native model it is, whose
    /// defaults a value is compared with.
    defaults_of: Option<(Py<pyo3::types::PyType>, String)>,
}

impl DumpKeywords {
    fn read(
        py: Python<'_>,
        cls: &Bound<'_, pyo3::types::PyType>,
        model: &str,
        given: &crate::types::pydantic::GivenFields,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let get = |key: &str| -> PyResult<Option<Py<PyAny>>> {
            Ok(match kwargs {
                Some(k) => k.get_item(key)?.filter(|v| !v.is_none()).map(Bound::unbind),
                None => None,
            })
        };
        let json = match get("mode")? {
            Some(mode) => mode
                .bind(py)
                .extract::<String>()
                .map(|m| m == "json")
                .unwrap_or(false),
            None => false,
        };
        let exclude_none = match get("exclude_none")? {
            Some(flag) => flag.bind(py).is_truthy()?,
            None => false,
        };
        let flag = |key: &str| -> PyResult<bool> {
            Ok(match get(key)? {
                Some(value) => value.bind(py).is_truthy()?,
                None => false,
            })
        };
        let set_only = match flag("exclude_unset")? && given.is_recorded() {
            true => Some(given.names()),
            false => None,
        };
        Ok(Self {
            json,
            include: get("include")?,
            exclude: get("exclude")?,
            exclude_none,
            set_only,
            defaults_of: flag("exclude_defaults")?
                .then(|| (cls.clone().unbind(), model.to_string())),
        })
    }

    fn keeps(&self, py: Python<'_>, name: &str, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        if self.exclude_none && value.is_none() {
            return Ok(false);
        }
        if let Some(set) = &self.set_only
            && !set.iter().any(|field| field == name)
        {
            return Ok(false);
        }
        if let Some((cls, model)) = &self.defaults_of {
            // The default the dumped class states for the field: its own
            // (a subclass's copy of the field, a rebuild's), not the
            // native class's.
            if let Some(default) =
                crate::types::model_api::class_default(py, cls.bind(py), model, name)?
                && value.eq(default)?
            {
                return Ok(false);
            }
        }
        if let Some(include) = &self.include
            && !include.bind(py).contains(name)?
        {
            return Ok(false);
        }
        let Some(exclude) = &self.exclude else {
            return Ok(true);
        };
        let exclude = exclude.bind(py);
        match exclude.cast::<PyDict>() {
            // A mapping leaves the whole field out only for `True` or `...`;
            // anything else selects parts of it, and a host object has none.
            Ok(mapping) => Ok(match mapping.get_item(name)? {
                Some(entry) => {
                    !(entry.is(py.Ellipsis()) || entry.is(pyo3::types::PyBool::new(py, true)))
                }
                None => true,
            }),
            Err(_) => Ok(!exclude.contains(name)?),
        }
    }
}

/// A `model_copy(update=...)` applied without validation, as Pydantic v2 does.
///
/// Returns the new document for serde and the fields serde cannot hold as
/// given, which the copy keeps as Python objects.
pub fn copy_update<'py>(
    py: Python<'py>,
    document: Value,
    update: Option<&Bound<'py, PyDict>>,
    host: &[&str],
) -> PyResult<(Value, Given<'py>, Given<'py>)> {
    let mut document = document;
    let mut kept = Vec::new();
    let mut rewritten = Vec::new();
    let Some(update) = update else {
        return Ok((document, kept, rewritten));
    };
    for (key, value) in update.iter() {
        let name: String = key.extract()?;
        if host.contains(&name.as_str()) {
            kept.push((name, value));
            continue;
        }
        match (
            crate::types::pydantic::json_from_py(&value),
            document.as_object_mut(),
        ) {
            (Ok(json), Some(object)) => {
                object.insert(name.clone(), json);
                rewritten.push((name, value));
            }
            _ => kept.push((name, value)),
        }
    }
    let _ = py;
    Ok((document, kept, rewritten))
}

/// What a model's constructor or validator was handed.
#[derive(Clone, Copy)]
pub enum ModelInput<'a, 'py> {
    /// Keywords or a mapping (`None`: a constructor called with none).
    Python(Option<&'a Bound<'py, PyAny>>),
    /// The text of `model_validate_json`.
    Json(&'a str),
}

/// `model_validate_json` of `cls` for an input that is not a `str`: bytes and a
/// bytearray are read as the text they are, anything else (and bytes that are not
/// JSON text) is refused as the reference refuses it (`model/refusal.py`).
pub fn validate_json_object<'py>(
    cls: &Bound<'py, pyo3::types::PyType>,
    native: &Bound<'py, pyo3::types::PyType>,
    data: &Bound<'py, PyAny>,
    context: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = cls.py();
    refusal_module(py)?.call_method1("validate_json_object", (native, cls, data, context))
}

/// What a model class may answer for itself beyond the shared base: the value
/// a constructor was prepared to build (an instance of a Python subclass made
/// from values already validated), the answer for an input the native reading
/// refused, and what a Python subclass of it is.
pub trait ModelHooks<T: pyo3::PyClass> {
    /// A value prepared for the next constructor call on this thread.
    fn prepared() -> Option<T> {
        None
    }

    /// The answer for `input`, which the native reading refused with `err`.
    fn refused(py: Python<'_>, input: ModelInput<'_, '_>, err: PyErr) -> PyResult<Py<T>> {
        let _ = (py, input);
        Err(err)
    }

    /// A check of the mapping `model_validate_json` read, before the shared
    /// reading: what JSON text cannot carry for the model (an object a field
    /// takes only as an instance) is refused here.
    fn check_json(py: Python<'_>, mapping: &Bound<'_, PyAny>) -> PyResult<()> {
        let _ = (py, mapping);
        Ok(())
    }

    /// The JSON dump of `obj` when the model writes it itself (`None`: the
    /// shared dump writes it).
    fn dump_json(
        obj: &Bound<'_, PyAny>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> Option<PyResult<String>> {
        let _ = (obj, kwargs);
        None
    }

    /// The value a constructor called with `kwargs` builds, where the model
    /// can build it without a document of its input; `None` leaves it to the
    /// shared reading.
    fn build(py: Python<'_>, kwargs: &Bound<'_, PyDict>) -> Option<PyResult<T>> {
        let _ = (py, kwargs);
        None
    }

    /// The value a `model_copy` with `update` (fields the model declares,
    /// none of them a host field) makes of `this`, where the model can write
    /// the update over its value without serialising the rest of it; `None`
    /// leaves it to the shared copy.
    fn copy_with(this: &T, update: &Bound<'_, PyDict>) -> Option<PyResult<T>> {
        let _ = (this, update);
        None
    }

    /// A Python subclass of the model was created: the fields it declares
    /// are validated, held, dumped, described and compared with the native
    /// ones (`model/subclass.py`).
    fn init_subclass(
        cls: &Bound<'_, pyo3::types::PyType>,
        model: &str,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let _ = kwargs;
        let native = cls.py().get_type::<T>();
        subclass_module(cls.py())?.call_method1("install", (cls, native))?;
        crate::types::model_api::inherit(cls, model)
    }
}

/// A Python subclass of the native `ConstantGroup` was created: a
/// `model_post_init` it defines is called after each constructor, as
/// Pydantic calls it (`model/subclass.py`, `install_group`).
pub(crate) fn install_group_subclass(
    cls: &Bound<'_, pyo3::types::PyType>,
    native: &Bound<'_, pyo3::types::PyType>,
) -> PyResult<()> {
    subclass_module(cls.py())?.call_method1("install_group", (cls, native))?;
    Ok(())
}

const SUBCLASS_SOURCE: &str = include_str!("model/subclass.py");

static SUBCLASS_MODULE: pyo3::sync::PyOnceLock<Py<pyo3::types::PyModule>> =
    pyo3::sync::PyOnceLock::new();

fn subclass_module(py: Python<'_>) -> PyResult<Bound<'_, pyo3::types::PyModule>> {
    let module = SUBCLASS_MODULE.get_or_try_init(py, || -> PyResult<_> {
        let source = std::ffi::CString::new(SUBCLASS_SOURCE)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
        let module = pyo3::types::PyModule::from_code(
            py,
            &source,
            c"<protocore._rs: model subclass>",
            c"protocore._rs_model_subclass",
        )?;
        module.delattr("__file__")?;
        Ok(module.unbind())
    })?;
    Ok(module.bind(py).clone())
}

/// The check a field validator of the pin that reads a field's text after
/// its type makes (`ToolResultImage.mime_type`, the caps of
/// `ToolUseBlock.arguments_json`, `ToolCallRecord.arguments_json`,
/// `AgentEnvelope.payload`, `SubagentTask.task_prompt`), the crate's own: the
/// value when it passes, the validator's `ValueError` when it does not. The
/// refusal's mirror calls it where the pin's validator runs.
#[pyfunction]
fn field_check<'py>(
    model: &str,
    field: &str,
    value: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    use protocore::contracts::types::{blocks, records};
    let text: String = value.extract()?;
    let checked = match (model, field) {
        ("ToolResultImage", "mime_type") => blocks::check_image_media_type(&text),
        ("ToolUseBlock", "arguments_json") => blocks::cap_tool_call_arguments(&text),
        ("ToolCallRecord", "arguments_json") => records::cap_record_arguments(&text),
        ("AgentEnvelope", "payload") => records::cap_envelope_payload(&text),
        ("SubagentTask", "task_prompt") => records::cap_delegate_task(&text),
        _ => {
            return Err(pyo3::exceptions::PyKeyError::new_err(format!(
                "no native check of {model}.{field}"
            )));
        }
    };
    checked.map_err(pyo3::exceptions::PyValueError::new_err)?;
    Ok(value.clone())
}

const REFUSAL_SOURCE: &str = include_str!("model/refusal.py");

static REFUSAL_MODULE: pyo3::sync::PyOnceLock<Py<pyo3::types::PyModule>> =
    pyo3::sync::PyOnceLock::new();

/// The module that words a refusal as the pin does (`model/refusal.py`),
/// given the catalog's `extra` and before-validated fields of every model.
pub(crate) fn refusal_module(py: Python<'_>) -> PyResult<Bound<'_, pyo3::types::PyModule>> {
    let module = REFUSAL_MODULE.get_or_try_init(py, || -> PyResult<_> {
        let source = std::ffi::CString::new(REFUSAL_SOURCE)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
        let module = pyo3::types::PyModule::from_code(
            py,
            &source,
            c"<protocore._rs: model refusal>",
            c"protocore._rs_model_refusal",
        )?;
        module.delattr("__file__")?;
        let catalog = PyDict::new(py);
        for spec in crate::types::model_catalog::MODELS.iter() {
            let before = pyo3::types::PyTuple::new(py, spec.before)?;
            let after = pyo3::types::PyTuple::new(py, spec.after)?;
            catalog.set_item(
                (spec.module, spec.name),
                (spec.extra, before, spec.checked, after),
            )?;
        }
        module.setattr(
            "native_field_check",
            wrap_pyfunction!(field_check, &module)?,
        )?;
        module.call_method1("install", (catalog,))?;
        Ok(module.unbind())
    })?;
    Ok(module.bind(py).clone())
}

/// Whether `err` is the refusal of an input that is not a mapping at all:
/// one `model_type` line about the whole input, which is the whole of what
/// Pydantic says too, and which names the class the caller asked for.
fn refused_as_a_whole(py: Python<'_>, err: &PyErr) -> bool {
    let Ok(lines) = err.value(py).call_method0("errors") else {
        return false;
    };
    let Ok(lines) = lines.cast_into::<pyo3::types::PyList>() else {
        return false;
    };
    lines.len() == 1
        && lines.get_item(0).is_ok_and(|line| {
            line.get_item("type")
                .and_then(|kind| kind.extract::<String>())
                .is_ok_and(|kind| kind == "model_type")
                && line
                    .get_item("loc")
                    .and_then(|loc| loc.len())
                    .is_ok_and(|len| len == 0)
        })
}

/// The refusal of `input` as the pin words it, for a `ValidationError`
/// `err` the native reading of the model class `native` raised when called
/// as `called` (the class itself or a Python subclass, which the error names).
///
/// Serde stops at the first thing wrong and says it in its own words; the
/// pin's `ValidationError` has a line per field. So the input is read again,
/// by the Pydantic mirror of the class (`model/refusal.py`), and its error is
/// the answer. This runs only once the native reading has refused, so a valid
/// input never pays for it. Reading again gives the answer the first reading
/// would have: the input is the caller's mapping (or text), which neither
/// reading changes - the native one copies what it reads into its document,
/// the mirror validates into a new instance - so both read the same values.
/// An error that is not a `ValidationError`, a refusal of the input as a
/// whole, and an input the mirror takes (what the class's own checks refuse,
/// which the mirror does not run) keep the native error.
pub fn reworded_refusal(
    py: Python<'_>,
    native: &Bound<'_, pyo3::types::PyType>,
    called: &Bound<'_, pyo3::types::PyType>,
    input: ModelInput<'_, '_>,
    err: PyErr,
) -> PyErr {
    let reworded = (|| -> PyResult<Option<PyErr>> {
        let kind = py.import("pydantic_core")?.getattr("ValidationError")?;
        if !err.value(py).is_instance(&kind)? || refused_as_a_whole(py, &err) {
            return Ok(None);
        }
        let title = called.getattr("__name__")?;
        let (given, mode) = match input {
            ModelInput::Python(None) => (PyDict::new(py).into_any(), "python"),
            ModelInput::Python(Some(given)) => (given.clone(), "python"),
            ModelInput::Json(text) => (pyo3::types::PyString::new(py, text).into_any(), "json"),
        };
        let found = refusal_module(py)?
            .call_method1("refuse", (native, given, mode, title, err.value(py)))?;
        Ok((!found.is_none()).then(|| PyErr::from_value(found)))
    })();
    match reworded {
        Ok(Some(found)) => found,
        _ => err,
    }
}

/// The hooks of a model that has none of its own.
pub struct NoHooks;

impl<T: pyo3::PyClass> ModelHooks<T> for NoHooks {}

#[macro_export]
macro_rules! frozen_py_model {
    ($pystruct:ident, $pyname:literal, $module:literal, $ty:ty) => {
        $crate::frozen_py_model!($pystruct, $pyname, $module, $ty, interned = []);
    };
    (
        $pystruct:ident, $pyname:literal, $module:literal, $ty:ty,
        interned = [$(($field:literal, $enum_module:literal, $enum_class:literal)),* $(,)?] $(,)?
    ) => {
        $crate::frozen_py_model!(@model $pystruct, $pyname, $module, $ty,
            [$(($field, $enum_module, $enum_class)),*], [], (), [], {}, {}, [], [], [], [], root);
    };
    (
        $pystruct:ident, $pyname:literal, $module:literal, $ty:ty,
        interned = [$(($field:literal, $enum_module:literal, $enum_class:literal)),* $(,)?],
        host = [$($host:literal),* $(,)?]
        $(, validate = $validate:path)?
        $(, hooks = $hooks:ty)?
        $(, load = $load:path)?
        $(, mutable = $mutable:literal)?
        $(, mirror = [$($mirror:literal),* $(,)?])?
        $(, private = [$(($private:literal, $factory:expr)),* $(,)?])?
        $(, frozen_json = [$($frozen:literal),* $(,)?])?
        $(, serialized = [$($serialized:literal),* $(,)?])?
        $(, extends = $parent:ident)? $(,)?
    ) => {
        $crate::frozen_py_model!(@model $pystruct, $pyname, $module, $ty,
            [$(($field, $enum_module, $enum_class)),*], [$($host),*], ($($validate)?),
            [$($hooks)?], {$($load)?}, {$($mutable)?}, [$($($mirror),*)?], [$($(($private, $factory)),*)?], [$($($frozen),*)?], [$($($serialized),*)?], $(extends $parent)? root);
    };

    // ---- the struct: a root class, or a subclass of another model ----------
    (@struct $pystruct:ident, $pyname:literal, $module:literal, $ty:ty, root) => {
        #[pyclass(frozen, subclass, dict, weakref, name = $pyname, module = $module)]
        #[derive(Clone)]
        struct $pystruct {
            inner: std::sync::Arc<$ty>,
            given: $crate::types::pydantic::GivenFields,
            host: $crate::types::model::HostFields,
            /// Built from no input at all: every field holds its default.
            pristine: bool,
            /// The fields a caller assigned to (a mutable model).
            assigned: $crate::types::model::Assigned,
            /// The private attributes (`private = [...]`).
            private: $crate::types::model::Private,
        }

        impl $pystruct {
            fn initializer(mut self, py: Python<'_>) -> PyResult<pyo3::PyClassInitializer<Self>> {
                self.make_private(py)?;
                Ok(pyo3::PyClassInitializer::from(self))
            }
        }
    };
    (@struct $pystruct:ident, $pyname:literal, $module:literal, $ty:ty, extends $parent:ident root) => {
        #[pyclass(frozen, subclass, extends = $parent, name = $pyname, module = $module)]
        #[derive(Clone)]
        struct $pystruct {
            inner: std::sync::Arc<$ty>,
            given: $crate::types::pydantic::GivenFields,
            host: $crate::types::model::HostFields,
            /// Built from no input at all: every field holds its default.
            pristine: bool,
            /// The fields a caller assigned to (a mutable model).
            assigned: $crate::types::model::Assigned,
            /// The private attributes (`private = [...]`).
            private: $crate::types::model::Private,
        }

        impl $pystruct {
            /// The parent part holds the parent's fields, read from this
            /// value's document without the parent's own checks (they ran on
            /// this input as this model's, or this is a copy).
            fn initializer(mut self, py: Python<'_>) -> PyResult<pyo3::PyClassInitializer<Self>> {
                self.make_private(py)?;
                let document = $crate::types::pydantic::dump_value(&*self.inner)?;
                let parent = $parent::from_parts(py, document, self.host.clone(), self.given.clone())?;
                Ok(pyo3::PyClassInitializer::from(parent).add_subclass(self))
            }
        }
    };

    // ---- what the collector sees ---------------------------------------------
    // A model with neither host fields nor private attributes holds no
    // Python object outside its `__dict__` (which PyO3 visits): it gets no
    // traversal of its own, which keeps a full collection over a long
    // history of messages as cheap as it was.
    (@gc $pystruct:ident, [], []) => {};
    (@gc $pystruct:ident, [$($host:literal),*], [$($private:tt),*]) => {
        /// What the collector sees beside the `__dict__`: the host objects
        /// of fields the Rust value does not hold and the private
        /// attributes, while this instance is their only holder (`crate::gc`).
        /// Frozen: a cycle is broken by its other members' clear.
        #[pymethods]
        impl $pystruct {
            fn __traverse__(
                &self,
                visit: pyo3::PyVisit<'_>,
            ) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| {
                    $crate::gc::Trace::trace(&self.host, &visit)?;
                    $crate::gc::Trace::trace(&self.private, &visit)
                })
            }
        }
    };

    (@hooks) => { $crate::types::model::NoHooks };
    (@hooks $hooks:ty) => { $hooks };

    (@mutable {}) => { false };
    (@mutable {$mutable:literal}) => { $mutable };

    (@load {}, $document:expr) => { $crate::types::pydantic::load_value($document) };
    (@load {$load:path}, $document:expr) => { $load($document) };

    (@checks $ty:ty, ()) => { None::<fn(&$ty) -> Result<(), String>> };
    (@checks $ty:ty, ($validate:path)) => { Some::<fn(&$ty) -> Result<(), String>>($validate) };

    // ---- the model -----------------------------------------------------------
    (
        @model $pystruct:ident, $pyname:literal, $module:literal, $ty:ty,
        [$(($field:literal, $enum_module:literal, $enum_class:literal)),*],
        [$($host:literal),*], $checks:tt, [$($hooks:ty)?], $load:tt, $mutable:tt, [$($mirror:literal),*], [$(($private:literal, $factory:expr)),*], [$($frozen:literal),*], [$($serialized:literal),*], $($base:tt)+
    ) => {
        $crate::frozen_py_model!(@struct $pystruct, $pyname, $module, $ty, $($base)+);

        $crate::frozen_py_model!(@gc $pystruct, [$($host),*], [$(($private, $factory)),*]);

        impl $pystruct {
            /// Fields serde does not hold.
            const HOST: &'static [&'static str] = &[$($host),*];

            /// Fields take assignment, and the instance is not hashable, as a
            /// Pydantic model without `frozen=True`.
            const MUTABLE: bool = $crate::frozen_py_model!(@mutable $mutable);

            /// Fields held both ways (see `split_host_mirrored`).
            const MIRROR: &'static [&'static str] = &[$($mirror),*];

            /// The private attributes, each with the function that makes its
            /// default for a new instance.
            const PRIVATE: &'static [$crate::types::model::PrivateDefault] = &[$(($private, $factory)),*];

            /// Fields whose value in the instance is made immutable
            /// (`freeze_json`), as the pin's validators do.
            const FROZEN_JSON: &'static [&'static str] = &[$($frozen),*];

            /// Fields with a serialiser of their own: a dump with
            /// `exclude_defaults` never leaves one out, at any depth.
            const SERIALIZED: &'static [&'static str] = &[$($serialized),*];

            /// Run `f` with this class's checks (see `model_input::ClassChecks`).
            fn with_checks<R>(f: impl FnOnce(&$crate::types::model_input::ClassChecks) -> R) -> R {
                thread_local! {
                    static CHECKS: $crate::types::model_input::ClassChecks = const { $crate::types::model_input::ClassChecks::new() };
                }
                CHECKS.with(f)
            }

            /// Make the private attributes of a new instance, unless it
            /// brings its own (a copy).
            fn make_private(&mut self, py: Python<'_>) -> PyResult<()> {
                if Self::PRIVATE.is_empty() || self.private.is_set() {
                    return Ok(());
                }
                let made = pyo3::types::PyDict::new(py);
                for (name, factory) in Self::PRIVATE {
                    made.set_item(*name, factory(py)?)?;
                }
                self.private.set(&made);
                Ok(())
            }

            /// The value this instance stands for now. The objects its
            /// fields have handed to Python are what it holds, as a Pydantic
            /// model's `__dict__` is: a container changed in place, or a
            /// nested model whose own container was, is read back from
            /// there, and so is every field of a mutable model (an
            /// assignment). Read back without the model's checks, as
            /// Pydantic does not re-check either. Nothing handed out that
            /// can change: the Rust value itself.
            fn current(slf: &Bound<'_, Self>) -> PyResult<Self> {
                let this = slf.get();
                let py = slf.py();
                let dict = $crate::types::model::instance_dict(slf.as_any())?;
                if dict.is_empty() {
                    return Ok(this.clone());
                }
                let mut overlay = Vec::new();
                let layout = Self::own_layout(py);
                for (name, key) in layout.names.iter().zip(&layout.keys) {
                    let Some(value) = dict.get_item(key.bind(py))? else { continue };
                    if Self::MUTABLE || $crate::types::model::may_have_changed(&value, 0)? {
                        overlay.push((*name, value));
                    }
                }
                if overlay.is_empty() {
                    return Ok(this.clone());
                }
                // What the Rust value holds for those fields, without
                // serialising the rest of it; a field it leaves out reads as
                // absent.
                let wanted: Vec<&str> = overlay.iter().map(|(name, _)| *name).filter(|n| !Self::HOST.contains(n)).collect();
                let held = $crate::types::model_fields::picked_fields(&*this.inner, &wanted);
                let mut host = Vec::new();
                let mut replaced = Vec::new();
                let mut finite_again = Vec::new();
                for (name, value) in overlay {
                    if Self::HOST.contains(&name) {
                        host.push((name.to_string(), value));
                        continue;
                    }
                    // A `datetime` object a `datetime` field holds is kept as
                    // the object; the document carries its text.
                    if Self::stamp_fields(py).contains(&name) && value.is_instance_of::<pyo3::types::PyDateTime>() {
                        host.push((name.to_string(), value.clone()));
                    }
                    // A float field holding `inf`, `-inf` or `nan`: the
                    // document carries the nearest finite number and the
                    // instance keeps the object (see `model_non_finite`).
                    else if let Some(stand_in) = $crate::types::model_non_finite::stand_in(&value)? {
                        let before = held.as_ref().and_then(|all| all.iter().find(|(n, _)| n == name).map(|(_, v)| v));
                        if before != Some(&serde_json::Value::from(stand_in)) {
                            replaced.push((name, serde_json::Value::from(stand_in)));
                        }
                        host.push((name.to_string(), value));
                        continue;
                    }
                    // A container with one inside: the document carries a
                    // finite stand-in, the instance keeps the object.
                    let value = match $crate::types::model_non_finite::contained_stand_in(py, $pyname, name, &value)? {
                        Some(stood_in) => {
                            host.push((name.to_string(), value));
                            stood_in
                        }
                        None => {
                            finite_again.push(name);
                            value
                        }
                    };
                    // A mirrored `dict[str, Any]` takes any object, as on
                    // construction: the Rust value gets what of it is data.
                    let read = match $crate::types::pydantic::py_to_value(&value) {
                        Ok(read) => read,
                        Err(err) => match (Self::MIRROR.contains(&name), value.cast::<pyo3::types::PyDict>()) {
                            (true, Ok(mapping)) => serde_json::Value::Object($crate::types::pydantic::lenient_map(mapping)?),
                            _ => return Err(err),
                        },
                    };
                    let before = held.as_ref().and_then(|all| all.iter().find(|(n, _)| n == name).map(|(_, v)| v));
                    if !before.is_some_and(|before| $crate::types::model::same_in_order(before, &read)) {
                        replaced.push((name, read));
                    }
                }
                let changed = !replaced.is_empty();
                let mut document = match changed {
                    true => $crate::types::pydantic::dump_value(&*this.inner)?,
                    false => serde_json::Value::Null,
                };
                if let Some(object) = document.as_object_mut() {
                    for (name, read) in replaced {
                        object.insert(name.to_string(), read);
                    }
                }
                let kept = this.host.without(py, &finite_again);
                let host = match host.is_empty() {
                    true => kept,
                    false => kept.with(py, host),
                };
                if !changed {
                    let mut same = this.clone();
                    same.host = host;
                    return Ok(same);
                }
                let mut read = Self::from_document(py, document, host, this.given.clone(), false)?;
                read.assigned = this.assigned.clone();
                Ok(read)
            }

            /// Read a document as this model: the types by serde, then the
            /// model's own checks unless `checked` is false (`model_copy`).
            fn from_document(
                py: Python<'_>,
                document: serde_json::Value,
                host: $crate::types::model::HostFields,
                given: $crate::types::pydantic::GivenFields,
                checked: bool,
            ) -> PyResult<Self> {
                // A `datetime` object a field holds is read as itself, not as
                // the text the document states it as.
                // The checks too: a check that reads the value's own document
                // again meets the same text.
                let exact = $crate::types::model_datetime::exact_values(py, Self::stamp_fields(py), &host)?;
                let inner: $ty = protocore::contracts::types::timestamp::with_python_values(exact, || -> PyResult<$ty> {
                    let inner: $ty = $crate::frozen_py_model!(@load $load, document)
                        .map_err(|e| $crate::types::pydantic::pydantic_validation_error(py, $pyname, &e))?;
                    if checked && let Some(check) = $crate::frozen_py_model!(@checks $ty, $checks) {
                        check(&inner).map_err(|e| $crate::types::pydantic::pydantic_validation_error(py, $pyname, &e))?;
                    }
                    Ok(inner)
                })?;
                Ok(Self { inner: std::sync::Arc::new(inner), given, host, pristine: false, assigned: Default::default(), private: Default::default() })
            }

            /// A Python instance holding `inner`, a value the crate built
            /// (nobody supplied its fields).
            #[allow(dead_code)]
            pub(crate) fn wrap(py: Python<'_>, inner: $ty) -> PyResult<Py<Self>> {
                Self::instantiate(
                    py,
                    Self {
                        inner: std::sync::Arc::new(inner),
                        given: $crate::types::pydantic::GivenFields::unrecorded(),
                        host: $crate::types::model::HostFields::default(),
                        pristine: false,
                        assigned: Default::default(),
                        private: Default::default(),
                    },
                )
            }

            /// A Python instance holding `inner`, a value native code built
            /// out of the objects in `kwargs` - the keywords a constructor
            /// call would be given - without reading those objects again.
            /// The mirrored fields read back the caller's objects, as the
            /// constructor leaves them; `given` is the record of what the
            /// keywords supplied. The model's own checks run on `inner`
            /// unless `checked` is false. The caller answers for `inner`
            /// being what the constructor would read from `kwargs`, and for
            /// `given` being the keywords' record.
            #[allow(dead_code)]
            pub(crate) fn from_native(
                py: Python<'_>,
                inner: std::sync::Arc<$ty>,
                kwargs: &Bound<'_, pyo3::types::PyDict>,
                given: $crate::types::pydantic::GivenFields,
                checked: bool,
            ) -> PyResult<Py<Self>> {
                if checked && let Some(check) = $crate::frozen_py_model!(@checks $ty, $checks) {
                    check(&inner).map_err(|e| $crate::types::pydantic::pydantic_validation_error(py, $pyname, &e))?;
                }
                let host = $crate::types::model::HostFields::default()
                    .with(py, $crate::types::model::mirrored_fields($pyname, Self::MIRROR, kwargs)?);
                Self::instantiate(
                    py,
                    Self { inner, given, host, pristine: false, assigned: Default::default(), private: Default::default() },
                )
            }

            /// The record an instance of this class itself keeps of what its
            /// caller supplied - shared, not copied - when that record is
            /// all a reader of the instance's record gets: nothing was
            /// assigned to it or deleted from it since, and it holds no
            /// object beside its mirrored fields'. `None` otherwise, and
            /// for any other object: the reader then asks the object.
            #[allow(dead_code)]
            pub(crate) fn own_given(obj: &Bound<'_, PyAny>) -> Option<$crate::types::pydantic::GivenFields> {
                static PLAIN: pyo3::sync::PyOnceLock<bool> = pyo3::sync::PyOnceLock::new();
                let own = obj.cast_exact::<Self>().ok()?;
                if !*PLAIN.get_or_init(obj.py(), || $crate::types::model_meta::excluded_fields($pyname).is_empty()) {
                    return None;
                }
                let this = own.get();
                if !this.host.holds_only(Self::MIRROR) || !this.assigned.is_untouched() {
                    return None;
                }
                Some(this.given.clone())
            }

            /// The value an instance of this class itself holds, when that
            /// value is all its dump would say: nothing was assigned to it
            /// or deleted from it, and it holds no object beside its
            /// mirrored fields'. `None` otherwise, and for any other object
            /// (a subclass's instance included): the reader then dumps it.
            #[allow(dead_code)]
            pub(crate) fn plain_inner(obj: &Bound<'_, PyAny>) -> Option<std::sync::Arc<$ty>> {
                static PLAIN: pyo3::sync::PyOnceLock<bool> = pyo3::sync::PyOnceLock::new();
                let own = obj.cast_exact::<Self>().ok()?;
                if !*PLAIN.get_or_init(obj.py(), || {
                    $crate::types::model_meta::excluded_fields($pyname).is_empty()
                        && Self::MIRROR.is_empty()
                }) {
                    return None;
                }
                let this = own.get();
                if !this.host.holds_only(Self::MIRROR) || !this.assigned.is_untouched() {
                    return None;
                }
                Some(this.inner.clone())
            }

            /// This model built from parts, unchecked: for a subclass that
            /// builds its parent part.
            #[allow(dead_code)]
            pub(crate) fn from_parts(
                py: Python<'_>,
                document: serde_json::Value,
                host: $crate::types::model::HostFields,
                given: $crate::types::pydantic::GivenFields,
            ) -> PyResult<Self> {
                let mut document = document;
                let declared = $crate::types::model_meta::declared($pyname);
                if let Some(object) = document.as_object_mut() {
                    object.retain(|key, _| declared.iter().any(|(name, _, _)| name == key));
                }
                Self::from_document(py, document, host, given, false)
            }

            /// Every declared field as a Python reader gets it.
            fn field_values(&self, py: Python<'_>) -> PyResult<Vec<(&'static str, Py<PyAny>)>> {
                let mut values = if self.pristine && self.host.names().is_empty() {
                    $crate::types::model_fields::pristine_values(py, $pyname, || self.read_values(py))?
                } else {
                    self.read_values(py)?
                };
                // A field the instance deleted is not read back into it.
                if Self::MUTABLE && self.assigned.has_deleted() {
                    let deleted = self.assigned.deleted();
                    values.retain(|(name, _)| !deleted.iter().any(|gone| gone == name));
                }
                Ok(values)
            }

            /// Every declared field read off the Rust value.
            fn read_values(&self, py: Python<'_>) -> PyResult<Vec<(&'static str, Py<PyAny>)>> {
                self.read_values_as(py, true)
            }

            /// The same, with the fields of `frozen_json` frozen or, for
            /// `model_construct` (which validates nothing and so freezes
            /// nothing), as the Rust value holds them.
            fn read_values_as(&self, py: Python<'_>, freeze: bool) -> PyResult<Vec<(&'static str, Py<PyAny>)>> {
                let values = $crate::types::model::field_values(py, $pyname, &*self.inner, &self.host, |name, raw| {
                    // A field the reference types as an enumeration reads
                    // back as that enumeration's interned member, not as the
                    // text it serialises to: a caller comparing with `is`
                    // against a member would otherwise never match.
                    let _ = (name, raw);
                    if let Some(read) = $crate::types::model_datetime::field_read(py, Self::stamp_fields(py), name, raw, &self.given) {
                        return Some(read);
                    }
                    if let Some(read) = $crate::types::model_meta::text_default_read(py, $pyname, Self::text_defaults(py), name, raw, &self.given) {
                        return Some(read);
                    }
                    if freeze && Self::FROZEN_JSON.contains(&name) {
                        return Some($crate::types::model::freeze_json(py, raw.clone()).map(|frozen| frozen.unbind()));
                    }
                    $(
                        if name == $field && let Ok(member) = raw.extract::<String>() {
                            return Some($crate::types::pydantic::facade_member(py, $enum_module, $enum_class, &member));
                        }
                    )*
                    None
                })?;
                $crate::types::model_fields::nest_records(py, $pyname, &values, &self.given, &self.host)?;
                Ok(values)
            }

            /// A new instance with its fields already in its dictionary.
            /// Its fields are written on the first read (`read_field`).
            fn instantiate(py: Python<'_>, value: Self) -> PyResult<Py<Self>> {
                Self::register_native_read(py);
                Py::new(py, value.initializer(py)?)
            }

            /// This model's field layout, found once.
            fn own_layout(py: Python<'_>) -> &'static $crate::types::model_fields::Layout {
                static LAYOUT: pyo3::sync::PyOnceLock<&'static $crate::types::model_fields::Layout> = pyo3::sync::PyOnceLock::new();
                LAYOUT.get_or_init(py, || $crate::types::model_fields::layout(py, $pyname))
            }

            /// The `Literal` fields whose default is text that is not a name, found once.
            fn text_defaults(py: Python<'_>) -> &'static [&'static str] {
                static FOUND: pyo3::sync::PyOnceLock<&'static [&'static str]> = pyo3::sync::PyOnceLock::new();
                FOUND.get_or_init(py, || $crate::types::model_meta::text_default_fields(py, $pyname))
            }

            /// The fields declared `datetime` (or `datetime | None`), found once.
            fn stamp_fields(py: Python<'_>) -> &'static [&'static str] {
                static FOUND: pyo3::sync::PyOnceLock<&'static [&'static str]> = pyo3::sync::PyOnceLock::new();
                FOUND.get_or_init(py, || $crate::types::model_datetime::stamp_fields(py, $pyname))
            }

            /// The mirrored fields declared as a `dict[str, Any]`, found once.
            fn mapping_mirrors(py: Python<'_>) -> &'static [&'static str] {
                static FOUND: pyo3::sync::PyOnceLock<Vec<&'static str>> = pyo3::sync::PyOnceLock::new();
                FOUND.get_or_init(py, || $crate::types::model::mapping_mirrors($pyname, Self::MIRROR))
            }

            /// Let a reader of nested values take an instance's document off
            /// its Rust value ([`native_read`](crate::types::model::native_read)).
            fn register_native_read(py: Python<'_>) {
                thread_local! {
                    static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
                }
                if !DONE.with(|done| done.replace(true)) {
                    $crate::types::model::register_native_read(
                        py.get_type::<Self>().as_ptr() as usize,
                        Self::native_document,
                    );
                }
            }

            /// The document of an instance of this class itself, and its
            /// record, as its JSON dump would give them: the Rust value's
            /// serialisation. A model holding host objects, or leaving fields
            /// out of its dump, is read through its dump instead.
            fn native_document(
                obj: &Bound<'_, PyAny>,
                part: $crate::types::model::NativePart,
            ) -> Option<PyResult<serde_json::Value>> {
                static PLAIN: pyo3::sync::PyOnceLock<bool> = pyo3::sync::PyOnceLock::new();
                let own = obj.cast_exact::<Self>().ok()?;
                let py = obj.py();
                if part == $crate::types::model::NativePart::Under {
                    if let Some((parent, path)) = $crate::types::pydantic::take_under() {
                        own.get().given.redirect_under(&parent, path);
                    }
                    return Some(Ok(serde_json::Value::Null));
                }
                if !*PLAIN.get_or_init(py, || $crate::types::model_meta::excluded_fields($pyname).is_empty()) {
                    return None;
                }
                let this = own.get();
                if !this.host.without(py, Self::MIRROR).names().is_empty() || this.assigned.has_deleted() {
                    return None;
                }
                if part == $crate::types::model::NativePart::Record {
                    let assigned = this.assigned.names();
                    let Some(record) = this.given.record_value() else {
                        return Some(Ok(serde_json::Value::Null));
                    };
                    if assigned.is_empty() {
                        return Some(Ok(record.clone()));
                    }
                    let mut record = record.clone();
                    if let Some(map) = record.as_object_mut() {
                        for name in assigned {
                            map.entry(name).or_insert(serde_json::Value::Bool(true));
                        }
                    }
                    return Some(Ok(record));
                }
                let value = match Self::current(own) {
                    Ok(value) => value,
                    Err(err) => return Some(Err(err)),
                };
                if !value.host.without(py, Self::MIRROR).names().is_empty() {
                    return None;
                }
                Some($crate::types::pydantic::dump_value(&*value.inner))
            }

            /// A new instance of `cls` - this class or a Python subclass of
            /// it - holding `value`. A subclass instance is made by this
            /// class's own constructor, handed the value to build, so neither
            /// the subclass's constructor nor its fields' validation runs (a
            /// copy is not validated again).
            fn instantiate_as(cls: &Bound<'_, pyo3::types::PyType>, value: Self) -> PyResult<Py<Self>> {
                let py = cls.py();
                let native = py.get_type::<Self>();
                if cls.is(&native) {
                    return Self::instantiate(py, value);
                }
                $crate::types::model::prepare_instance::<Self>(value);
                let made = native.getattr(pyo3::intern!(py, "__new__"))?.call1((cls,));
                let _ = $crate::types::model::take_prepared_instance::<Self>();
                Ok(made?.cast_into::<Self>()?.unbind())
            }

            /// The instance dictionary with every field in it.
            fn materialized<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
                let py = slf.py();
                let exact = slf.get_type().is(&py.get_type::<Self>());
                $crate::types::model::materialized($pyname, slf.as_any(), exact, || slf.get().field_values(py))
            }

            /// A copy of `slf` of its own class, its dictionary copied one
            /// level deep, or wholly when `deep` (as Pydantic's `__copy__`
            /// and `__deepcopy__`), then `update` written over it.
            fn copied(
                slf: &Bound<'_, Self>,
                deep: bool,
                memo: Option<Bound<'_, PyAny>>,
                update: Option<&Bound<'_, pyo3::types::PyDict>>,
            ) -> PyResult<Py<Self>> {
                type Hooks = $crate::frozen_py_model!(@hooks $($hooks)?);
                let py = slf.py();
                let source = Self::materialized(slf)?;
                let deep_memo = memo.clone();
                let values = match deep {
                    true => $crate::types::model::deep_copied(&source, memo)?,
                    false => source.copy()?,
                };
                // The copy shares the Rust value: what this instance has
                // changed in place is in the copied dictionary, where the
                // copy reads it back from as this instance does.
                let this = slf.get();
                // The Rust value takes the declared fields an update names;
                // the fields a Python subclass declares live in the dictionary.
                let layout = Self::own_layout(py);
                let declared_update = match update {
                    Some(update) if !update.is_empty() => {
                        let declared = |key: &Bound<'_, PyAny>| {
                            key.cast::<pyo3::types::PyString>().ok().and_then(|k| k.to_str().ok()).is_some_and(|k| layout.declares(k))
                        };
                        if update.keys().iter().all(|key| declared(&key)) {
                            Some(update.clone())
                        } else {
                            let own = pyo3::types::PyDict::new(py);
                            for (key, value) in update.iter() {
                                if declared(&key) {
                                    own.set_item(key, value)?;
                                }
                            }
                            (!own.is_empty()).then_some(own)
                        }
                    }
                    _ => None,
                };
                let quick = match &declared_update {
                    Some(updated) if Self::HOST.is_empty() || !updated.keys().iter().any(|k| k.extract::<String>().is_ok_and(|k| Self::HOST.contains(&k.as_str()))) => {
                        <Hooks as $crate::types::model::ModelHooks<Self>>::copy_with(this, updated).transpose()?
                    }
                    _ => None,
                };
                let mut copy = match (&declared_update, quick) {
                    (Some(updated), Some(mut quick)) => {
                        quick.given = this.given.with(update)?;
                        quick.assigned = this.assigned.clone();
                        quick.host = $crate::types::model_datetime::host_after_update(py, Self::stamp_fields(py), &quick.host, updated)?;
                        quick
                    }
                    (None, Some(mut quick)) => {
                        quick.given = this.given.with(update)?;
                        quick.assigned = this.assigned.clone();
                        quick
                    }
                    (None, None) => Self { inner: this.inner.clone(), given: this.given.with(update)?, host: this.host.clone(), pristine: false, assigned: this.assigned.clone(), private: this.private.clone() },
                    (Some(updated), None) => {
                        let given = this.given.with(update)?;
                        let document = $crate::types::pydantic::dump_value(&*this.inner)?;
                        let (document, mut kept, rewritten) =
                            $crate::types::model::copy_update(py, document, Some(updated), Self::HOST)?;
                        let held = $crate::types::model_datetime::host_after_update(py, Self::stamp_fields(py), &this.host, updated)?;
                        let copy = match Self::from_document(py, document, held.clone(), given.clone(), false) {
                            Ok(copy) => copy,
                            // A value of the wrong type for its field: the Rust value
                            // keeps the previous one, Python reads the value given.
                            Err(_) => {
                                kept.extend(rewritten);
                                Self { inner: this.inner.clone(), given, host: held, pristine: false, assigned: this.assigned.clone(), private: this.private.clone() }
                            }
                        };
                        let host = copy.host.with(py, kept);
                        Self { host, assigned: this.assigned.clone(), ..copy }
                    }
                };
                $crate::types::model::apply_update($pyname, &values, update)?;
                // A field the update names is there again.
                if let Some(update) = update {
                    for key in update.keys() {
                        if let Ok(name) = key.extract::<String>() {
                            copy.assigned.undelete(&name);
                        }
                    }
                }
                if !Self::PRIVATE.is_empty() {
                    copy.private = $crate::types::model::Private::default();
                    if let Some(held) = this.private.copied(py, deep, deep_memo)? {
                        copy.private.set(&held);
                    }
                }
                let made = Self::instantiate_as(&slf.get_type(), copy)?;
                $crate::types::model::replace_dict(made.bind(py).as_any(), &values)?;
                Ok(made)
            }

            /// The Python objects this instance holds for its host fields,
            /// and for fields a `model_copy` set to a value serde could not
            /// hold.
            #[allow(dead_code)]
            pub(crate) fn host_fields(&self) -> &$crate::types::model::HostFields {
                &self.host
            }
        }

        #[pymethods]
        impl $pystruct {
            #[new]
            #[classmethod]
            #[pyo3(signature = (*args, **kwargs))]
            fn new(
                cls: &Bound<'_, pyo3::types::PyType>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, pyo3::types::PyDict>>,
            ) -> PyResult<pyo3::PyClassInitializer<Self>> {
                type Hooks = $crate::frozen_py_model!(@hooks $($hooks)?);
                let py = cls.py();
                Self::register_native_read(py);
                if let Some(prepared) = $crate::types::model::take_prepared_instance::<Self>() {
                    return prepared.initializer(py);
                }
                if !args.is_empty() {
                    return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                        "BaseModel.__init__() takes 1 positional argument but {} were given",
                        args.len() + 1
                    )));
                }
                if let Some(prepared) = <Hooks as $crate::types::model::ModelHooks<Self>>::prepared() {
                    return prepared.initializer(py);
                }
                // The defaults a `model_rebuild(force=True)` made the class's,
                // put in for the fields the caller leaves out; what the
                // caller supplied is still `kwargs` alone.
                let supplied = kwargs;
                let defaulted = $crate::types::model_api::merged(cls, kwargs.map(|k| k.as_any()))?;
                let kwargs = defaulted.as_ref().or(supplied);
                let built = (|| -> PyResult<Self> {
                    if let Some(given) = kwargs {
                        Self::with_checks(|checks| $crate::types::model_input::check_nested_in(py, Some(checks), $crate::types::model_input::Title::Name($pyname), $pyname, given.as_any(), false))?;
                        $crate::types::model_input::check_host_in(py, $pyname, Self::HOST, given.as_any(), false)?;
                    }
                    if defaulted.is_none()
                        && let Some(given) = kwargs
                        && let Some(made) = <Hooks as $crate::types::model::ModelHooks<Self>>::build(py, given)
                    {
                        return made;
                    }
                    let (document, host) = Self::with_checks(|checks| $crate::types::model::split_host_mirrored_in(py, Some(checks), $pyname, Self::HOST, Self::MIRROR, kwargs.map(|k| k.as_any())))?;
                    let given = $crate::types::pydantic::GivenFields::from_kwargs(supplied)?;
                    Self::from_document(py, document, host, given, true)
                })();
                match built {
                    Ok(mut value) => {
                        value.pristine = kwargs.is_none_or(|k| k.is_empty());
                        value.initializer(py)
                    }
                    Err(err) => {
                        let input = $crate::types::model::ModelInput::Python(kwargs.map(|k| k.as_any()));
                        let made = <Hooks as $crate::types::model::ModelHooks<Self>>::refused(py, input, err)
                            .map_err(|err| $crate::types::model::reworded_refusal(py, &py.get_type::<Self>(), &py.get_type::<Self>(), input, err))?;
                        let value = made.bind(py).get().clone();
                        value.initializer(py)
                    }
                }
            }

            /// The fields with a serialiser of their own, which the dump
            /// planner reads by the model's name wherever it meets one. Made
            /// when the class is, so before any instance is.
            #[classattr]
            fn __protocore_serialized__() -> Vec<&'static str> {
                $crate::types::pydantic::register_serialized($pyname, Self::SERIALIZED);
                // Its constructors put in the defaults a rebuild changes.
                $crate::types::model_api::note_reader($pyname);
                Self::SERIALIZED.to_vec()
            }

            #[classmethod]
            #[pyo3(signature = (**kwargs))]
            fn __init_subclass__(cls: &Bound<'_, pyo3::types::PyType>, kwargs: Option<&Bound<'_, pyo3::types::PyDict>>) -> PyResult<()> {
                type Hooks = $crate::frozen_py_model!(@hooks $($hooks)?);
                <Hooks as $crate::types::model::ModelHooks<Self>>::init_subclass(cls, $pyname, kwargs)
            }

            /// The fields the caller supplied, as Pydantic records them.
            #[getter]
            fn model_fields_set<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, pyo3::types::PySet>> {
                let py = slf.py();
                let this = slf.get();
                // A key the input carried that is no field (a computed one
                // read back from a dump, an ignored extra) was not set.
                let layout = Self::own_layout(py);
                let set = pyo3::types::PySet::empty(py)?;
                let mut fields: Option<Bound<'py, PyAny>> = None;
                for name in this.given.names() {
                    if layout.declares(&name) {
                        set.add(name)?;
                        continue;
                    }
                    // A field a Python subclass declares is one of its fields.
                    if fields.is_none() {
                        fields = Some(slf.get_type().getattr(pyo3::intern!(py, "model_fields"))?);
                    }
                    if fields.as_ref().is_some_and(|f| f.contains(&name).unwrap_or(false)) {
                        set.add(name)?;
                    }
                }
                for name in this.assigned.names() {
                    set.add(name)?;
                }
                Ok(set)
            }

            /// Pydantic's `frozen_instance` error, titled with the class of the
            /// instance (a Python subclass included).
            /// A mutable model takes the value into the field as given, as
            /// Pydantic without `validate_assignment` does; a frozen one
            /// refuses.
            fn __setattr__(slf: &Bound<'_, Self>, name: &str, value: Bound<'_, PyAny>) -> PyResult<()> {
                let py = slf.py();
                let title = slf.get_type().name()?.to_string();
                // A private attribute is assigned on any model, frozen or not.
                if Self::PRIVATE.iter().any(|(private, _)| *private == name) {
                    return match slf.get().private.dict(py) {
                        Some(held) => held.set_item(name, value),
                        None => Err($crate::types::model::missing_private(&title, name)),
                    };
                }
                // A name with an underscore that is no private attribute is
                // an ordinary attribute of the instance, as Pydantic keeps it
                // (frozen models too): in the dictionary, no field.
                if name.starts_with('_') {
                    Self::materialized(slf)?;
                    return $crate::types::model::generic_setattr(slf.as_any(), name, &value);
                }
                if !Self::MUTABLE {
                    return Err($crate::types::pydantic::frozen_error(py, &title, name, &value));
                }
                if $crate::types::model::assign_to_property(slf.as_any(), &title, name, &value)? {
                    return Ok(());
                }
                if !$crate::types::model_meta::declared($pyname).iter().any(|(field, _, _)| *field == name) {
                    return Err(pyo3::exceptions::PyValueError::new_err(format!(
                        "\"{title}\" object has no field \"{name}\""
                    )));
                }
                // Every field in the dictionary first, so the one assigned
                // is not overwritten by the first read.
                // (A field deleted is not read back: it is put back by this.)
                if slf.get().assigned.is_deleted(name) {
                    let _ = Self::materialized(slf)?;
                } else {
                    let _ = $crate::types::model::read_field($pyname, slf.as_any(), name, || slf.get().field_values(py))?;
                }
                $crate::types::model::instance_dict(slf.as_any())?.set_item(name, value)?;
                slf.get().assigned.add(name);
                Ok(())
            }

            /// Called only when the instance dictionary does not have `name`:
            /// the first read of an instance built by the constructor writes
            /// every field there.
            fn __getattr__(slf: &Bound<'_, Self>, name: &str) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                if name.starts_with('_') && Self::PRIVATE.iter().any(|(private, _)| *private == name) {
                    let held = slf.get().private.dict(py).map(|held| held.get_item(name)).transpose()?.flatten();
                    return match held {
                        Some(value) => Ok(value.unbind()),
                        None => Err($crate::types::model::missing_private(&slf.get_type().name()?.to_string(), name)),
                    };
                }
                match $crate::types::model::read_field($pyname, slf.as_any(), name, || slf.get().field_values(py)) {
                    Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) && slf.get_type().hasattr(name)? => {
                        // As Pydantic's `__getattr__` ends: the ordinary lookup
                        // again, so a property that raised says what it raised.
                        let lookup = py.get_type::<PyAny>().getattr(pyo3::intern!(py, "__getattribute__"))?;
                        match lookup.call1((slf, name)) {
                            Ok(found) => Ok(found.unbind()),
                            Err(raised) if raised.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => Err(raised),
                            Err(_) => Err(err),
                        }
                    }
                    other => other,
                }
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, pyo3::types::PyDict>>,
            ) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                let excluded;
                let kwargs = match $crate::types::model::with_deleted_excluded(py, kwargs, &slf.assigned)? {
                    Some(merged) => {
                        excluded = merged;
                        Some(&excluded)
                    }
                    None => kwargs,
                };
                let bound = (&slf).into_pyobject(py)?.to_owned();
                let rebuilt = $crate::types::model_api::rebuilt_defaults_for_dump(&bound.get_type(), kwargs)?;
                // Nothing asked of the dump, and nothing in it that the
                // model's serialisation writes otherwise than its fields
                // hold: the fields, their containers copied.
                if args.is_empty()
                    && kwargs.is_none_or(|k| k.is_empty())
                    && slf.host.names().is_empty()
                    && $crate::types::model::dumps_as_held($pyname)
                    && bound.get_type().is(&py.get_type::<Self>())
                {
                    let dict = Self::materialized(&bound)?;
                    if let Some(dumped) = $crate::types::model::plain_dump(py, $pyname, &dict)? {
                        return Ok(dumped);
                    }
                }
                let current = Self::current(&bound)?;
                let value = &current;
                let host = value.host.without(py, Self::MIRROR);
                let given = slf.given.clone();
                let dumped = $crate::types::pydantic::with_rebuilt_defaults(rebuilt, || $crate::types::pydantic::model_dump(
                    py,
                    &*value.inner,
                    &slf.given,
                    $crate::types::pydantic::written_in_python(&slf),
                    args,
                    kwargs,
                ))?;
                let dumped = $crate::types::pydantic::respelled_dump(py, slf, dumped)?;
                let dumped = $crate::types::model::host_dump(py, &bound.get_type(), $pyname, dumped, &host, &given, kwargs)?;
                let dumped = $crate::types::model::dump_beyond_data(py, $pyname, Self::mapping_mirrors(py), bound.as_any(), &current.host, dumped, kwargs)?;
                // A python-mode dump hands back the very `datetime` a field
                // holds, as the reference's does.
                let stamps = Self::stamp_fields(py);
                if stamps.is_empty() || $crate::types::model::dump_mode_is_json(kwargs)? {
                    return Ok(dumped);
                }
                $crate::types::model_datetime::held_in_dump(py, stamps, &Self::materialized(&bound)?, dumped)
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump_json(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, pyo3::types::PyDict>>,
            ) -> PyResult<String> {
                type Hooks = $crate::frozen_py_model!(@hooks $($hooks)?);
                let rebuilt = $crate::types::model_api::rebuilt_defaults_for_dump(&(&slf).into_pyobject(slf.py())?.get_type(), kwargs)?;
                if let Some(text) = <Hooks as $crate::types::model::ModelHooks<Self>>::dump_json((&slf).into_pyobject(slf.py())?.as_any(), kwargs) {
                    return text;
                }
                let py = slf.py();
                let excluded;
                let kwargs = match $crate::types::model::with_deleted_excluded(py, kwargs, &slf.assigned)? {
                    Some(merged) => {
                        excluded = merged;
                        Some(&excluded)
                    }
                    None => kwargs,
                };
                let bound = (&slf).into_pyobject(py)?.to_owned();
                let current = Self::current(&bound)?;
                let value = &current;
                let host = value.host.without(py, Self::MIRROR);
                let given = slf.given.clone();
                let dumped = $crate::types::pydantic::with_rebuilt_defaults(rebuilt, || $crate::types::pydantic::model_dump_json(
                    &*value.inner,
                    &slf.given,
                    $crate::types::pydantic::written_in_python(&slf),
                    args,
                    kwargs,
                ))?;
                let text = $crate::types::pydantic::respelled_document(py, slf, dumped)?;
                let text = $crate::types::model::host_dump_json(py, &bound.get_type(), $pyname, text, &host, &given, kwargs)?;
                $crate::types::model::dump_json_beyond_data(py, $pyname, Self::mapping_mirrors(py), bound.as_any(), &current.host, text, kwargs)
            }

            /// Equal as Pydantic compares two models: the same class, and the
            /// same fields (a Python subclass's included), compared as the
            /// objects they hold.
            fn __eq__(slf: &Bound<'_, Self>, other: Bound<'_, PyAny>) -> PyResult<bool> {
                if slf.is(&other) {
                    return Ok(true);
                }
                if !other.get_type().is(&slf.get_type()) {
                    return Ok(false);
                }
                let own = other.cast::<Self>()?;
                if !Self::PRIVATE.is_empty() {
                    let py = slf.py();
                    let (mine, theirs) = (slf.get().private.dict(py), own.get().private.dict(py));
                    let same = match (mine, theirs) {
                        (Some(a), Some(b)) => a.eq(b)?,
                        (None, None) => true,
                        _ => false,
                    };
                    if !same {
                        return Ok(false);
                    }
                }
                // One Rust value behind both and nothing handed out: the same
                // content, without reading either.
                let a = $crate::types::model::instance_dict(slf.as_any())?;
                let b = $crate::types::model::instance_dict(own.as_any())?;
                if a.is_empty() && b.is_empty()
                    && !slf.get().assigned.has_deleted() && !own.get().assigned.has_deleted()
                    && std::sync::Arc::ptr_eq(&slf.get().inner, &own.get().inner)
                    && slf.get().host.names().is_empty() && own.get().host.names().is_empty()
                {
                    return Ok(true);
                }
                let a = Self::materialized(slf)?;
                let b = Self::materialized(own)?;
                if a.eq(&b)? {
                    return Ok(true);
                }
                // Attributes with an underscore are no fields: left out.
                $crate::types::model::equal_without_underscored(&a, &b)
            }

            /// Pydantic's hash of a frozen model: its fields' values as one
            /// tuple, so a field holding a `dict` makes it unhashable. A model
            /// that is not frozen has none.
            fn __hash__(slf: &Bound<'_, Self>) -> PyResult<isize> {
                if Self::MUTABLE {
                    return Err($crate::types::interpreter::unhashable(
                        slf.py(),
                        &slf.get_type().name()?.to_cow()?,
                    ));
                }
                let dict = Self::materialized(slf)?;
                $crate::types::model::fields_hash($pyname, &dict)
            }

            /// A shallow copy, as Pydantic's: the same class, a new dictionary
            /// holding the same objects.
            fn __copy__(slf: &Bound<'_, Self>) -> PyResult<Py<Self>> {
                Self::copied(slf, false, None, None)
            }

            #[pyo3(signature = (memo=None))]
            /// A deep copy, as Pydantic's: the same class, every field copied
            /// with `copy.deepcopy` (sharing `memo`).
            fn __deepcopy__(slf: &Bound<'_, Self>, memo: Option<Bound<'_, PyAny>>) -> PyResult<Py<Self>> {
                Self::copied(slf, true, memo, None)
            }

            /// Pydantic's `model_construct`: an instance of this class (or the
            /// Python subclass it is called on) from `values` without the
            /// model's checks; `_fields_set` names what `model_fields_set`
            /// says, by default the names given. The Rust value still has to
            /// hold every field, so a value its type cannot read, or a
            /// required field left out, is refused with a `TypeError` that
            /// says so rather than built into an instance that is not one.
            #[classmethod]
            #[pyo3(signature = (_fields_set=None, **values))]
            fn model_construct(
                cls: &Bound<'_, pyo3::types::PyType>,
                _fields_set: Option<Bound<'_, PyAny>>,
                values: Option<&Bound<'_, pyo3::types::PyDict>>,
            ) -> PyResult<Py<Self>> {
                let py = cls.py();
                let values = match values {
                    Some(values) => values.copy()?,
                    None => pyo3::types::PyDict::new(py),
                };
                let layout = Self::own_layout(py);
                let own = pyo3::types::PyDict::new(py);
                for (key, value) in values.iter() {
                    if key.extract::<String>().is_ok_and(|k| layout.names.contains(&k.as_str())) {
                        own.set_item(key, value)?;
                    }
                }
                let defaulted = $crate::types::model_api::merged(cls, Some(own.as_any()))?;
                let built = (|| -> PyResult<Self> {
                    let read = defaulted.as_ref().unwrap_or(&own);
                    let (document, host) = Self::with_checks(|checks| $crate::types::model::split_host_mirrored_in(py, Some(checks), $pyname, Self::HOST, Self::MIRROR, Some(read.as_any())))?;
                    let given = $crate::types::model::constructed_given(&own, _fields_set.as_ref())?;
                    Self::from_document(py, document, host, given, false)
                })()
                .map_err(|err| $crate::types::model::construct_refused(py, $pyname, err))?;
                let read = built.read_values_as(py, false)?;
                // A value equal to what the field reads back but of another
                // type (text given for an enumeration) is held as given, and
                // dumps as given, as Pydantic stores it unconverted.
                // A frozen field nobody gave a value for holds its default as
                // the Rust value reads, unfrozen: nothing was validated.
                let unvalidated: Vec<_> = read
                    .iter()
                    .filter(|(name, _)| Self::FROZEN_JSON.contains(name) && !own.contains(*name).unwrap_or(true))
                    .map(|(name, value)| (*name, value.clone_ref(py)))
                    .collect();
                let retyped = $crate::types::model::construct_retyped(py, &own, &read)?;
                $crate::types::model::construct_holds_as_given(py, $pyname, &own, read)?;
                let mut built = built;
                if !retyped.is_empty() {
                    built.host = built.host.with(py, retyped);
                }
                let made = Self::instantiate_as(cls, built)?;
                if let Some(names) = &_fields_set {
                    for name in names.try_iter()? {
                        let name = name?.extract::<String>()?;
                        if !layout.names.contains(&name.as_str()) {
                            made.bind(py).get().assigned.add(&name);
                        }
                    }
                } else {
                    for key in values.keys() {
                        let name = key.extract::<String>()?;
                        if !layout.names.contains(&name.as_str()) {
                            made.bind(py).get().assigned.add(&name);
                        }
                    }
                }
                $crate::types::model::fill_from(made.bind(py).as_any(), &values)?;
                let unfrozen = pyo3::types::PyDict::new(py);
                for (name, value) in unvalidated {
                    unfrozen.set_item(name, value)?;
                }
                $crate::types::model::fill_from(made.bind(py).as_any(), &unfrozen)?;
                Ok(made)
            }

            /// The instance dictionary as Pydantic's model holds it: every
            /// field, in the order the class declares them - what `vars()`
            /// reads.
            #[getter(__dict__)]
            fn dunder_dict<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
                $crate::types::model::declared_dict($pyname, Self::materialized(slf)?)
            }

            #[setter(__dict__)]
            fn set_dunder_dict(slf: &Bound<'_, Self>, value: Option<Bound<'_, PyAny>>) -> PyResult<()> {
                let Some(value) = value else {
                    return Err(pyo3::exceptions::PyTypeError::new_err("cannot delete __dict__"));
                };
                let ptr = slf.as_ptr();
                // SAFETY: a live object, the GIL held; 0 or -1 with an
                // exception set.
                let status = unsafe { pyo3::ffi::PyObject_GenericSetDict(ptr, value.as_ptr(), std::ptr::null_mut()) };
                if status != 0 {
                    return Err(PyErr::fetch(slf.py()));
                }
                $crate::types::model::handed_out(slf.as_any());
                Ok(())
            }

            /// The instance dictionary as it is held (the fields a Python
            /// subclass declares, written there by the subclass).
            fn _protocore_dict<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
                $crate::types::model::instance_dict(slf.as_any())
            }

            /// Record `names` among the fields a caller supplied (the fields
            /// a Python subclass declares and validates itself).
            fn _protocore_mark_set(&self, names: Vec<String>) {
                for name in names {
                    self.assigned.add(&name);
                }
            }

            /// Pydantic's state of a model: the instance dictionary, what the
            /// caller supplied, and the extra and private parts (none here).
            fn __getstate__<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
                let py = slf.py();
                let state = pyo3::types::PyDict::new(py);
                state.set_item(pyo3::intern!(py, "__dict__"), Self::materialized(slf)?)?;
                state.set_item(pyo3::intern!(py, "__pydantic_extra__"), py.None())?;
                state.set_item(pyo3::intern!(py, "__pydantic_fields_set__"), Self::model_fields_set(slf)?)?;
                match slf.get().private.dict(py) {
                    Some(held) => state.set_item(pyo3::intern!(py, "__pydantic_private__"), held)?,
                    None => state.set_item(pyo3::intern!(py, "__pydantic_private__"), py.None())?,
                }
                Ok(state)
            }

            /// A native instance is built whole; the state of one is put back
            /// by unpickling or copying it, never into an instance that exists.
            fn __setstate__(slf: &Bound<'_, Self>, state: &Bound<'_, PyAny>) -> PyResult<()> {
                let _ = state;
                Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "{}.__setstate__() is not supported on a native model: pickle, copy.copy and \
                     copy.deepcopy restore one whole",
                    slf.get_type().name()?
                )))
            }

            /// How `pickle` puts one away: the state Pydantic pickles (the
            /// instance dictionary, which holds the field objects themselves,
            /// nested models of their own classes included), the Rust value's
            /// document, and the record of what the caller supplied.
            fn _protocore_reduce(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                let state = Self::__getstate__(slf)?;
                let this = slf.get();
                // An integer past 64 bits is written as the number it is: the
                // process that reads this back makes its own stand-in for it.
                let document = $crate::types::pydantic::write_json_layout(
                    &$crate::types::pydantic::dump_value(&*this.inner)?,
                    &$crate::types::pydantic::JsonLayout { indent: None, ensure_ascii: false },
                )?;
                let record = this.given.record_value().map(protocore::json_utils::marker::text);
                let restore = slf.get_type().getattr(pyo3::intern!(py, "_protocore_restore"))?;
                let args = (state, document, record, this.assigned.names(), this.host.names(), this.assigned.deleted());
                Ok((restore, args).into_pyobject(py)?.into_any().unbind())
            }

            /// Read back what [`_protocore_reduce`] put away, as an instance of
            /// `cls` (this class or a Python subclass of it), unvalidated, as
            /// Pydantic's unpickling is.
            #[classmethod]
            fn _protocore_restore(
                cls: &Bound<'_, pyo3::types::PyType>,
                state: &Bound<'_, pyo3::types::PyDict>,
                document: &str,
                record: Option<&str>,
                assigned: Vec<String>,
                host: Vec<String>,
                deleted: Vec<String>,
            ) -> PyResult<Py<Self>> {
                let py = cls.py();
                let bad = |e: serde_json::Error| pyo3::exceptions::PyValueError::new_err(e.to_string());
                let dict = state
                    .get_item(pyo3::intern!(py, "__dict__"))?
                    .ok_or_else(|| pyo3::exceptions::PyKeyError::new_err("__dict__"))?
                    .cast_into::<pyo3::types::PyDict>()?;
                let document = $crate::types::pydantic::document_of_text(py, document)?;
                let given = match record {
                    Some(text) => $crate::types::pydantic::GivenFields::of($crate::types::pydantic::read_text(text).map_err(bad)?),
                    None => $crate::types::pydantic::GivenFields::unrecorded(),
                };
                let mut held = Vec::new();
                for name in host {
                    if let Some(value) = dict.get_item(&name)? {
                        held.push((name, value));
                    }
                }
                let host = $crate::types::model::HostFields::default().with(py, held);
                let mut value = Self::from_document(py, document, host, given, false)?;
                for name in assigned {
                    value.assigned.add(&name);
                }
                for name in deleted {
                    value.assigned.delete(&name);
                }
                if let Some(held) = state.get_item(pyo3::intern!(py, "__pydantic_private__"))?
                    && let Ok(held) = held.cast::<pyo3::types::PyDict>()
                {
                    value.private.set(held);
                }
                let made = Self::instantiate_as(cls, value)?;
                $crate::types::model::replace_dict(made.bind(py).as_any(), &dict)?;
                Ok(made)
            }

            /// Pydantic's `__pydantic_private__`: the private attributes, or
            /// `None` on a model that declares none.
            #[getter(__pydantic_private__)]
            fn pydantic_private(&self, py: Python<'_>) -> Py<PyAny> {
                match self.private.dict(py) {
                    Some(held) => held.into_any().unbind(),
                    None => py.None(),
                }
            }

            /// The fields as `(name, value)` pairs, as Pydantic iterates a
            /// model: the instance dictionary, declared fields first.
            fn __iter__<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
                let py = slf.py();
                let dict = Self::materialized(slf)?;
                let layout = Self::own_layout(py);
                let pairs = pyo3::types::PyList::empty(py);
                for key in &layout.keys {
                    if let Some(value) = dict.get_item(key.bind(py))? {
                        pairs.append((key.bind(py), value))?;
                    }
                }
                for (key, value) in dict.iter() {
                    if key.cast::<pyo3::types::PyString>().is_ok_and(|k| k.to_str().is_ok_and(|k| !k.starts_with('_') && !layout.declares(k))) {
                        pairs.append((key, value))?;
                    }
                }
                pairs.as_any().try_iter().map(|it| it.into_any())
            }

            /// Extra fields are ignored by every model here, so none is held.
            #[getter]
            fn model_extra(&self, py: Python<'_>) -> Py<PyAny> {
                py.None()
            }

            /// Pydantic refuses to delete a field of a frozen model as it
            /// refuses to set one. On a mutable model the field leaves the
            /// instance, and an assignment puts it back.
            fn __delattr__(slf: &Bound<'_, Self>, name: &str) -> PyResult<()> {
                let py = slf.py();
                let title = slf.get_type().name()?.to_string();
                if Self::PRIVATE.iter().any(|(private, _)| *private == name) {
                    return match slf.get().private.dict(py) {
                        Some(held) if held.contains(name)? => held.del_item(name),
                        _ => Err($crate::types::model::missing_private(&title, name)),
                    };
                }
                if Self::MUTABLE && name.starts_with('_') {
                    Self::materialized(slf)?;
                    return $crate::types::model::generic_delattr(slf.as_any(), &title, name);
                }
                if !Self::MUTABLE {
                    return Err($crate::types::pydantic::frozen_error(py, &title, name, &py.None().into_bound(py)));
                }
                // A name the model does not declare is not there to delete.
                let dict = Self::materialized(slf)?;
                if !dict.contains(name)? {
                    return Err($crate::types::model::missing_private(&title, name));
                }
                // Pydantic takes the name out of the instance dictionary and
                // leaves `model_fields_set` as it was; the Rust value keeps
                // its field, which the instance no longer shows (dumps leave
                // it out, a read says it is not there, a copy and a pickle
                // carry the deletion).
                let declared = $crate::types::model_meta::declared($pyname).iter().any(|(field, _, _)| *field == name);
                dict.del_item(name)?;
                if declared {
                    slf.get().assigned.delete(name);
                }
                Ok(())
            }

            /// `context` is taken and goes nowhere: no validator of a native
            /// model reads one (a subclass's validators and `model_post_init`
            /// are handed it by `model/subclass.py`).
            #[classmethod]
            #[pyo3(signature = (obj, *, context=None))]
            fn model_validate(cls: &Bound<'_, pyo3::types::PyType>, obj: Bound<'_, PyAny>, context: Option<Bound<'_, PyAny>>) -> PyResult<Py<Self>> {
                let _ = context;
                type Hooks = $crate::frozen_py_model!(@hooks $($hooks)?);
                if let Ok(own) = obj.cast::<Self>()
                    && (obj.get_type().is(cls) || obj.is_instance(cls)?)
                {
                    return Ok(own.clone().unbind());
                }
                let py = cls.py();
                // Pydantic validates a model from a mapping or an instance of
                // it and from nothing else: serde would read a sequence too.
                let admitted = $crate::types::model_input::require_mapping(py, $crate::types::model_input::Title::Class(cls), &obj, false)
                    .and_then(|()| Self::with_checks(|checks| $crate::types::model_input::check_nested_in(py, Some(checks), $crate::types::model_input::Title::Class(cls), $pyname, &obj, false)))
                    .and_then(|()| $crate::types::model_input::check_host_in(py, $pyname, Self::HOST, &obj, false));
                let input = $crate::types::model::ModelInput::Python(Some(&obj));
                let reworded = |err: pyo3::PyErr| $crate::types::model::reworded_refusal(py, &py.get_type::<Self>(), cls, input, err);
                if let Err(err) = admitted {
                    return <Hooks as $crate::types::model::ModelHooks<Self>>::refused(py, input, err).map_err(reworded);
                }
                let defaulted = $crate::types::model_api::merged(cls, Some(&obj))?;
                if defaulted.is_none()
                    && let Ok(mapping) = obj.cast::<pyo3::types::PyDict>()
                    && let Some(made) = <Hooks as $crate::types::model::ModelHooks<Self>>::build(py, mapping)
                {
                    return Self::instantiate_as(cls, made.map_err(reworded)?);
                }
                let read = defaulted.as_ref().map(|d| d.as_any().clone()).unwrap_or_else(|| obj.clone());
                let built = (|| -> PyResult<Self> {
                    let (document, host) = { let _title = $crate::types::model_input::TitleGuard::class(cls); Self::with_checks(|checks| $crate::types::model::split_host_mirrored_in(py, Some(checks), $pyname, Self::HOST, Self::MIRROR, Some(&read)))? };
                    let mut given = $crate::types::model::given_of(&read, &document)?;
                    if defaulted.is_some() {
                        given = $crate::types::pydantic::GivenFields::from_py(&obj)?;
                    }
                    Self::from_document(py, document, host, given, true)
                })();
                match built {
                    Ok(value) => Self::instantiate_as(cls, value),
                    Err(err) => <Hooks as $crate::types::model::ModelHooks<Self>>::refused(py, input, err).map_err(reworded),
                }
            }

            /// Read one of these back out of the text it was written as.
            #[classmethod]
            #[pyo3(signature = (json_data, *, context=None))]
            fn model_validate_json(cls: &Bound<'_, pyo3::types::PyType>, json_data: &Bound<'_, PyAny>, context: Option<Bound<'_, PyAny>>) -> PyResult<Py<Self>> {
                type Hooks = $crate::frozen_py_model!(@hooks $($hooks)?);
                let py = cls.py();
                // Pydantic reads a str, bytes or bytearray and refuses anything else with a `ValidationError`.
                let Ok(text) = json_data.cast::<pyo3::types::PyString>() else {
                    let made = $crate::types::model::validate_json_object(cls, &py.get_type::<Self>(), json_data, context.as_ref())?;
                    return Ok(made.cast_into::<Self>()?.unbind());
                };
                // A str that is not UTF-8 (a lone surrogate) is Pydantic's
                // `string_unicode` refusal, which the mirror words as it does.
                let Ok(text) = text.to_str() else {
                    let made = $crate::types::model::validate_json_object(cls, &py.get_type::<Self>(), json_data, context.as_ref())?;
                    return Ok(made.cast_into::<Self>()?.unbind());
                };
                let built = (|| -> PyResult<Self> {
                    let mapping = $crate::types::pydantic::json_text_to_py(py, $pyname, text)?;
                    $crate::types::model_input::require_mapping(py, $crate::types::model_input::Title::Class(cls), mapping.bind(py), true)?;
                    Self::with_checks(|checks| $crate::types::model_input::check_nested_in(py, Some(checks), $crate::types::model_input::Title::Class(cls), $pyname, mapping.bind(py), true))?;
                    $crate::types::model_input::check_host_in(py, $pyname, Self::HOST, mapping.bind(py), true)?;
                    <Hooks as $crate::types::model::ModelHooks<Self>>::check_json(py, mapping.bind(py))?;
                    let given = $crate::types::pydantic::GivenFields::from_py(mapping.bind(py))?;
                    let read = match $crate::types::model_api::merged(cls, Some(mapping.bind(py)))? {
                        Some(defaulted) => defaulted.into_any(),
                        None => mapping.bind(py).clone(),
                    };
                    let (document, host) = { let _title = $crate::types::model_input::TitleGuard::class(cls); Self::with_checks(|checks| $crate::types::model::split_host_mirrored_in(py, Some(checks), $pyname, Self::HOST, Self::MIRROR, Some(&read)))? };
                    Self::from_document(py, document, host, given, true)
                })();
                match built {
                    Ok(value) => Self::instantiate_as(cls, value),
                    Err(err) => {
                        let input = $crate::types::model::ModelInput::Json(text);
                        <Hooks as $crate::types::model::ModelHooks<Self>>::refused(py, input, err)
                            .map_err(|err| $crate::types::model::reworded_refusal(py, &py.get_type::<Self>(), cls, input, err))
                    }
                }
            }

            /// A copy with named fields replaced, without validation, as
            /// Pydantic v2 does: shallow (the copy's dictionary holds the same
            /// objects), or deep with `deep=True`; then `update` written in as
            /// given.
            #[pyo3(signature = (*, update=None, deep=false))]
            fn model_copy(slf: &Bound<'_, Self>, update: Option<&Bound<'_, pyo3::types::PyDict>>, deep: bool) -> PyResult<Py<Self>> {
                Self::copied(slf, deep, None, update)
            }
        }
    };
}

/// What makes a native model a field type of a Pydantic model written in
/// Python, a value Pydantic serializes untyped, and a part of a JSON schema
/// Pydantic writes (`model/pydantic_protocol.py`).
const FIELD_SCHEMA_SOURCE: &str = include_str!("model/pydantic_protocol.py");

static FIELD_SCHEMA_MODULE: pyo3::sync::PyOnceLock<Py<pyo3::types::PyModule>> =
    pyo3::sync::PyOnceLock::new();

/// The helper module of [`model_pydantic_schema!`].
pub fn field_schema_module(py: Python<'_>) -> PyResult<Bound<'_, pyo3::types::PyModule>> {
    let module = FIELD_SCHEMA_MODULE.get_or_try_init(py, || -> PyResult<_> {
        let source = std::ffi::CString::new(FIELD_SCHEMA_SOURCE)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
        let module = pyo3::types::PyModule::from_code(
            py,
            &source,
            c"<protocore._rs: model field schema>",
            c"protocore._rs_model_field_schema",
        )?;
        module.delattr("__file__")?;
        Ok(module.unbind())
    })?;
    Ok(module.bind(py).clone())
}

/// Give a native model `__get_pydantic_core_schema__` and
/// `__get_pydantic_json_schema__`, so a Pydantic model can declare a field of
/// its type.
#[macro_export]
macro_rules! model_pydantic_schema {
    ($pystruct:ident) => {
        #[pyo3::pymethods]
        impl $pystruct {
            #[classmethod]
            fn __get_pydantic_core_schema__<'py>(
                cls: &pyo3::Bound<'py, pyo3::types::PyType>,
                source: &pyo3::Bound<'py, pyo3::PyAny>,
                handler: &pyo3::Bound<'py, pyo3::PyAny>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::PyAny>> {
                use pyo3::types::PyAnyMethods;
                $crate::types::model::field_schema_module(cls.py())?
                    .getattr("core_schema")?
                    .call1((cls, source, handler))
            }

            #[classmethod]
            fn __get_pydantic_json_schema__<'py>(
                cls: &pyo3::Bound<'py, pyo3::types::PyType>,
                core_schema: &pyo3::Bound<'py, pyo3::PyAny>,
                handler: &pyo3::Bound<'py, pyo3::PyAny>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::PyAny>> {
                use pyo3::types::PyAnyMethods;
                $crate::types::model::field_schema_module(cls.py())?
                    .getattr("json_schema")?
                    .call1((cls, core_schema, handler))
            }

            /// The serializer Pydantic uses for a value of the class it finds
            /// where nothing types it (`Any`, `dict[str, Any]`): the
            /// instance's own dump, given the options of the dump around it.
            #[classattr]
            fn __pydantic_serializer__(
                py: pyo3::Python<'_>,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                use pyo3::types::PyAnyMethods;
                Ok($crate::types::model::field_schema_module(py)?
                    .getattr("SERIALIZER")?
                    .unbind())
            }
        }
    };
}
