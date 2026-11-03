// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python values of a render context as template values, and back.
//!
//! `None`, `bool`, `int`, `float`, `str`, `list`, `tuple` and `dict` (the
//! exact types, not subclasses) become the crate's own values, so rendering
//! them takes no call into the interpreter. Anything else stays the Python
//! object it is, behind [`PyHost`]: attribute and item lookups, iteration,
//! `str()`, truthiness and calls go to the object, under the reference
//! sandbox's rules (`SandboxedEnvironment.getattr` / `getitem`,
//! `is_safe_attribute`, `is_safe_callable`, the sandboxed `str.format`).

use std::any::Any;
use std::cell::RefCell;
use std::sync::Arc;

use protocore::prompts::{
    HostObject, HostValue, OrderedMap, TemplateError as Error, TemplateErrorKind as ErrorKind,
    Tuple, Value, ValueKind, str_repr,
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
}

impl From<PyErr> for Stop {
    fn from(err: PyErr) -> Self {
        Stop::Py(err)
    }
}

/// The template value of a Python object.
pub(crate) fn to_value(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    match convert(obj, &mut Vec::new()) {
        Ok(value) => Ok(value),
        Err(Stop::Py(err)) => Err(err),
        Err(Stop::Cycle(_)) => host(obj),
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
    stack.push(id);
    let value = convert_container(obj, stack);
    stack.pop();
    match value {
        Err(Stop::Cycle(at)) if at == id => Ok(host(obj)?),
        other => other,
    }
}

fn convert_container(obj: &Bound<'_, PyAny>, stack: &mut Vec<usize>) -> Result<Value, Stop> {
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
    if is("GeneratorType")? && matches!(attr, "gi_frame" | "gi_code" | "gi_yieldfrom") {
        return Ok(false);
    }
    if is("CoroutineType")? && matches!(attr, "cr_frame" | "cr_code" | "cr_await") {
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

impl PyHost {
    /// `SandboxedEnvironment.getattr(obj, name)`: the attribute (when safe),
    /// else the item, else nothing.
    fn sandbox_getattr(&self, name: &str) -> Result<Option<Value>, Error> {
        py_enter(|py| {
            let obj = self.obj.bind(py);
            match obj.getattr(name) {
                Ok(value) => {
                    if is_safe_attribute(obj, name).map_err(keep)? {
                        to_value(&value).map(Some).map_err(keep)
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
                        Ok(value) => to_value(&value).map(Some).map_err(keep),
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
        self.sandbox_getattr(name)
    }

    fn item(&self, key: &Value) -> Result<Option<Value>, Error> {
        let found = py_enter(|py| -> Result<Option<Value>, Error> {
            let obj = self.obj.bind(py);
            let key_obj = to_py(py, key).map_err(keep)?;
            match obj.get_item(&key_obj) {
                Ok(value) => to_value(&value).map(Some).map_err(keep),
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
            (None, Some(name)) => self.sandbox_getattr(name),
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
                out.push(to_value(&item).map_err(keep)?);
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
            to_value(&rv).map_err(keep)
        })
    }

    fn call_method(&self, method: &str, args: &[Value]) -> Result<Value, Error> {
        let is_str = py_enter(|py| self.obj.bind(py).is_instance_of::<PyString>());
        if is_str && matches!(method, "format" | "format_map") {
            // The sandbox formats strings with its own formatter; so does the
            // crate, over the text of the string.
            let text = self.py_str()?;
            return protocore::prompts::env::format_str(&text, args).map(Value::from);
        }
        match self.sandbox_getattr(method)? {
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
