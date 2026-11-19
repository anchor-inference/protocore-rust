// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python values of a render context as template values, and back.
//!
//! `None`, `bool`, `int`, `float`, `str`, `list`, `tuple` and `dict` (the
//! exact types), and the members of `StrEnum` / `IntEnum` and subclasses of
//! `str` / `int` / `float` that behave as their value
//! ([`scalar_of_subclass`]), become the crate's own values, so rendering
//! them takes no call into the interpreter and operators see the value. Anything else stays the Python
//! object it is, behind [`PyHost`]: attribute and item lookups, iteration,
//! `str()`, truthiness and calls go to the object, under the reference
//! sandbox's rules (`SandboxedEnvironment.getattr` / `getitem`,
//! `is_safe_attribute`, `is_safe_callable`, the sandboxed `str.format`).

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use protocore::prompts::{
    HostObject, HostValue, OrderedMap, TemplateError as Error, TemplateErrorKind as ErrorKind,
    Tuple, Value, ValueKind, float_repr, str_repr,
};
use pyo3::exceptions::{PyAttributeError, PyKeyError, PyLookupError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};

use crate::rt::gil::py_enter;

/// Detail prefix of an engine error that stands for a Python exception kept
/// in [`PENDING`].
const PY_ERROR_TAG: &str = "\u{1}PyErr:";
/// Detail prefix of a sandbox violation (`SecurityError`), as the crate's
/// environment reads it.
const SECURITY_TAG: &str = "\u{1}SecurityError:";

thread_local! {
    /// The Python exception a host object raised during the current render;
    /// the reference lets it escape `render` as it is.
    static PENDING: RefCell<Option<PyErr>> = const { RefCell::new(None) };
}

/// Forget an exception left by an earlier render.
pub(crate) fn clear_pending() {
    PENDING.with(|p| p.borrow_mut().take());
}

/// The exception a host object raised during the render, if any.
pub(crate) fn take_pending() -> Option<PyErr> {
    PENDING.with(|p| p.borrow_mut().take())
}

fn keep(err: PyErr) -> Error {
    let message = err.to_string();
    PENDING.with(|p| {
        let mut slot = p.borrow_mut();
        if slot.is_none() {
            *slot = Some(err);
        }
    });
    Error::new(
        ErrorKind::InvalidOperation,
        format!("{PY_ERROR_TAG}{message}"),
    )
}

fn security(message: String) -> Error {
    Error::new(
        ErrorKind::UndefinedError,
        format!("{SECURITY_TAG}{message}"),
    )
}

/// Why a conversion stopped: a Python error, or a container met again on
/// its own way down (it stays a host object, and Python prints the cycle).
enum Stop {
    Py(PyErr),
    Cycle(usize),
    /// An item that becomes its value but has a `repr` of its own (an enum
    /// member): the container that holds it stays the Python object, so
    /// printing it prints the item's `repr`, and its items still convert
    /// when the template takes them out.
    OwnRepr,
}

impl From<PyErr> for Stop {
    fn from(err: PyErr) -> Self {
        Stop::Py(err)
    }
}

/// Names a class body has that say nothing about how its instances behave.
const STRUCTURAL_NAMES: &[&str] = &[
    "__module__",
    "__qualname__",
    "__doc__",
    "__dict__",
    "__weakref__",
    "__slots__",
    "__firstlineno__",
    "__static_attributes__",
    "__orig_bases__",
    "__annotations__",
    "__annotate__",
    // From 3.14 on (PEP 649) the body keeps the function that evaluates its
    // annotations, and the class caches what it returned.
    "__annotate_func__",
    "__annotations_cache__",
    "__type_params__",
];

/// The native scalar an instance of a subclass of `str`, `int` or `float`
/// stands for, when the template cannot tell the two apart by anything but
/// its attributes: a `StrEnum` / `IntEnum` member, a subclass with nothing of
/// its own. Every class between the instance's type and the builtin either
/// comes from `enum` or adds only enum members, enum bookkeeping (`_sunder_`
/// names) and members it takes unchanged from the builtin or from `enum`,
/// and `str()` and `format()` of the instance are those of its value. Then
/// operators, tests, filters, methods and printing are the builtin's, as in
/// Python. Any other subclass (an override, a `(str, Enum)` member that
/// prints as `Color.red`) raises `TypeError`: as a Python object the
/// engine's operators would not see its value, and as its value it would
/// print or answer otherwise - either way a different render, without an
/// error.
///
/// The flag says whether its `repr` differs from its value's.
fn scalar_of_subclass(obj: &Bound<'_, PyAny>) -> PyResult<Option<(Value, bool)>> {
    let py = obj.py();
    if obj.is_instance_of::<PyBool>() {
        return Ok(None);
    }
    let (base, value, plain) = if obj.is_instance_of::<PyString>() {
        let text = obj.cast::<PyString>()?.to_str()?.to_owned();
        let plain = PyString::new(py, &text).into_any();
        (py.get_type::<PyString>(), Value::from(text), plain)
    } else if obj.is_instance_of::<PyInt>() {
        let plain = py.get_type::<PyInt>().call1((obj,))?;
        let value = match (plain.extract::<i64>(), plain.extract::<i128>()) {
            (Ok(i), _) => Value::from(i),
            (_, Ok(i)) => Value::from(i),
            _ => return Ok(None),
        };
        (py.get_type::<PyInt>(), value, plain)
    } else if obj.is_instance_of::<PyFloat>() {
        let plain = py.get_type::<PyFloat>().call1((obj,))?;
        (
            py.get_type::<PyFloat>(),
            Value::from(plain.extract::<f64>()?),
            plain,
        )
    } else {
        return Ok(None);
    };
    let ty = obj.get_type();
    let key = ty.as_ptr() as usize;
    let known = CLASS_CHECKS.with(|c| c.borrow().get(&key).cloned());
    let verdict = match known {
        Some(verdict) => verdict,
        None => {
            let verdict = class_verdict(&ty, &base)?;
            CLASS_CHECKS.with(|c| c.borrow_mut().insert(key, verdict.clone()));
            verdict
        }
    };
    if let Some(why) = verdict {
        return Err(unfaithful(obj, &base, &why));
    }
    let prints_alike = obj.str()?.to_str()? == plain.str()?.to_str()?
        && obj
            .call_method1("__format__", ("",))?
            .eq(plain.call_method1("__format__", ("",))?)?;
    if !prints_alike {
        return Err(unfaithful(obj, &base, "it prints otherwise than its value"));
    }
    let own_repr = obj.repr()?.to_str()? != plain.repr()?.to_str()?;
    Ok(Some((value, own_repr)))
}

thread_local! {
    /// What [`class_verdict`] said of each class during the current render
    /// (cleared by [`begin_render`]): a class does not change while a
    /// template renders.
    static CLASS_CHECKS: RefCell<HashMap<usize, Option<String>>> = RefCell::new(HashMap::new());
}

/// Forget the class checks of an earlier render.
pub(crate) fn begin_render() {
    CLASS_CHECKS.with(|c| c.borrow_mut().clear());
}

/// Why the classes between `ty` and the builtin `base` make its instances
/// other than their value (`None`: nothing of their own).
fn class_verdict(
    ty: &Bound<'_, pyo3::types::PyType>,
    base: &Bound<'_, pyo3::types::PyType>,
) -> PyResult<Option<String>> {
    for cls in ty.mro().iter() {
        if cls.is(base) {
            break;
        }
        let module: String = cls.getattr("__module__")?.extract().unwrap_or_default();
        if module == "enum" {
            continue;
        }
        let namespace = cls.getattr("__dict__")?;
        for item in namespace.call_method0("items")?.try_iter()? {
            let (name, member): (String, Bound<'_, PyAny>) = item?.extract()?;
            if STRUCTURAL_NAMES.contains(&name.as_str())
                || (name.len() > 2
                    && name.starts_with('_')
                    && name.ends_with('_')
                    && !name.starts_with("__"))
                || member.is_instance(ty)?
            {
                continue;
            }
            let inherited = match base.getattr(name.as_str()) {
                Ok(own) => own.is(&member),
                Err(_) => false,
            };
            let from_enum = member
                .getattr("__module__")
                .ok()
                .and_then(|m| m.extract::<String>().ok())
                .is_some_and(|m| m == "enum");
            if !(inherited || from_enum) {
                return Ok(Some(format!("its class defines {name:?}")));
            }
        }
    }
    Ok(None)
}

/// `enum.Enum`.
fn enum_type(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static ENUM: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    Ok(ENUM
        .get_or_try_init(py, || -> PyResult<Py<PyAny>> {
            Ok(py.import("enum")?.getattr("Enum")?.unbind())
        })?
        .bind(py))
}

fn unfaithful(obj: &Bound<'_, PyAny>, base: &Bound<'_, pyo3::types::PyType>, why: &str) -> PyErr {
    let class = obj
        .get_type()
        .qualname()
        .map(|q| q.to_string())
        .unwrap_or_else(|_| "?".to_string());
    let base = base.name().map(|n| n.to_string()).unwrap_or_default();
    PyTypeError::new_err(format!(
        "the native template engine cannot render a {class} ({base} subclass): {why}, \
         so its operators would not answer as Python's; pass {base}(value) or the value's own type"
    ))
}

/// What a value of the render context is, for the template's use of it to
/// decide which form it takes ([`to_value`] or [`form_for`]).
pub(crate) enum Scalar {
    /// Plain data all the way down: it converts one way only.
    Plain,
    /// A member of an enumeration that behaves as its value: natively it is
    /// that value, which has no `.value` or `.name`.
    Member,
    /// A subclass of `str`, `int` or `float` that is not its value (see
    /// [`scalar_of_subclass`]).
    Unfaithful,
    /// A Python object the template reaches as it is, or a list, tuple or
    /// dict that holds one, a member or a subclass that is not its value:
    /// what its attributes, items and iteration hand out converts by how the
    /// template uses them ([`UseTable`]).
    Deep,
}

/// What `obj` is, as [`Scalar`] tells them apart.
pub(crate) fn classify(obj: &Bound<'_, PyAny>) -> PyResult<Scalar> {
    if is_builtin_scalar(obj) {
        return Ok(Scalar::Plain);
    }
    match scalar_of_subclass(obj) {
        Err(_) => return Ok(Scalar::Unfaithful),
        Ok(Some(_)) => {
            let member = obj.is_instance(enum_type(obj.py())?)?;
            return Ok(if member {
                Scalar::Member
            } else {
                Scalar::Plain
            });
        }
        Ok(None) => {}
    }
    Ok(if is_plain(obj, &mut Vec::new())? {
        Scalar::Plain
    } else {
        Scalar::Deep
    })
}

fn is_builtin_scalar(obj: &Bound<'_, PyAny>) -> bool {
    obj.is_none()
        || obj.is_exact_instance_of::<PyString>()
        || obj.is_exact_instance_of::<PyInt>()
        || obj.is_exact_instance_of::<PyBool>()
        || obj.is_exact_instance_of::<PyFloat>()
}

/// Whether `obj` is plain data: builtin scalars, faithful subclasses that are
/// not enumeration members, and exact lists, tuples and dicts of them.
fn is_plain(obj: &Bound<'_, PyAny>, stack: &mut Vec<usize>) -> PyResult<bool> {
    crate::rt::depth::level(obj.py(), c" while reading a template value", || {
        if is_builtin_scalar(obj) {
            return Ok(true);
        }
        let items: Vec<Bound<'_, PyAny>> = if let Ok(list) = obj.cast_exact::<PyList>() {
            list.iter().collect()
        } else if let Ok(tuple) = obj.cast_exact::<PyTuple>() {
            tuple.iter().collect()
        } else if let Ok(dict) = obj.cast_exact::<PyDict>() {
            dict.iter().flat_map(|(k, v)| [k, v]).collect()
        } else {
            return Ok(match scalar_of_subclass(obj) {
                Ok(Some(_)) => !obj.is_instance(enum_type(obj.py())?)?,
                _ => false,
            });
        };
        let id = obj.as_ptr() as usize;
        if stack.contains(&id) {
            return Ok(true);
        }
        stack.push(id);
        let mut plain = true;
        for item in items {
            if !is_plain(&item, stack)? {
                plain = false;
                break;
            }
        }
        stack.pop();
        Ok(plain)
    })
}

/// How a template uses what comes from one origin (a context name, an
/// attribute by name, an item, an iteration, a call): the first use that needs
/// the Python object and the first that needs the value, described for an
/// error message (`prompts/environment.py` reads them; a use the reading cannot
/// follow is both).
#[derive(Debug, Default, Clone)]
pub(crate) struct Uses {
    pub(crate) object: Option<String>,
    pub(crate) value: Option<String>,
}

/// How the template of the current render uses what its context holds and
/// what a Python object of it hands out: by context name, by attribute name,
/// by item, by iteration, by call. `refused` says why the reading cannot tell
/// for any of them; then every value whose form depends on it is refused.
#[derive(Debug, Default, Clone)]
pub(crate) struct UseTable {
    pub(crate) names: HashMap<String, Uses>,
    pub(crate) attrs: HashMap<String, Uses>,
    /// Uses of every attribute (a lookup by a name the reading cannot see).
    pub(crate) any_attr: Option<Uses>,
    pub(crate) item: Option<Uses>,
    pub(crate) iter: Option<Uses>,
    pub(crate) call: Option<Uses>,
    pub(crate) refused: Option<String>,
    /// The first `~` of the template, where it has one (see [`odd_float`]).
    pub(crate) concat: Option<String>,
}

impl UseTable {
    /// Add the uses `origin` (as `prompts/environment.py` names it) has.
    pub(crate) fn insert(&mut self, origin: &str, uses: Uses) {
        if let Some(name) = origin.strip_prefix("name:") {
            self.names.insert(name.to_string(), uses);
        } else if origin == "attr:*" {
            self.any_attr = Some(uses);
        } else if let Some(attr) = origin.strip_prefix("attr:") {
            self.attrs.insert(attr.to_string(), uses);
        } else {
            match origin {
                "item" => self.item = Some(uses),
                "iter" => self.iter = Some(uses),
                "call" => self.call = Some(uses),
                _ => {
                    // An origin this side does not know: nothing it gives can
                    // be trusted to a form.
                    self.refused.get_or_insert_with(|| {
                        format!("the reading names an unknown origin {origin:?}")
                    });
                }
            }
        }
    }

    fn at(&self, key: Key<'_>) -> Option<&Uses> {
        match key {
            Key::Attr(name) => self.any_attr.as_ref().or_else(|| self.attrs.get(name)),
            Key::Item => self.item.as_ref(),
            Key::Iter => self.iter.as_ref(),
            Key::Call => self.call.as_ref(),
        }
    }
}

thread_local! {
    /// The [`UseTable`] of the render running on this thread, when its
    /// context holds something whose form depends on it.
    static USES: RefCell<Option<Arc<UseTable>>> = const { RefCell::new(None) };
}

/// Set (or, with `None`, clear) the [`UseTable`] of the render on this
/// thread; the one it replaces comes back, for a render inside a render to
/// put it back.
pub(crate) fn set_uses(table: Option<Arc<UseTable>>) -> Option<Arc<UseTable>> {
    USES.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), table))
}

/// Whether the engine's `~` would join `value` with other text than
/// Python's `str()` (it writes floats without an exponent and NaN as `NaN`:
/// `1e16`, `1e-05`, `nan`).
pub(crate) fn odd_float(value: f64) -> bool {
    float_repr(value) != Value::from(value).to_string()
}

/// The first float of `obj` (itself, or inside an exact list, tuple or
/// dict of it) that [`odd_float`] says `~` joins otherwise than Python.
pub(crate) fn find_odd_float(obj: &Bound<'_, PyAny>, depth: usize) -> Option<f64> {
    if obj.is_exact_instance_of::<PyFloat>() {
        return obj.extract::<f64>().ok().filter(|f| odd_float(*f));
    }
    if depth >= ODD_FLOAT_DEPTH {
        return None;
    }
    if let Ok(list) = obj.cast_exact::<PyList>() {
        return list
            .iter()
            .find_map(|item| find_odd_float(&item, depth + 1));
    }
    if let Ok(tuple) = obj.cast_exact::<PyTuple>() {
        return tuple
            .iter()
            .find_map(|item| find_odd_float(&item, depth + 1));
    }
    if let Ok(dict) = obj.cast_exact::<PyDict>() {
        return dict.iter().find_map(|(k, v)| {
            find_odd_float(&k, depth + 1).or_else(|| find_odd_float(&v, depth + 1))
        });
    }
    None
}

/// How deep [`find_odd_float`] looks into containers (a cycle stops there).
const ODD_FLOAT_DEPTH: usize = 64;

/// The refusal of a float `~` would join otherwise than Python.
pub(crate) fn odd_float_error(value: f64, place: &str, concat: &str) -> PyErr {
    PyTypeError::new_err(format!(
        "the native template engine cannot render the float {} ({place}): the template joins values \
         with {concat}, and the engine's ~ writes such a float as {} where Python writes {}; pass the \
         text you want instead",
        float_repr(value),
        Value::from(value),
        float_repr(value)
    ))
}

/// Where a value a Python object hands out comes from.
#[derive(Clone, Copy)]
enum Key<'a> {
    Attr(&'a str),
    Item,
    Iter,
    Call,
}

/// What a value whose form depends on the template becomes, given the uses
/// of the place it comes from (`place`, for the message): `None` when it
/// converts as [`to_value`] converts it.
///
/// A member of an enumeration becomes the Python object when the template
/// needs the object (`.value`, `.name`, a format) and only then; a subclass
/// that is not its value becomes the Python object unless the template uses
/// it as a value. Where neither form answers every use, or the reading could
/// not tell (`refused`), `TypeError` names why.
pub(crate) fn form_for(
    obj: &Bound<'_, PyAny>,
    uses: Option<&Uses>,
    refused: Option<&str>,
    place: &str,
) -> PyResult<Option<Value>> {
    let py = obj.py();
    match scalar_of_subclass(obj) {
        Err(err) => {
            if let Some(why) = refused {
                return Err(PyTypeError::new_err(format!(
                    "{}; it is {place} of a template that cannot be read to see how it uses it: {why}",
                    err.value(py)
                )));
            }
            match uses.and_then(|u| u.value.as_ref()) {
                // Unused, or used only as the object: the Python object.
                None if uses.is_some() => Ok(Some(host(obj)?)),
                None => Ok(None),
                Some(value) => Err(PyTypeError::new_err(format!(
                    "{}; it is {place} the template has {value}",
                    err.value(py)
                ))),
            }
        }
        Ok(Some(_)) if obj.is_instance(enum_type(py)?)? => {
            if let Some(why) = refused {
                return Err(PyTypeError::new_err(format!(
                    "the native template engine cannot render the enumeration member {} it reaches as \
                     {place}: the template cannot be read to see how it uses it: {why}; natively a member \
                     is either its value or the Python object, and neither is known to answer as Python does",
                    obj.repr()?
                )));
            }
            let Some(uses) = uses else {
                return Ok(None);
            };
            match (&uses.object, &uses.value) {
                (None, _) => Ok(None),
                (Some(_), None) => Ok(Some(host(obj)?)),
                (Some(object), Some(value)) => Err(PyTypeError::new_err(format!(
                    "the native template engine cannot render the enumeration member {} it reaches as \
                     {place}: the template has it {object} and {value}; natively a member is either its \
                     value or the Python object, and neither answers both as Python does",
                    obj.repr()?
                ))),
            }
        }
        _ => Ok(None),
    }
}

/// The template value of what a Python object handed out at `key`: the form
/// [`form_for`] picks by the current render's [`UseTable`]. Without a table
/// the value converts as [`to_value`] converts it.
fn to_value_at(obj: &Bound<'_, PyAny>, key: Key<'_>) -> PyResult<Value> {
    if is_builtin_scalar(obj) && !obj.is_exact_instance_of::<PyFloat>() {
        return to_value(obj);
    }
    let Some(table) = USES.with(|slot| slot.borrow().clone()) else {
        return to_value(obj);
    };
    let place = place_of(key);
    if let Some(concat) = &table.concat
        && let Some(odd) = find_odd_float(obj, 0)
    {
        return Err(odd_float_error(odd, &place, concat));
    }
    match form_for(obj, table.at(key), table.refused.as_deref(), &place)? {
        Some(value) => Ok(value),
        None => to_value(obj),
    }
}

fn place_of(key: Key<'_>) -> String {
    match key {
        Key::Attr(name) => format!("attribute {}", str_repr(name)),
        Key::Item => "an item".to_string(),
        Key::Iter => "an iteration".to_string(),
        Key::Call => "the result of a call".to_string(),
    }
}

/// The template value of a Python object.
pub(crate) fn to_value(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    match convert(obj, &mut Vec::new()) {
        Ok(value) => Ok(value),
        Err(Stop::Py(err)) => Err(err),
        Err(Stop::Cycle(_) | Stop::OwnRepr) => host(obj),
    }
}

fn convert(obj: &Bound<'_, PyAny>, stack: &mut Vec<usize>) -> Result<Value, Stop> {
    if obj.is_none() {
        return Ok(Value::from(()));
    }
    if obj.is_exact_instance_of::<PyBool>() {
        return Ok(Value::from(obj.is_truthy()?));
    }
    if obj.is_exact_instance_of::<PyInt>() {
        if let Ok(i) = obj.extract::<i64>() {
            return Ok(Value::from(i));
        }
        if let Ok(i) = obj.extract::<i128>() {
            return Ok(Value::from(i));
        }
        return Ok(host(obj)?);
    }
    if obj.is_exact_instance_of::<PyFloat>() {
        return Ok(Value::from(obj.extract::<f64>()?));
    }
    if obj.is_exact_instance_of::<PyString>() {
        return Ok(Value::from(
            obj.cast::<PyString>().map_err(PyErr::from)?.to_str()?,
        ));
    }
    match scalar_of_subclass(obj) {
        Ok(Some((value, own_repr))) => {
            if own_repr && !stack.is_empty() {
                return Err(Stop::OwnRepr);
            }
            return Ok(value);
        }
        Ok(None) => {}
        // Inside a container of the context: the container stays the
        // Python object (printing it is Python's), and taking the item out
        // raises.
        Err(_) if !stack.is_empty() => return Err(Stop::OwnRepr),
        Err(err) => return Err(Stop::Py(err)),
    }
    let id = obj.as_ptr() as usize;
    let is_container = obj.is_exact_instance_of::<PyList>()
        || obj.is_exact_instance_of::<PyTuple>()
        || obj.is_exact_instance_of::<PyDict>();
    if !is_container {
        return Ok(host(obj)?);
    }
    if stack.contains(&id) {
        return Err(Stop::Cycle(id));
    }
    // A container this deep stays the Python object, as one that holds
    // itself does: the template reads it through the host, as the
    // reference's does, and the native value under the context stays
    // shallow enough to copy and drop on any thread.
    if stack.len() >= protocore::constants::MAX_DATA_NESTING_DEPTH {
        return Ok(host(obj)?);
    }
    stack.push(id);
    let value = convert_container(obj, stack);
    stack.pop();
    match value {
        Err(Stop::Cycle(at)) if at == id => Ok(host(obj)?),
        Err(Stop::OwnRepr) => Ok(host(obj)?),
        other => other,
    }
}

fn convert_container(obj: &Bound<'_, PyAny>, stack: &mut Vec<usize>) -> Result<Value, Stop> {
    crate::rt::depth::level_with(obj.py(), c" while converting a template value", || {
        if let Ok(list) = obj.cast_exact::<PyList>() {
            let mut items = Vec::with_capacity(list.len());
            for item in list.iter() {
                items.push(convert(&item, stack)?);
            }
            return Ok(Value::from(items));
        }
        if let Ok(tuple) = obj.cast_exact::<PyTuple>() {
            let mut items = Vec::with_capacity(tuple.len());
            for item in tuple.iter() {
                items.push(convert(&item, stack)?);
            }
            return Ok(Value::from_object(Tuple::new(items)));
        }
        let dict = obj.cast_exact::<PyDict>().map_err(PyErr::from)?;
        let mut map = OrderedMap::new();
        for (key, item) in dict.iter() {
            map.insert(convert(&key, stack)?, convert(&item, stack)?);
        }
        Ok(map.into_value())
    })
}

fn host(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    let py = obj.py();
    let mapping = obj.is_instance(&py.import("collections.abc")?.getattr("Mapping")?)?;
    let iterable = !obj.is_instance_of::<PyString>()
        && obj.is_instance(&py.import("collections.abc")?.getattr("Iterable")?)?;
    Ok(HostValue::value(Arc::new(PyHost {
        obj: obj.clone().unbind(),
        mapping,
        iterable,
    })))
}

/// The Python object of a template value handed back to Python (an argument
/// of a call).
pub(crate) fn to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    crate::rt::depth::level(py, c" while converting a template value", || {
        if let Some(host) = value.downcast_object_ref::<HostValue>()
            && let Some(own) = host.0.as_any().downcast_ref::<PyHost>()
        {
            return Ok(own.obj.bind(py).clone());
        }
        Ok(match value.kind() {
            ValueKind::Undefined | ValueKind::None => py.None().into_bound(py),
            ValueKind::Bool => PyBool::new(py, value.is_true()).to_owned().into_any(),
            ValueKind::Number => {
                if value.is_integer() {
                    match i64::try_from(value.clone()) {
                        Ok(i) => i.into_pyobject(py)?.into_any(),
                        Err(_) => i128::try_from(value.clone())
                            .map_err(|e| PyTypeError::new_err(e.to_string()))?
                            .into_pyobject(py)?
                            .into_any(),
                    }
                } else {
                    let f = f64::try_from(value.clone())
                        .map_err(|e| PyTypeError::new_err(e.to_string()))?;
                    PyFloat::new(py, f).into_any()
                }
            }
            ValueKind::String => PyString::new(py, value.as_str().unwrap_or_default()).into_any(),
            ValueKind::Bytes => {
                pyo3::types::PyBytes::new(py, value.as_bytes().unwrap_or_default()).into_any()
            }
            ValueKind::Map => {
                let dict = PyDict::new(py);
                for key in value
                    .try_iter()
                    .map_err(|e| PyTypeError::new_err(e.to_string()))?
                {
                    let item = value
                        .get_item(&key)
                        .map_err(|e| PyTypeError::new_err(e.to_string()))?;
                    dict.set_item(to_py(py, &key)?, to_py(py, &item)?)?;
                }
                dict.into_any()
            }
            ValueKind::Seq | ValueKind::Iterable => {
                let items = value
                    .try_iter()
                    .map_err(|e| PyTypeError::new_err(e.to_string()))?
                    .map(|item| to_py(py, &item))
                    .collect::<PyResult<Vec<_>>>()?;
                if value.is_tuple() {
                    PyTuple::new(py, items)?.into_any()
                } else {
                    PyList::new(py, items)?.into_any()
                }
            }
            _ => PyString::new(py, &value.to_string()).into_any(),
        })
    })
}

/// Positional arguments and keyword arguments of a call from a template.
fn call_args<'py>(
    py: Python<'py>,
    args: &[Value],
) -> PyResult<(Bound<'py, PyTuple>, Option<Bound<'py, PyDict>>)> {
    let (positional, kwargs) = match args.last() {
        Some(last) if last.is_kwargs() => (&args[..args.len() - 1], Some(last)),
        _ => (args, None),
    };
    let positional = positional
        .iter()
        .map(|v| to_py(py, v))
        .collect::<PyResult<Vec<_>>>()?;
    let kwargs = match kwargs {
        Some(kwargs) => {
            let dict = PyDict::new(py);
            for key in kwargs
                .try_iter()
                .map_err(|e| PyTypeError::new_err(e.to_string()))?
            {
                let item = kwargs
                    .get_item(&key)
                    .map_err(|e| PyTypeError::new_err(e.to_string()))?;
                dict.set_item(key.as_str().unwrap_or_default(), to_py(py, &item)?)?;
            }
            Some(dict)
        }
        None => None,
    };
    Ok((PyTuple::new(py, positional)?, kwargs))
}

/// A Python object a template reaches as it is.
#[derive(Debug)]
pub(crate) struct PyHost {
    obj: Py<PyAny>,
    mapping: bool,
    iterable: bool,
}

/// Jinja2's `object_type_repr` without the quotes.
fn object_type_name(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    if obj.is_none() {
        return Ok("None".to_string());
    }
    if obj.is(obj.py().Ellipsis()) {
        return Ok("Ellipsis".to_string());
    }
    let cls = obj.get_type();
    let module: String = cls.getattr("__module__")?.extract()?;
    let name: String = cls.getattr("__name__")?.extract()?;
    Ok(if module == "builtins" {
        format!("{name} object")
    } else {
        format!("{module}.{name} object")
    })
}

/// Jinja2's `sandbox.is_internal_attribute` and `is_safe_attribute`.
fn is_safe_attribute(obj: &Bound<'_, PyAny>, attr: &str) -> PyResult<bool> {
    if attr.starts_with('_') {
        return Ok(false);
    }
    let py = obj.py();
    let types = py.import("types")?;
    let is = |name: &str| -> PyResult<bool> { obj.is_instance(&types.getattr(name)?) };
    if obj.is_instance_of::<pyo3::types::PyType>() && attr == "mro" {
        return Ok(false);
    }
    if is("CodeType")? || is("TracebackType")? || is("FrameType")? {
        return Ok(false);
    }
    if is("GeneratorType")? && matches!(attr, "gi_frame" | "gi_code") {
        return Ok(false);
    }
    if is("CoroutineType")? && matches!(attr, "cr_frame" | "cr_code") {
        return Ok(false);
    }
    if is("AsyncGeneratorType")? && matches!(attr, "ag_code" | "ag_frame") {
        return Ok(false);
    }
    Ok(true)
}

/// Jinja2's `sandbox.is_safe_callable`.
fn check_callable(obj: &Bound<'_, PyAny>) -> PyResult<Result<(), Error>> {
    let unsafe_marked = obj
        .getattr("unsafe_callable")
        .is_ok_and(|v| v.is_truthy().unwrap_or(false))
        || obj
            .getattr("alters_data")
            .is_ok_and(|v| v.is_truthy().unwrap_or(false));
    if unsafe_marked {
        return Ok(Err(security(format!(
            "{} is not safely callable",
            obj.repr()?
        ))));
    }
    Ok(Ok(()))
}

/// Jinja2's `SandboxedEnvironment.wrap_str_format`: a bound `format` or
/// `format_map` of a string (a method or a builtin method of that name whose
/// `__self__` is a `str`), as the attribute lookups of the sandbox hand it
/// out — a callable that formats with the sandbox's formatter, never the
/// string's own method.
fn wrap_str_format(value: &Bound<'_, PyAny>) -> PyResult<Option<Value>> {
    let py = value.py();
    let types = py.import("types")?;
    let method = value.is_instance(&types.getattr("MethodType")?)?
        || value.is_instance(&types.getattr("BuiltinMethodType")?)?;
    if !method {
        return Ok(None);
    }
    let name = match value.getattr("__name__") {
        Ok(name) => name,
        Err(_) => return Ok(None),
    };
    let map = match name.extract::<String>().as_deref() {
        Ok("format") => false,
        Ok("format_map") => true,
        _ => return Ok(None),
    };
    let Ok(text) = value.getattr("__self__") else {
        return Ok(None);
    };
    if !text.is_instance_of::<PyString>() {
        return Ok(None);
    }
    // The reference escapes the arguments of a `Markup` string's format; the
    // crate's formatter does not, so that call refuses rather than render
    // something else.
    let markup = match py.import("markupsafe").and_then(|m| m.getattr("Markup")) {
        Ok(markup) => text.is_instance(&markup)?,
        Err(_) => false,
    };
    Ok(Some(HostValue::value(Arc::new(SandboxedFormat {
        text: text.unbind(),
        method: value.clone().unbind(),
        map,
        markup,
    }))))
}

/// The sandbox's replacement for a string's bound `format` / `format_map`.
#[derive(Debug)]
struct SandboxedFormat {
    /// The string the method is bound to.
    text: Py<PyAny>,
    /// The bound method itself (its repr names the function).
    method: Py<PyAny>,
    map: bool,
    markup: bool,
}

impl HostObject for SandboxedFormat {
    fn py_str(&self) -> Result<String, Error> {
        // `functools.update_wrapper` gives the wrapper the method's
        // qualified name; the rest of a function's repr is its address.
        py_enter(|py| {
            let method = self.method.bind(py);
            let qualname: String = method
                .getattr("__qualname__")
                .and_then(|q| q.extract())
                .map_err(keep)?;
            Ok(format!(
                "<function {qualname} at {:#x}>",
                method.as_ptr() as usize
            ))
        })
    }

    fn py_repr(&self) -> Result<String, Error> {
        self.py_str()
    }

    fn type_name(&self) -> String {
        "function object".to_string()
    }

    fn attr(&self, name: &str) -> Result<Option<Value>, Error> {
        // A function's attributes are all dunders: the sandbox refuses the
        // ones it has and finds nothing for the rest. `__wrapped__` is the
        // bound method itself, which the sandbox wraps again before it looks
        // at the name.
        py_enter(|py| {
            if name == "__wrapped__" {
                return Ok(Some(HostValue::value(Arc::new(SandboxedFormat {
                    text: self.text.clone_ref(py),
                    method: self.method.clone_ref(py),
                    map: self.map,
                    markup: self.markup,
                }))));
            }
            let function = py
                .import("types")
                .and_then(|t| t.getattr("FunctionType"))
                .map_err(keep)?;
            let has = name == "__dict__" || function.hasattr(name).map_err(keep)?;
            if has {
                Err(security(format!(
                    "access to attribute {} of 'function' object is unsafe.",
                    str_repr(name)
                )))
            } else {
                Ok(None)
            }
        })
    }

    fn item(&self, key: &Value) -> Result<Option<Value>, Error> {
        match key.as_str() {
            Some(name) => self.attr(name),
            None => Ok(None),
        }
    }

    fn iterate(&self) -> Result<Option<Vec<Value>>, Error> {
        Ok(None)
    }

    fn truthy(&self) -> bool {
        true
    }

    fn call(&self, args: &[Value]) -> Result<Value, Error> {
        if self.markup {
            return Err(security(
                "formatting a Markup string is not supported by the native sandbox".to_string(),
            ));
        }
        let text = py_enter(|py| {
            self.text
                .bind(py)
                .str()
                .and_then(|s| s.to_str().map(str::to_owned))
                .map_err(keep)
        })?;
        let formatted = if self.map {
            protocore::prompts::env::format_map_str(&text, args)?
        } else {
            protocore::prompts::env::format_str(&text, args)?
        };
        // `str_type(vformat(...))`: a subclass of `str` gets its own type back.
        py_enter(|py| {
            let text = self.text.bind(py);
            if text.is_exact_instance_of::<PyString>() {
                return Ok(Value::from(formatted));
            }
            let rv = text.get_type().call1((formatted,)).map_err(keep)?;
            to_value(&rv).map_err(keep)
        })
    }

    fn call_method(&self, method: &str, _args: &[Value]) -> Result<Value, Error> {
        self.attr(method)?;
        Err(Error::new(
            ErrorKind::UndefinedError,
            format!(
                "\u{1}Missing:{} has no attribute {}",
                str_repr(&self.type_name()),
                str_repr(method)
            ),
        ))
    }

    fn is_mapping(&self) -> bool {
        false
    }

    fn is_iterable(&self) -> bool {
        false
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl PyHost {
    /// `SandboxedEnvironment.getattr(obj, name)`: the attribute (when safe),
    /// else the item, else nothing.
    fn sandbox_getattr(&self, name: &str, key: Key<'_>) -> Result<Option<Value>, Error> {
        py_enter(|py| {
            let obj = self.obj.bind(py);
            match obj.getattr(name) {
                Ok(value) => {
                    if let Some(format) = wrap_str_format(&value).map_err(keep)? {
                        return Ok(Some(format));
                    }
                    if is_safe_attribute(obj, name).map_err(keep)? {
                        to_value_at(&value, key).map(Some).map_err(keep)
                    } else {
                        let class = obj.get_type().name().map_err(keep)?.to_string();
                        Err(security(format!(
                            "access to attribute {} of {} object is unsafe.",
                            str_repr(name),
                            str_repr(&class)
                        )))
                    }
                }
                Err(err) if err.is_instance_of::<PyAttributeError>(py) => {
                    match obj.get_item(name) {
                        Ok(value) => to_value_at(&value, key).map(Some).map_err(keep),
                        Err(err)
                            if err.is_instance_of::<PyTypeError>(py)
                                || err.is_instance_of::<PyLookupError>(py) =>
                        {
                            Ok(None)
                        }
                        Err(err) => Err(keep(err)),
                    }
                }
                Err(err) => Err(keep(err)),
            }
        })
    }
}

impl HostObject for PyHost {
    fn py_str(&self) -> Result<String, Error> {
        py_enter(|py| {
            let obj = self.obj.bind(py);
            obj.str()
                .and_then(|s| s.to_str().map(str::to_owned))
                .map_err(keep)
        })
    }

    fn py_repr(&self) -> Result<String, Error> {
        py_enter(|py| {
            let obj = self.obj.bind(py);
            obj.repr()
                .and_then(|s| s.to_str().map(str::to_owned))
                .map_err(keep)
        })
    }

    fn type_name(&self) -> String {
        py_enter(|py| object_type_name(self.obj.bind(py)).unwrap_or_else(|_| "object".to_string()))
    }

    fn attr(&self, name: &str) -> Result<Option<Value>, Error> {
        self.sandbox_getattr(name, Key::Attr(name))
    }

    fn item(&self, key: &Value) -> Result<Option<Value>, Error> {
        let found = py_enter(|py| -> Result<Option<Value>, Error> {
            let obj = self.obj.bind(py);
            let key_obj = to_py(py, key).map_err(keep)?;
            match obj.get_item(&key_obj) {
                Ok(value) => to_value_at(&value, Key::Item).map(Some).map_err(keep),
                Err(err)
                    if err.is_instance_of::<PyTypeError>(py)
                        || err.is_instance_of::<PyLookupError>(py)
                        || err.is_instance_of::<PyKeyError>(py) =>
                {
                    Ok(None)
                }
                Err(err) => Err(keep(err)),
            }
        })?;
        match (found, key.as_str()) {
            (Some(found), _) => Ok(Some(found)),
            (None, Some(name)) => self.sandbox_getattr(name, Key::Item),
            (None, None) => Ok(None),
        }
    }

    fn iterate(&self) -> Result<Option<Vec<Value>>, Error> {
        py_enter(|py| {
            let obj = self.obj.bind(py);
            let Ok(iter) = obj.try_iter() else {
                return Ok(None);
            };
            let mut out = Vec::new();
            for item in iter {
                let item = item.map_err(keep)?;
                out.push(to_value_at(&item, Key::Iter).map_err(keep)?);
            }
            Ok(Some(out))
        })
    }

    fn truthy(&self) -> bool {
        py_enter(|py| match self.obj.bind(py).is_truthy() {
            Ok(truth) => truth,
            Err(err) => {
                keep(err);
                false
            }
        })
    }

    fn call(&self, args: &[Value]) -> Result<Value, Error> {
        py_enter(|py| {
            let obj = self.obj.bind(py);
            check_callable(obj).map_err(keep)??;
            let (positional, kwargs) = call_args(py, args).map_err(keep)?;
            let rv = obj.call(positional, kwargs.as_ref()).map_err(keep)?;
            to_value_at(&rv, Key::Call).map_err(keep)
        })
    }

    fn call_method(&self, method: &str, args: &[Value]) -> Result<Value, Error> {
        // Jinja2 compiles `obj.method(...)` to a sandboxed getattr and a call,
        // so a string's `format` reaches here already wrapped.
        match self.sandbox_getattr(method, Key::Attr(method))? {
            Some(callable) => {
                if let Some(host) = callable.downcast_object_ref::<HostValue>() {
                    host.0.call(args)
                } else {
                    Err(Error::new(
                        ErrorKind::UndefinedError,
                        format!(
                            "\u{1}Missing:{} has no attribute {}",
                            str_repr(&self.type_name()),
                            str_repr(method)
                        ),
                    ))
                }
            }
            None => Err(Error::new(
                ErrorKind::UndefinedError,
                format!(
                    "\u{1}Missing:{} has no attribute {}",
                    str_repr(&self.type_name()),
                    str_repr(method)
                ),
            )),
        }
    }

    fn is_mapping(&self) -> bool {
        self.mapping
    }

    fn is_iterable(&self) -> bool {
        self.iterable
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
