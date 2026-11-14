// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Errors whose text the interpreter writes, raised by the interpreter.
//!
//! Where the pin fails with an error of CPython itself - a `super()` call
//! that does not apply, an `await` of something that is not awaitable, a
//! keyword the signature does not have, a value that cannot be a set
//! element, a division by zero - the native code does not spell the message:
//! the wording changes between versions (3.13 rewrote the `super()` error
//! and added "Did you mean" to an unexpected keyword, 3.14 rewrote the
//! `await` error and the division and set/dict-key ones). Each function here
//! makes the interpreter fail the same operation and returns what it raised,
//! so the text is the running interpreter's on every version. These are
//! paths of a failure only; nothing on a turn's path calls them.

use std::ffi::CString;

use pyo3::exceptions::{PySystemError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFloat, PyFrozenSet, PyList};

/// The operations, failed in Python. Every function returns the exception
/// the operation raised, or `None` when it did not fail.
const HELPER: &std::ffi::CStr = c"import inspect


def _caught(call, *args, **kwargs):
    try:
        call(*args, **kwargs)
    except BaseException as error:
        return error
    return None


async def _await(obj):
    await obj


def await_error(obj):
    # An awaitable is never driven here: its stand-in, an instance of a
    # class of the same name, is what is awaited.
    if inspect.isawaitable(obj):
        obj = type(type(obj).__name__, (), {})()
    coroutine = _await(obj)
    try:
        coroutine.send(None)
    except BaseException as error:
        return error
    finally:
        coroutine.close()
    return None


def super_error(type_name, obj_type_name):
    owner = type(type_name, (), {})
    other = type(obj_type_name, (), {})
    return _caught(super, owner, other())


def unhashable_error(type_name):
    return _caught(hash, type(type_name, (), {'__hash__': None})())


def slots_setattr_error(type_name, name, delete):
    obj = type(type_name, (), {'__slots__': ()})()
    if delete:
        return _caught(object.__delattr__, obj, name)
    return _caught(object.__setattr__, obj, name, None)


def unexpected_keyword_error(qualname, params, key):
    if not all(isinstance(p, str) and p.isidentifier() for p in params):
        raise ValueError(f'not parameter names: {params!r}')
    namespace = {}
    keywords = ('*, ' + ''.join(f'{p}=None, ' for p in params)) if params else ''
    exec('def f(' + keywords + '): pass', namespace)
    function = namespace['f']
    function.__name__ = qualname.rpartition('.')[2]
    function.__qualname__ = qualname
    return _caught(function, **{key: None})
";

fn helper<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    static CELL: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
    let module = CELL.get_or_try_init(py, || -> PyResult<Py<PyModule>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = CString::new(file).map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(PyModule::from_code(py, HELPER, &file, c"protocore._rs._interpreter")?.unbind())
    })?;
    module.bind(py).getattr(name)
}

/// The exception a helper returned, as the error to raise.
fn raised(what: &str, made: PyResult<Bound<'_, PyAny>>) -> PyErr {
    match made {
        Ok(error) if error.is_none() => {
            PySystemError::new_err(format!("the interpreter did not fail {what}"))
        }
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}

/// The `TypeError` of `await obj` for an object that is not awaitable.
pub(crate) fn await_error(obj: &Bound<'_, PyAny>) -> PyErr {
    let py = obj.py();
    raised(
        "an await",
        helper(py, "await_error").and_then(|f| f.call1((obj,))),
    )
}

/// The `TypeError` of `super(cls, obj)` where `obj` is not an instance of
/// `cls`, the classes named `type_name` and `obj_type_name`: what the
/// `__setattr__` of a frozen `slots=True` dataclass raises for a name that is
/// no field, since `slots=True` rebuilds the class the generated method
/// still names (both names are then the class's).
pub(crate) fn super_error(py: Python<'_>, type_name: &str, obj_type_name: &str) -> PyErr {
    raised(
        "a super() call",
        helper(py, "super_error").and_then(|f| f.call1((type_name, obj_type_name))),
    )
}

/// The `AttributeError` of `object.__setattr__(obj, name, ...)` (or of
/// `object.__delattr__(obj, name)`, `delete`) on an instance of a class
/// named `type_name` that has `__slots__`, none of them `name`, and no
/// `__dict__`.
pub(crate) fn slots_setattr_error(
    py: Python<'_>,
    type_name: &str,
    name: &str,
    delete: bool,
) -> PyErr {
    raised(
        "an assignment",
        helper(py, "slots_setattr_error").and_then(|f| f.call1((type_name, name, delete))),
    )
}

/// The `TypeError` of a call of the function `qualname` with the keyword
/// `key` it does not have. `params` are the names of the function's
/// parameters a keyword may name (none of the positional-only ones, `self`
/// included), in the signature's order: from 3.13 on the interpreter
/// suggests the closest of them.
pub(crate) fn unexpected_keyword<'a>(
    py: Python<'_>,
    qualname: &str,
    params: impl IntoIterator<Item = &'a str>,
    key: &str,
) -> PyErr {
    let made = PyList::new(py, params)
        .and_then(|params| helper(py, "unexpected_keyword_error")?.call1((qualname, params, key)));
    raised("a call with an unknown keyword", made)
}

/// `key in frozenset()`: hashes the key the way a set lookup does, failing
/// for an unhashable one with the interpreter's error of a set element (a
/// `set` is looked up as the `frozenset` of its items, as `in` does; the
/// C API's `PySet_Contains` would refuse it).
pub(crate) fn hash_as_set_element(key: &Bound<'_, PyAny>) -> PyResult<()> {
    PyFrozenSet::empty(key.py())?.as_any().contains(key)?;
    Ok(())
}

/// `key in {}`: hashes the key the way a dict lookup does, failing for an
/// unhashable one with the interpreter's error of a dict key.
pub(crate) fn hash_as_dict_key(key: &Bound<'_, PyAny>) -> PyResult<()> {
    PyDict::new(key.py()).contains(key)?;
    Ok(())
}

/// The `TypeError` of `hash(obj)` for an instance of a class named
/// `type_name` that has no hash (`__hash__ = None`).
pub(crate) fn unhashable(py: Python<'_>, type_name: &str) -> PyErr {
    raised(
        "a hash",
        helper(py, "unhashable_error").and_then(|f| f.call1((type_name,))),
    )
}

/// The `TypeError` of `hash({})`: what hashing a value that holds a `dict`
/// raises.
pub(crate) fn unhashable_dict(py: Python<'_>) -> PyErr {
    match PyDict::new(py).hash() {
        Err(error) => error,
        Ok(_) => PySystemError::new_err("the interpreter hashed a dict"),
    }
}

/// `numerator / 0.0` as the interpreter divides a float: its
/// `ZeroDivisionError`.
pub(crate) fn float_division_by_zero(py: Python<'_>, numerator: f64) -> PyErr {
    match PyFloat::new(py, numerator).div(0.0) {
        Err(error) => error,
        Ok(_) => PySystemError::new_err("the interpreter divided a float by zero"),
    }
}
