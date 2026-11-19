// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A field the reference holds as a canonical JSON object.
//!
//! `RequirementsManifest.requirements` and `EvidenceRecord.metadata` are
//! `Mapping[str, Any]` fields whose validator runs the data through
//! `json.dumps(..., sort_keys=True, allow_nan=False)` and reads it back
//! (`canonical_frozen_object`). So the reference refuses what JSON cannot
//! carry — `NaN`, `Infinity`, a set, a tuple key, an object — with a
//! `ValidationError`, turns a number or `None` used as a key into its text,
//! and holds the keys sorted.
//!
//! The model base does the same wherever a model reads its input — the
//! constructor, `model_validate` and `model_validate_json` — because the
//! Rust document has no `NaN` and would have turned one into `null` without
//! a word. The table below names the fields; the field is then replaced in
//! the input by the canonical object the reference would have held, and a
//! refusal is the reference's own error (type, location and input).

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

/// The model, the field and how the reference names the field in its message.
const FIELDS: &[(&str, &str, &str)] = &[
    ("RequirementsManifest", "requirements", "requirements"),
    ("EvidenceRecord", "metadata", "evidence metadata"),
];

pub(crate) const RECURSION_BUDGET: i64 = 900;

pub(crate) fn too_deep() -> PyErr {
    pyo3::exceptions::PyRecursionError::new_err("maximum recursion depth exceeded")
}

/// Ordinary JSON-compatible containers from frozen data.
pub(crate) fn thaw<'py>(value: &Bound<'py, PyAny>, budget: i64) -> PyResult<Bound<'py, PyAny>> {
    crate::rt::depth::level(value.py(), c" while copying a value", || {
        let py = value.py();
        let mapping = py.import("collections.abc")?.getattr("Mapping")?;
        if value.is_instance(&mapping)? {
            if budget < 1 {
                return Err(too_deep());
            }
            let thawed = PyDict::new(py);
            for pair in value.call_method0("items")?.try_iter()? {
                let (key, item): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair?.extract()?;
                thawed.set_item(key, thaw(&item, budget - 1)?)?;
            }
            return Ok(thawed.into_any());
        }
        if value.is_instance_of::<PyTuple>() {
            if budget < 1 {
                return Err(too_deep());
            }
            let items = PyList::empty(py);
            for item in value.try_iter()? {
                items.append(thaw(&item?, budget - 1)?)?;
            }
            return Ok(items.into_any());
        }
        Ok(value.clone())
    })
}

/// The object `value` reads back as after `json.dumps` with sorted keys and
/// no `NaN`: a `ValueError` saying `label` must be JSON-compatible when it
/// cannot be written.
pub(crate) fn canonical_object<'py>(
    value: &Bound<'py, PyAny>,
    label: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let py = value.py();
    let json = py.import("json")?;
    let attempt = || -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("ensure_ascii", false)?;
        kwargs.set_item("separators", (",", ":"))?;
        kwargs.set_item("sort_keys", true)?;
        kwargs.set_item("allow_nan", false)?;
        json.call_method("dumps", (thaw(value, RECURSION_BUDGET)?,), Some(&kwargs))
    };
    let canonical = match attempt() {
        Ok(text) => text,
        Err(error)
            if error.is_instance_of::<PyTypeError>(py)
                || error.is_instance_of::<PyValueError>(py) =>
        {
            let raised = PyValueError::new_err(format!("{label} must be JSON-compatible"));
            raised.set_cause(py, Some(error));
            return Err(raised);
        }
        Err(error) => return Err(error),
    };
    let restored = json.call_method1("loads", (canonical,))?;
    if !restored.is_instance_of::<PyDict>() {
        return Err(PyValueError::new_err(format!(
            "{label} must be a JSON object"
        )));
    }
    Ok(restored)
}

/// One error line, as `ValidationError.from_exception_data` takes it.
fn line<'py>(
    py: Python<'py>,
    kind: &str,
    loc: Vec<Bound<'py, PyAny>>,
    input: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let line = PyDict::new(py);
    line.set_item("type", kind)?;
    line.set_item("loc", PyTuple::new(py, loc)?)?;
    line.set_item("input", input)?;
    Ok(line)
}

fn raise(py: Python<'_>, title: &str, lines: Vec<Bound<'_, PyDict>>) -> PyErr {
    let built = (|| -> PyResult<PyErr> {
        let exc = py
            .import("pydantic_core")?
            .getattr("ValidationError")?
            .call_method1("from_exception_data", (title, PyList::new(py, lines)?))?;
        Ok(PyErr::from_value(exc))
    })();
    built.unwrap_or_else(|error| error)
}

/// The input with each canonical-object field of `model` replaced by the
/// object the reference holds, or `None` when the model has none (or the
/// input is not a mapping). A field the reference refuses is its
/// `ValidationError`.
pub(crate) fn canonicalise<'py>(
    py: Python<'py>,
    model: &str,
    input: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    // Nearly every model has no such field: one switch on the name.
    if !matches!(model, "RequirementsManifest" | "EvidenceRecord") {
        return Ok(None);
    }
    let mut copy: Option<Bound<'py, PyDict>> = None;
    for (owner, field, label) in FIELDS {
        if *owner != model {
            continue;
        }
        let given = match input.cast::<PyDict>() {
            Ok(dict) => dict.get_item(field)?,
            Err(_) => {
                let mapping = py.import("collections.abc")?.getattr("Mapping")?;
                if !input.is_instance(&mapping)? {
                    return Ok(None);
                }
                if input.call_method1("__contains__", (field,))?.is_truthy()? {
                    Some(input.get_item(field)?)
                } else {
                    None
                }
            }
        };
        let Some(value) = given else { continue };
        let mapping = py.import("collections.abc")?.getattr("Mapping")?;
        if !value.is_instance(&mapping)? {
            return Err(raise(
                py,
                &crate::types::model_input::called_as(model),
                vec![line(
                    py,
                    "dict_type",
                    vec![field.into_pyobject(py)?.into_any()],
                    &value,
                )?],
            ));
        }
        let mut refused = Vec::new();
        for key in value.call_method0("keys")?.try_iter()? {
            let key = key?;
            if !key.is_instance_of::<pyo3::types::PyString>() {
                let at: Bound<'py, PyAny> = if key.is_exact_instance_of::<pyo3::types::PyInt>() {
                    key.clone()
                } else {
                    key.str()?.into_any()
                };
                let at_field = field.into_pyobject(py)?.into_any();
                let marker = "[key]".into_pyobject(py)?.into_any();
                refused.push(line(py, "string_type", vec![at_field, at, marker], &key)?);
            }
        }
        if !refused.is_empty() {
            return Err(raise(
                py,
                &crate::types::model_input::called_as(model),
                refused,
            ));
        }
        let restored = match canonical_object(&value, label) {
            Ok(restored) => restored,
            Err(error) if error.is_instance_of::<PyValueError>(py) => {
                let failed = line(
                    py,
                    "value_error",
                    vec![field.into_pyobject(py)?.into_any()],
                    &value,
                )?;
                let ctx = PyDict::new(py);
                ctx.set_item("error", error.value(py))?;
                failed.set_item("ctx", ctx)?;
                return Err(raise(
                    py,
                    &crate::types::model_input::called_as(model),
                    vec![failed],
                ));
            }
            Err(error) => return Err(error),
        };
        let target = match &copy {
            Some(copy) => copy.clone(),
            None => {
                let fresh = match input.cast::<PyDict>() {
                    Ok(dict) => dict.copy()?,
                    Err(_) => {
                        let fresh = PyDict::new(py);
                        fresh.update(input.cast::<pyo3::types::PyMapping>()?)?;
                        fresh
                    }
                };
                copy = Some(fresh.clone());
                fresh
            }
        };
        target.set_item(field, restored)?;
    }
    Ok(copy)
}
