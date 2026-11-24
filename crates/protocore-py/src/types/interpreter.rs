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
use pyo3::types::{PyDict, PyFloat, PyFrozenSet, PyList, PyTuple};

/// The operations, failed in Python. Every function returns the exception
/// the operation raised, or `None` when it did not fail.
const HELPER: &std::ffi::CStr = c"import inspect
import re

# Parameter names, each optionally `=None`, with `*` and `/` markers.
_SIGNATURE = re.compile(r'( *([*]{0,2}[A-Za-z_][A-Za-z_0-9]*(=None)?|[*]|/) *(,|$))*')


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


_BINDERS = {}


def call_error(qualname, signature, args, kwargs):
    # A function of the signature, called as the native one was: the
    # interpreter binds the arguments, in its order of checks.
    binder = _BINDERS.get((qualname, signature))
    if binder is None:
        if not _SIGNATURE.fullmatch(signature):
            raise ValueError(f'not a signature of parameter names: {signature!r}')
        namespace = {}
        try:
            exec('def f(' + signature + '): pass', namespace)
        except SyntaxError:
            return None
        binder = namespace['f']
        binder.__name__ = qualname.rpartition('.')[2]
        binder.__qualname__ = qualname
        _BINDERS[(qualname, signature)] = binder
    return _caught(binder, *args, **kwargs)


def no_arguments_error(type_name, args, kwargs):
    return _caught(type(type_name, (), {}), *args, **kwargs)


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

/// The first CPython 3 minor version whose `dataclasses` refuses a name that
/// is no field of a frozen `slots=True` dataclass with `FrozenInstanceError`
/// (the generated method no longer calls `super(cls, self)`, which a
/// `slots=True` class rebuilt, so the call that raised `TypeError` is gone).
const SLOTTED_FROZEN_REFUSES_ALL_MINOR: u32 = 15;

/// What the generated `__setattr__` / `__delattr__` of a frozen dataclass
/// declared with `slots=True` raises for `name`, which is no field of the
/// class `class`: up to CPython 3.14 the `TypeError` of its `super(cls, self)`
/// call ([`super_error`]), from 3.15 `FrozenInstanceError` as for a field.
/// Asked only once an assignment is refused.
pub(crate) fn slotted_unknown_name_error(
    py: Python<'_>,
    class: &str,
    name: &str,
    delete: bool,
) -> PyErr {
    if protocore::runtime::text_analysis::python_minor() < SLOTTED_FROZEN_REFUSES_ALL_MINOR {
        return super_error(py, class, class);
    }
    let verb = if delete { "delete" } else { "assign to" };
    match py
        .import("dataclasses")
        .and_then(|m| m.getattr("FrozenInstanceError"))
        .and_then(|kind| kind.call1((format!("cannot {verb} field '{name}'"),)))
    {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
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

/// The `TypeError` the interpreter raises for a call of a function
/// `qualname` with the parameters `signature` (names, `name=None` for one
/// with a default, `*`, `/`, `*args`, `**kwargs`; a method's `self` first)
/// given `args` and `kwargs` - every check of the binding, in the
/// interpreter's order and words: a positional count (`self` counted, the
/// keyword-only ones given named), every missing name, an unknown or
/// repeated keyword. `None` when the signature takes them (the caller's own
/// check refused what the signature allows). A path of a failure only: a
/// native parser of its own arguments calls it once it has found them wrong.
pub(crate) fn call_error(
    py: Python<'_>,
    qualname: &str,
    signature: &str,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> Option<PyErr> {
    let made = helper(py, "call_error").and_then(|f| {
        f.call1((
            qualname,
            signature,
            args,
            kwargs.map_or_else(|| PyDict::new(py), Bound::clone),
        ))
    });
    match made {
        Ok(error) if error.is_none() => None,
        Ok(error) => Some(PyErr::from_value(error)),
        Err(error) => Some(error),
    }
}

/// Refuse a call of `qualname` that the parameters `signature` (as
/// [`call_error`] takes them) do not bind, with the interpreter's error;
/// a call they bind passes without leaving Rust. For a native function that
/// takes `*args, **kwargs` and reads them itself: called first, it makes the
/// binding the pin's signature's, before any argument is read.
pub(crate) fn check_call(
    py: Python<'_>,
    qualname: &str,
    signature: &str,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<()> {
    if binds(signature, args.len(), kwargs)? {
        return Ok(());
    }
    Err(
        call_error(py, qualname, signature, args, kwargs).unwrap_or_else(|| {
            pyo3::exceptions::PyTypeError::new_err(format!(
                "{qualname}() got arguments it does not take"
            ))
        }),
    )
}

/// [`check_call`] of a method: `args` as given after `self`, which the
/// signature names first.
pub(crate) fn check_method_call(
    py: Python<'_>,
    qualname: &str,
    signature: &str,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<()> {
    if binds(signature, args.len() + 1, kwargs)? {
        return Ok(());
    }
    Err(
        method_call_error(py, qualname, signature, args, kwargs).unwrap_or_else(|| {
            pyo3::exceptions::PyTypeError::new_err(format!(
                "{qualname}() got arguments it does not take"
            ))
        }),
    )
}

/// Whether `signature` binds `positional` positional arguments and the
/// keywords of `kwargs`: the interpreter's rules, decided without it.
fn binds(signature: &str, positional: usize, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<bool> {
    struct Param<'a> {
        name: &'a str,
        required: bool,
        keyword: bool,
        positional_only: bool,
    }
    let mut params: Vec<Param<'_>> = Vec::new();
    let (mut var_positional, mut var_keyword, mut keyword_only) = (false, false, false);
    for raw in signature
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match raw {
            "/" => params.iter_mut().for_each(|p| p.positional_only = true),
            "*" => keyword_only = true,
            _ if raw.starts_with("**") => var_keyword = true,
            _ if raw.starts_with('*') => {
                var_positional = true;
                keyword_only = true;
            }
            _ => {
                let (name, required) = match raw.strip_suffix("=None") {
                    Some(name) => (name.trim(), false),
                    None => (raw, true),
                };
                params.push(Param {
                    name,
                    required,
                    keyword: keyword_only,
                    positional_only: false,
                });
            }
        }
    }
    let slots = params.iter().filter(|p| !p.keyword).count();
    if positional > slots && !var_positional {
        return Ok(false);
    }
    let mut named = vec![false; params.len()];
    if let Some(kwargs) = kwargs {
        for key in kwargs.keys() {
            let key: String = key.extract()?;
            let found = params
                .iter()
                .position(|p| p.name == key && !p.positional_only);
            match found {
                Some(index) => {
                    let by_position = !params[index].keyword && index < positional;
                    if by_position {
                        return Ok(false);
                    }
                    named[index] = true;
                }
                None if var_keyword => {}
                None => return Ok(false),
            }
        }
    }
    Ok(params
        .iter()
        .enumerate()
        .all(|(index, p)| !p.required || named[index] || (!p.keyword && index < positional)))
}

/// [`call_error`] of a method: `args` as given after `self`.
pub(crate) fn method_call_error(
    py: Python<'_>,
    qualname: &str,
    signature: &str,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> Option<PyErr> {
    let mut items = Vec::with_capacity(args.len() + 1);
    items.push(py.None().into_bound(py));
    items.extend(args.iter());
    let with_self = PyTuple::new(py, items);
    match with_self {
        Ok(with_self) => call_error(py, qualname, signature, &with_self, kwargs),
        Err(error) => Some(error),
    }
}

/// Whether the `__init__` an instance of `cls` gets is `object.__init__`:
/// no class of its MRO defines one, so the arguments of the call reach no
/// `__init__` of the host's (and an `object.__new__` refuses them).
pub(crate) fn takes_objects_init(cls: &Bound<'_, pyo3::types::PyType>) -> PyResult<bool> {
    let object = cls.py().get_type::<pyo3::PyAny>();
    Ok(cls.getattr("__init__")?.is(object.getattr("__init__")?))
}

/// The `TypeError` of a call of a class named `type_name` that defines
/// neither `__new__` nor `__init__` with arguments (`X() takes no
/// arguments`); `None` when there are none.
pub(crate) fn no_arguments(
    py: Python<'_>,
    type_name: &str,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> Option<PyErr> {
    let made = helper(py, "no_arguments_error").and_then(|f| {
        f.call1((
            type_name,
            args,
            kwargs.map_or_else(|| PyDict::new(py), Bound::clone),
        ))
    });
    match made {
        Ok(error) if error.is_none() => None,
        Ok(error) => Some(PyErr::from_value(error)),
        Err(error) => Some(error),
    }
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
