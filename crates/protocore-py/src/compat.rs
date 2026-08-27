// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use chrono::{DateTime, Datelike, NaiveDateTime, TimeZone, Timelike, Utc};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFloat, PyList, PyModule, PyTuple};
use pythonize::{depythonize, pythonize};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use protocore::constants::MAX_DATA_NESTING_DEPTH;

pub fn pydantic_validation_error(py: Python<'_>, title: &str, message: &str) -> PyErr {
    let result = (|| -> PyResult<PyErr> {
        let pydantic = py.import("pydantic")?;
        let ve = pydantic.getattr("ValidationError")?;
        let line = PyDict::new(py);
        line.set_item("type", "value_error")?;
        line.set_item("loc", PyList::empty(py))?;
        line.set_item("input", py.None())?;
        let ctx = PyDict::new(py);
        ctx.set_item("error", message)?;
        line.set_item("ctx", ctx)?;
        let lines = PyList::new(py, [line])?;
        let exc = ve.call_method1("from_exception_data", (title, lines))?;
        Ok(PyErr::from_value(exc))
    })();
    result.unwrap_or_else(|_| PyValueError::new_err(message.to_string()))
}

pub fn scan_non_finite_py(py: Python<'_>, title: &str, obj: &Bound<'_, PyAny>) -> PyResult<()> {
    scan_non_finite_py_at(py, title, obj, "$", 0)
}

fn scan_non_finite_py_at(
    py: Python<'_>,
    title: &str,
    obj: &Bound<'_, PyAny>,
    path: &str,
    depth: usize,
) -> PyResult<()> {
    if depth >= MAX_DATA_NESTING_DEPTH {
        return Err(pydantic_validation_error(
            py,
            title,
            &format!("nested deeper than {MAX_DATA_NESTING_DEPTH} levels — gave up at {path}"),
        ));
    }
    if obj.is_instance_of::<PyFloat>() {
        let f: f64 = obj.extract()?;
        if !f.is_finite() {
            return Err(pydantic_validation_error(
                py,
                title,
                &format!("may not contain non-finite floats (nan/inf/-inf) — found {f} at {path}"),
            ));
        }
        return Ok(());
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        for (key, value) in dict.iter() {
            let key_s: String = key.str()?.to_string_lossy().into_owned();
            scan_non_finite_py_at(py, title, &value, &format!("{path}.{key_s}"), depth + 1)?;
        }
        return Ok(());
    }
    if let Ok(list) = obj.cast::<PyList>() {
        for (i, value) in list.iter().enumerate() {
            scan_non_finite_py_at(py, title, &value, &format!("{path}[{i}]"), depth + 1)?;
        }
        return Ok(());
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        for (i, value) in tuple.iter().enumerate() {
            scan_non_finite_py_at(py, title, &value, &format!("{path}[{i}]"), depth + 1)?;
        }
    }
    Ok(())
}

pub fn json_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    scan_non_finite_py(obj.py(), "Value", obj)?;
    depythonize(obj).map_err(|e| PyValueError::new_err(e.to_string()))
}

pub fn json_to_py(py: Python<'_>, value: &Value) -> PyResult<Py<PyAny>> {
    Ok(pythonize(py, value)?.unbind())
}

pub fn dump_json<T: Serialize>(value: &T) -> PyResult<String> {
    serde_json::to_string(value).map_err(|e| PyValueError::new_err(e.to_string()))
}

pub fn dump_value<T: Serialize>(value: &T) -> PyResult<Value> {
    serde_json::to_value(value).map_err(|e| PyValueError::new_err(e.to_string()))
}

pub fn load_json<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

pub fn load_value<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// Hand a contract value back as the facade's own class.
///
/// The facade class is resolved at call time and validates the dump, so a
/// caller reads back the native class rather than a mapping, whichever module
/// the value came from.
pub fn wrap_model<T: Serialize>(
    py: Python<'_>,
    module: &str,
    class_name: &str,
    value: &T,
) -> PyResult<Py<PyAny>> {
    let dumped = json_to_py(py, &dump_value(value)?)?;
    Ok(py
        .import(module)?
        .getattr(class_name)?
        .call_method1("model_validate", (dumped,))?
        .unbind())
}

/// Read a contract value off whatever the caller passed.
pub fn read_model<T: DeserializeOwned>(obj: &Bound<'_, PyAny>, title: &str) -> PyResult<T> {
    load_value(py_to_value(obj)?).map_err(|e| pydantic_validation_error(obj.py(), title, &e))
}

pub fn register_submodule<'py>(
    parent: &Bound<'py, PyModule>,
    name: &str,
    qualified: &str,
) -> PyResult<Bound<'py, PyModule>> {
    let py = parent.py();
    let m = PyModule::new(py, name)?;
    parent.add_submodule(&m)?;
    py.import("sys")?
        .getattr("modules")?
        .cast::<PyDict>()?
        .set_item(qualified, &m)?;
    Ok(m)
}

pub fn forbid_extra(py: Python<'_>, title: &str, kwargs: Option<&Bound<'_, PyDict>>, allowed: &[&str]) -> PyResult<()> {
    let Some(kwargs) = kwargs else {
        return Ok(());
    };
    for key in kwargs.keys() {
        let name: String = key.extract()?;
        if !allowed.iter().any(|a| *a == name) {
            return Err(pydantic_validation_error(
                py,
                title,
                &format!("Extra inputs are not permitted [{name}]"),
            ));
        }
    }
    Ok(())
}

/// Merge positional args (in field order) with kwargs; reject extras and duplicates.
pub fn merge_args_kwargs<'py>(
    py: Python<'py>,
    title: &str,
    fields: &[&str],
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyDict>> {
    if args.len() > fields.len() {
        return Err(pydantic_validation_error(
            py,
            title,
            "too many positional arguments",
        ));
    }
    let out = PyDict::new(py);
    for (i, arg) in args.iter().enumerate() {
        out.set_item(fields[i], arg)?;
    }
    if let Some(kw) = kwargs {
        for (k, v) in kw.iter() {
            let name: String = k.extract()?;
            if !fields.iter().any(|f| *f == name) {
                return Err(pydantic_validation_error(
                    py,
                    title,
                    &format!("Extra inputs are not permitted [{name}]"),
                ));
            }
            if out.contains(name.as_str())? {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "got multiple values for argument '{name}'"
                )));
            }
            out.set_item(name, v)?;
        }
    }
    Ok(out)
}

pub fn require_field<'py>(
    py: Python<'py>,
    title: &str,
    fields: &Bound<'py, PyDict>,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    match fields.get_item(name)? {
        Some(v) if !v.is_none() => Ok(v),
        _ => Err(pydantic_validation_error(
            py,
            title,
            &format!("Field required [{name}]"),
        )),
    }
}

pub fn optional_field<'py>(
    fields: &Bound<'py, PyDict>,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    match fields.get_item(name)? {
        Some(v) if !v.is_none() => Ok(Some(v)),
        _ => Ok(None),
    }
}

pub fn extract_f64(v: &Bound<'_, PyAny>) -> PyResult<f64> {
    if let Ok(f) = v.extract::<f64>() {
        return Ok(f);
    }
    Ok(v.extract::<i64>()? as f64)
}

pub fn extract_i64(v: &Bound<'_, PyAny>) -> PyResult<i64> {
    if let Ok(i) = v.extract::<i64>() {
        return Ok(i);
    }
    Ok(v.extract::<f64>()? as i64)
}

pub fn parse_datetime(s: &str) -> Result<DateTime<Utc>, String> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    let trimmed = s.trim_end_matches('Z');
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Ok(Utc.from_utc_datetime(&ndt));
        }
    }
    Err(format!("invalid datetime: {s}"))
}

pub fn extract_datetime(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<DateTime<Utc>> {
    if let Ok(s) = v.extract::<String>() {
        return parse_datetime(&s).map_err(|e| pydantic_validation_error(py, title, &e));
    }
    if v.hasattr("isoformat")? {
        let iso: String = v.call_method0("isoformat")?.extract()?;
        if let Ok(dt) = parse_datetime(&iso) {
            return Ok(dt);
        }
        if let Ok(dt) = parse_datetime(&iso.replace("+00:00", "Z")) {
            return Ok(dt);
        }
    }
    Err(pydantic_validation_error(
        py,
        title,
        "Input should be a valid datetime",
    ))
}

pub fn datetime_to_py(py: Python<'_>, dt: DateTime<Utc>) -> PyResult<Py<PyAny>> {
    let datetime = py.import("datetime")?;
    let cls = datetime.getattr("datetime")?;
    let timezone = datetime.getattr("timezone")?;
    let utc = timezone.getattr("utc")?;
    let micros = dt.timestamp_subsec_micros() % 1_000_000;
    Ok(cls
        .call1((
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            micros,
            utc,
        ))?
        .unbind())
}

pub fn intern_enum_iter<'py>(
    cls: &Bound<'py, pyo3::types::PyType>,
    names: &[&str],
) -> PyResult<Bound<'py, PyAny>> {
    let py = cls.py();
    let members = PyList::empty(py);
    for name in names {
        members.append(cls.getattr(*name)?)?;
    }
    members.call_method0("__iter__")
}

pub fn intern_enum_hash(py: Python<'_>, wire: &str) -> PyResult<isize> {
    pyo3::types::PyString::new(py, wire).hash()
}

pub fn frozen_error(py: Python<'_>, title: &str) -> PyErr {
    pydantic_validation_error(py, title, "Instance is frozen")
}

pub fn forbid_unknown_value_keys(py: Python<'_>, title: &str, value: &Value, allowed: &[&str]) -> PyResult<()> {
    let Some(obj) = value.as_object() else {
        return Ok(());
    };
    for key in obj.keys() {
        if !allowed.iter().any(|a| a == key) {
            return Err(pydantic_validation_error(
                py,
                title,
                &format!("Extra inputs are not permitted [{key}]"),
            ));
        }
    }
    Ok(())
}

/// Convert an arbitrary Python object to JSON.
///
/// The walk is depth-bounded: a container that reaches itself, directly or
/// through a cycle, is unreachable by a plain recursive descent and would
/// otherwise exhaust the native stack and take the interpreter down with it.
/// A caller's input is never allowed to do that, so an over-deep value is
/// refused the way any other invalid input is.
pub fn py_to_value(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    py_to_value_at(obj, "$", 0)
}

fn py_to_value_at(obj: &Bound<'_, PyAny>, path: &str, depth: usize) -> PyResult<Value> {
    if obj.is_none() {
        return Ok(Value::Null);
    }
    if depth >= MAX_DATA_NESTING_DEPTH {
        return Err(pydantic_validation_error(
            obj.py(),
            "Value",
            &format!("nested deeper than {MAX_DATA_NESTING_DEPTH} levels — gave up at {path}"),
        ));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut map = serde_json::Map::new();
        for (k, v) in dict.iter() {
            let key: String = k.extract()?;
            let child = format!("{path}.{key}");
            map.insert(key, py_to_value_at(&v, &child, depth + 1)?);
        }
        return Ok(Value::Object(map));
    }
    if let Ok(list) = obj.cast::<PyList>() {
        let mut arr = Vec::with_capacity(list.len());
        for (i, item) in list.iter().enumerate() {
            arr.push(py_to_value_at(&item, &format!("{path}[{i}]"), depth + 1)?);
        }
        return Ok(Value::Array(arr));
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        let mut arr = Vec::with_capacity(tuple.len());
        for (i, item) in tuple.iter().enumerate() {
            arr.push(py_to_value_at(&item, &format!("{path}[{i}]"), depth + 1)?);
        }
        return Ok(Value::Array(arr));
    }
    if let Ok(b) = obj.extract::<bool>() {
        if obj.is_instance_of::<pyo3::types::PyBool>() {
            return Ok(Value::Bool(b));
        }
    }
    if let Ok(s) = obj.extract::<String>() {
        if obj.is_instance_of::<pyo3::types::PyString>() {
            return Ok(Value::String(s));
        }
    }
    if obj.hasattr("model_dump")? {
        if let Ok(dumped) = obj.call_method0("model_dump") {
            return py_to_value_at(&dumped, path, depth + 1);
        }
    }
    if let Ok(val) = obj.getattr("value") {
        if val.is_instance_of::<pyo3::types::PyString>() {
            if let Ok(s) = val.extract::<String>() {
                return Ok(Value::String(s));
            }
        }
    }
    if let Ok(s) = obj.extract::<String>() {
        return Ok(Value::String(s));
    }
    // A frozen dataclass carries no dump method, so its declared fields are
    // what a value of one is: read them by name rather than refusing the
    // object outright.
    if let Ok(fields) = obj.getattr("__dataclass_fields__")
        && let Ok(names) = fields.try_iter()
    {
        let mut map = serde_json::Map::new();
        for name in names {
            let name: String = name?.extract()?;
            let child = format!("{path}.{name}");
            map.insert(
                name.clone(),
                py_to_value_at(&obj.getattr(name.as_str())?, &child, depth + 1)?,
            );
        }
        if !map.is_empty() {
            return Ok(Value::Object(map));
        }
    }
    json_from_py(obj)
}

pub fn kwargs_to_value(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Value> {
    match kwargs {
        Some(d) => py_to_value(d.as_any()),
        None => Ok(Value::Object(serde_json::Map::new())),
    }
}

/// Resolve an interned member of one of the facade's `StrEnum` classes.
///
/// The facade is imported at call time rather than at module load: the native
/// module is built first and the facade is what imports it.
pub fn facade_member(
    py: Python<'_>,
    module: &str,
    class_name: &str,
    member: &str,
) -> PyResult<Py<PyAny>> {
    Ok(py.import(module)?.getattr(class_name)?.getattr(member)?.unbind())
}

// ---- declared fields ----------------------------------------------------

/// One field a model declares: what it is called, what it is annotated as, and
/// whether a caller has to supply it.
pub(crate) struct ModelFieldSpec {
    pub owner: &'static str,
    pub name: &'static str,
    pub annotation: &'static str,
    pub required: bool,
}

/// What a model says about one of its fields.
///
/// A caller asks a model what it declares in order to decide how to treat a
/// field it did not write itself — which of them are opaque identifiers, say.
/// An extension type has no declaration to read that out of, so the module's
/// own declarations are carried here.
#[pyclass(frozen, name = "FieldInfo", module = "protocore._native.compat")]
pub(crate) struct PyModelFieldInfo {
    annotation: &'static str,
    required: bool,
}

#[pymethods]
impl PyModelFieldInfo {
    /// The annotation, as the type itself where that type is a builtin.
    ///
    /// A caller comparing against `str` is asking whether the field is opaque
    /// text, and the comparison it writes is an identity one, so the builtin
    /// itself is what comes back. An annotation with more shape than a builtin
    /// has — a mapping of one thing to another, a union — comes back as the
    /// text it was written as: it is not that builtin, which is the answer such
    /// a caller needs, and it still says what the field is.
    #[getter]
    fn annotation(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let builtins = py.import("builtins")?;
        let name = match self.annotation {
            "str" => "str",
            "int" => "int",
            "float" => "float",
            "bool" | "StrictBool" => "bool",
            "bytes" => "bytes",
            _ => return Ok(self.annotation.into_pyobject(py)?.into_any().unbind()),
        };
        Ok(builtins.getattr(name)?.unbind())
    }

    /// The annotation exactly as the module wrote it.
    #[getter]
    fn annotation_text(&self) -> &'static str {
        self.annotation
    }

    fn is_required(&self) -> bool {
        self.required
    }

    fn __repr__(&self) -> String {
        format!(
            "FieldInfo(annotation={}, required={})",
            self.annotation,
            if self.required { "True" } else { "False" }
        )
    }
}

/// What one model declares, in the order it declared it.
pub(crate) fn declared_fields(
    py: Python<'_>,
    specs: &'static [ModelFieldSpec],
    owner: &str,
) -> PyResult<Py<PyDict>> {
    let out = PyDict::new(py);
    for spec in specs.iter().filter(|spec| spec.owner == owner) {
        out.set_item(
            spec.name,
            Py::new(
                py,
                PyModelFieldInfo {
                    annotation: spec.annotation,
                    required: spec.required,
                },
            )?,
        )?;
    }
    Ok(out.unbind())
}
