// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_Unbuilt`: the stand-in the facade binds for a name whose native
//! translation has not landed yet.
//!
//! A stand-in can be imported, printed, compared by identity, put into a
//! type union and used as a base class, so every facade module imports and
//! every test module that names it is collected. Anything that would use the
//! name — calling it, reading an attribute, `isinstance` against it,
//! iterating it, asking for its truth value, reading an item out of it,
//! comparing it with or computing with a plain value, constructing a
//! subclass of it — raises `protocore._rs.UnbuiltError` naming it. A use
//! that cannot raise without breaking `typing` (hashing it, reading an
//! absent dunder) is counted in `unbuilt_hits()` instead. The error subclasses
//! `NotImplementedError`, so a gate can tell "not built yet" from "built and
//! wrong" by the exception type alone.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use pyo3::exceptions::{PyAttributeError, PyNotImplementedError};
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::sync::PyOnceLock;
use pyo3::types::{
    PyBool, PyBytes, PyDict, PyFloat, PyFrozenSet, PyInt, PyList, PySet, PyString, PyTuple, PyType,
};

pub(crate) mod overrides;

pyo3::create_exception!(
    protocore._rs,
    UnbuiltError,
    PyNotImplementedError,
    "A name of the package whose native translation is not in this build."
);

pyo3::create_exception!(
    protocore._rs,
    CopiedContainerWarning,
    pyo3::exceptions::PyUserWarning,
    "A builtin list or dict handed to the engine was copied: a change made to it afterwards does \
     not reach the engine."
);

/// Warn that the engine took the items of a builtin container the caller
/// handed it (`what`, e.g. `the list assigned to engine.profile_audit`):
/// the pin's attribute would be that very object, so a change the caller
/// makes to it afterwards would be the engine's; here it is not, and a
/// builtin container cannot be watched for it.
pub(crate) fn warn_copied(py: Python<'_>, what: &str, instead: &str) -> PyResult<()> {
    let message = format!(
        "{what} was copied into the native engine: the object stays the caller's, and a change \
         made to it afterwards does not reach the engine; {instead}"
    );
    let message = std::ffi::CString::new(message)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    PyErr::warn(py, &py.get_type::<CopiedContainerWarning>(), &message, 1)
}

/// Whether `value`, a builtin container the caller hands the engine, is the
/// caller's temporary: an object nothing but the operation refers to, so
/// that no change can be made to it after the engine took its items, and
/// copying it loses nothing.
///
/// `value` must reach here as the native call received it, every frame in
/// between borrowing it (`&Bound` arguments, no clone): then the one
/// reference a temporary has is the interpreter's operand of the call
/// (`engine.x = [...]`, `setattr(engine, "x", list(q))`,
/// `engine.profile_audit.append({...})`), and a count of 1 says that.
/// Before 3.14 an operand loaded from a variable is a reference of its own,
/// so a list the caller keeps counts 2. From 3.14 on the interpreter may
/// borrow a variable's reference for the operand (`LOAD_FAST_BORROW`), and
/// a count of 1 is a variable's list too; the interpreter's own test of a
/// temporary on the calling frame's stack decides then.
pub(crate) fn is_callers_temporary(value: &Bound<'_, PyAny>) -> bool {
    if crate::rt::pyobj::refcnt(value) != 1 {
        return false;
    }
    if value.py().version_info() < (3, 14) {
        return true;
    }
    unique_temporary(value)
}

/// `PyUnstable_Object_IsUniqueReferencedTemporary` (3.14+, outside the
/// stable ABI, so looked up in the running interpreter): 1 when `value` is
/// referred to only by a strong reference on the stack of the frame being
/// executed. Where it cannot be found the container is taken as kept, which
/// warns rather than stays silent.
#[cfg(target_os = "linux")]
fn unique_temporary(value: &Bound<'_, PyAny>) -> bool {
    type Check = unsafe extern "C" fn(*mut pyo3::ffi::PyObject) -> std::ffi::c_int;
    static CHECK: PyOnceLock<Option<Check>> = PyOnceLock::new();
    let found = *CHECK.get_or_init(value.py(), || {
        // SAFETY: `dlsym` is given the pseudo-handle of the global symbol
        // scope and a NUL-terminated name; it only looks the name up.
        let address = unsafe {
            libc::dlsym(
                libc::RTLD_DEFAULT,
                c"PyUnstable_Object_IsUniqueReferencedTemporary".as_ptr(),
            )
        };
        if address.is_null() {
            return None;
        }
        // SAFETY: the address is the interpreter's exported function of that
        // name, whose C signature is `int (PyObject *)`.
        Some(unsafe { std::mem::transmute::<*mut std::ffi::c_void, Check>(address) })
    });
    let Some(check) = found else {
        return false;
    };
    // SAFETY: `value` is a live object (the `Bound` holds a reference and
    // proves the thread is attached); the function reads its count and the
    // current frame's stack and writes nothing.
    unsafe { check(value.as_ptr()) == 1 }
}

#[cfg(not(target_os = "linux"))]
fn unique_temporary(_value: &Bound<'_, PyAny>) -> bool {
    false
}

/// Every stand-in the facade made, in the order it made them. A Python list
/// written with the GIL held, so no native lock is involved.
static NAMES: PyOnceLock<Py<PyList>> = PyOnceLock::new();

fn names(py: Python<'_>) -> &Bound<'_, PyList> {
    NAMES
        .get_or_init(py, || PyList::empty(py).unbind())
        .bind(py)
}
/// How many times any stand-in refused to be used.
static HITS: AtomicU64 = AtomicU64::new(0);

/// The text of the error a stand-in raises.
fn message(qualname: &str) -> String {
    format!("{qualname} is not built yet: its native translation has not landed in this wheel")
}

/// Count one use of something not built yet that is not a stand-in of the
/// facade: a native seam the turn reached (`TurnError::Unbuilt`). The error
/// it raises may surface only where nobody awaits it (a run driven in a
/// task the test never joins), so the use is counted where it happens.
pub(crate) fn note_unbuilt_hit() {
    HITS.fetch_add(1, Ordering::Relaxed);
}

/// Whether the reference's `except Exception` takes `error` in the wheel: an
/// `Exception`, but never an `UnbuiltError`, which says a part is not built
/// rather than that the host failed - swallowing it would answer what the
/// reference, whose part is built, does not.
pub(crate) fn caught_by_except_exception(py: Python<'_>, error: &PyErr) -> bool {
    error.is_instance_of::<pyo3::exceptions::PyException>(py)
        && !error.is_instance_of::<UnbuiltError>(py)
}

/// An `UnbuiltError` with `message` as the port error a native part of the
/// turn answers with, made without the GIL (a worker of the runtime may make
/// it): the class chain of `protocore._rs.UnbuiltError`, raised in Python as
/// an instance of that class with the message.
pub(crate) fn port_error(message: impl Into<std::sync::Arc<str>>) -> protocore::ports::PortError {
    protocore::ports::PortError::Exception(protocore::ports::Raised::new(
        [
            "protocore._rs.UnbuiltError",
            "builtins.NotImplementedError",
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        message,
    ))
}

fn unbuilt(qualname: &str) -> PyErr {
    HITS.fetch_add(1, Ordering::Relaxed);
    UnbuiltError::new_err(message(qualname))
}

/// `(module, name)` of a dotted qualified name.
fn split(qualname: &str) -> (&str, &str) {
    match qualname.rsplit_once('.') {
        Some((module, name)) => (module, name),
        None => ("", qualname),
    }
}

fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

#[pyclass(frozen, name = "_Unbuilt", module = "protocore._rs")]
pub struct Unbuilt {
    qualname: String,
    base: OnceLock<Py<PyType>>,
}

#[pymethods]
impl Unbuilt {
    #[new]
    fn new(py: Python<'_>, qualname: String) -> PyResult<Self> {
        names(py).append(&qualname)?;
        Ok(Self {
            qualname,
            base: OnceLock::new(),
        })
    }

    #[getter(__name__)]
    fn name(&self) -> &str {
        split(&self.qualname).1
    }

    #[getter(__qualname__)]
    fn qualified(&self) -> &str {
        split(&self.qualname).1
    }

    #[getter(__module__)]
    fn module(&self) -> &str {
        split(&self.qualname).0
    }

    /// The full dotted name this stands in for.
    #[getter(__unbuilt__)]
    fn unbuilt_name(&self) -> &str {
        &self.qualname
    }

    fn __repr__(&self) -> String {
        format!("<unbuilt {}>", self.qualname)
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn __call__(
        &self,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    /// Only reached for names normal lookup does not find. A dunder is
    /// answered as absent, which is what `import`, `typing` and `inspect`
    /// probe for; any other name is a use of the stand-in.
    fn __getattr__(&self, name: &str) -> PyResult<Py<PyAny>> {
        if is_dunder(name) {
            // Counted, not raised: `dataclasses.fields(X)` and the like read a
            // dunder off what they are given, and a test that fails after one
            // of those reads has used the stand-in.
            HITS.fetch_add(1, Ordering::Relaxed);
            return Err(PyAttributeError::new_err(name.to_owned()));
        }
        Err(unbuilt(&self.qualname))
    }

    fn __instancecheck__(&self, _instance: &Bound<'_, PyAny>) -> PyResult<bool> {
        Err(unbuilt(&self.qualname))
    }

    fn __subclasscheck__(&self, _subclass: &Bound<'_, PyAny>) -> PyResult<bool> {
        Err(unbuilt(&self.qualname))
    }

    fn __iter__(&self) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __len__(&self) -> PyResult<usize> {
        Err(unbuilt(&self.qualname))
    }

    fn __contains__(&self, _item: &Bound<'_, PyAny>) -> PyResult<bool> {
        Err(unbuilt(&self.qualname))
    }

    fn __int__(&self) -> PyResult<i64> {
        Err(unbuilt(&self.qualname))
    }

    fn __float__(&self) -> PyResult<f64> {
        Err(unbuilt(&self.qualname))
    }

    fn __index__(&self) -> PyResult<i64> {
        Err(unbuilt(&self.qualname))
    }

    /// Text of the stand-in, counted as a use: a value printed into a
    /// message is a value the program read.
    fn __str__(&self) -> String {
        HITS.fetch_add(1, Ordering::Relaxed);
        self.__repr__()
    }

    /// Equality by identity against anything but a plain value (a number,
    /// text, bytes or a built-in container), which is what `typing` needs to
    /// build a union; comparing with a plain value, or ordering, is a use of
    /// the stand-in.
    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let identity = slf.as_any().is(other);
        let answer = match op {
            CompareOp::Eq if identity || !is_plain_value(other) => identity,
            CompareOp::Ne if identity || !is_plain_value(other) => !identity,
            _ => return Err(unbuilt(&slf.get().qualname)),
        };
        Ok(answer.into_pyobject(py)?.to_owned().into_any().unbind())
    }

    fn __add__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __radd__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __sub__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __rsub__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __mul__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __rmul__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __truediv__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __rtruediv__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __floordiv__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __rfloordiv__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __mod__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __rmod__(&self, _other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __neg__(&self) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __abs__(&self) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    /// Hashed by identity, and counted as a use: a lookup of the stand-in in
    /// a set or as a key answers by its hash without raising, and a test that
    /// went on after one has read the stand-in. `typing` hashes the members of
    /// a union it builds, so the count errs towards "used".
    fn __hash__(slf: &Bound<'_, Self>) -> isize {
        HITS.fetch_add(1, Ordering::Relaxed);
        slf.as_ptr() as isize
    }

    fn __bool__(&self) -> PyResult<bool> {
        Err(unbuilt(&self.qualname))
    }

    /// `Name[T]` with a type argument - a class, a type variable, a typing
    /// form, `None`, `...`, another stand-in, or a tuple of those - is an
    /// annotation or a generic base and stays the stand-in. Any other key
    /// (`TABLE["name"]`, `ITEMS[0]`) reads a value out of the stand-in and
    /// is a use of it.
    fn __getitem__(slf: Py<Self>, item: &Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if is_type_argument(item)? {
            return Ok(slf);
        }
        Err(unbuilt(&slf.get().qualname))
    }

    fn __or__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        union(slf.as_any(), other)
    }

    fn __ror__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        union(other, slf.as_any())
    }

    /// Used as a base class, the stand-in gives a plain class whose
    /// construction raises: a module that subclasses an unbuilt class at
    /// import time imports, and only building an instance fails.
    fn __mro_entries__<'py>(
        slf: &Bound<'py, Self>,
        _bases: &Bound<'py, PyTuple>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let this = slf.get();
        let base = match this.base.get() {
            Some(base) => base.clone_ref(py),
            None => {
                let (module, name) = split(&this.qualname);
                let namespace = PyDict::new(py);
                namespace.set_item("__module__", module)?;
                namespace.set_item("__qualname__", name)?;
                namespace.set_item("__unbuilt__", &this.qualname)?;
                // The stand-in itself is the constructor: calling it raises.
                namespace.set_item("__new__", slf)?;
                let made = py
                    .get_type::<PyType>()
                    .call1((name, PyTuple::empty(py), namespace))?
                    .cast_into::<PyType>()?
                    .unbind();
                let _ = this.base.set(made.clone_ref(py));
                this.base.get().map_or(made, |b| b.clone_ref(py))
            }
        };
        PyTuple::new(py, [base])
    }
}

/// Whether a subscript key is what a generic annotation takes: a class, a
/// type variable or other object of `typing`/`types`, `None`, `...`, a
/// stand-in, or a tuple or list of those (`Callable[[A], B]`).
fn is_type_argument(item: &Bound<'_, PyAny>) -> PyResult<bool> {
    if item.is_none()
        || item.is(item.py().Ellipsis())
        || item.is_instance_of::<PyType>()
        || item.is_instance_of::<Unbuilt>()
    {
        return Ok(true);
    }
    if let Ok(members) = item.cast::<PyTuple>() {
        for member in members.iter() {
            if !is_type_argument(&member)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Ok(members) = item.cast::<PyList>() {
        for member in members.iter() {
            if !is_type_argument(&member)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let module = item.get_type().getattr("__module__")?;
    let module = module.extract::<&str>().unwrap_or("");
    Ok(matches!(module, "typing" | "types" | "typing_extensions"))
}

fn is_plain_value(value: &Bound<'_, PyAny>) -> bool {
    value.is_instance_of::<PyBool>()
        || value.is_instance_of::<PyInt>()
        || value.is_instance_of::<PyFloat>()
        || value.is_instance_of::<PyString>()
        || value.is_instance_of::<PyBytes>()
        || value.is_instance_of::<PyList>()
        || value.is_instance_of::<PyTuple>()
        || value.is_instance_of::<PyDict>()
        || value.is_instance_of::<PySet>()
        || value.is_instance_of::<PyFrozenSet>()
}

fn union(left: &Bound<'_, PyAny>, right: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = left.py();
    let members = PyTuple::new(py, [left, right])?;
    Ok(py
        .import("typing")?
        .getattr("Union")?
        .get_item(members)?
        .unbind())
}

/// Every name the facade bound to a stand-in, in the order it did so.
#[pyfunction]
fn unbuilt_names(py: Python<'_>) -> PyResult<Vec<String>> {
    names(py).extract()
}

/// How many times a stand-in refused to be used in this process.
#[pyfunction]
fn unbuilt_hits() -> u64 {
    HITS.load(Ordering::Relaxed)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Unbuilt>()?;
    m.add("UnbuiltError", m.py().get_type::<UnbuiltError>())?;
    m.add(
        "CopiedContainerWarning",
        m.py().get_type::<CopiedContainerWarning>(),
    )?;
    m.add_function(wrap_pyfunction!(unbuilt_names, m)?)?;
    m.add_function(wrap_pyfunction!(unbuilt_hits, m)?)?;
    overrides::register(m)?;
    Ok(())
}
