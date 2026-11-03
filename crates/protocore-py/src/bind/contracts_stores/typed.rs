// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The refusal of a store model as Pydantic words it: one `ValidationError`
//! with a line for each thing wrong (`type`, `loc`, `input`, `ctx`), as the
//! crate's document reading finds them, where the model base alone would
//! raise one `value_error` carrying the whole text.
//!
//! The base asks a model's hooks for the answer to an input its reading
//! refused (`ModelHooks::refused`); a store model answers by reading the same
//! input again as a document, which names every line, and building the error
//! from them. Anything it cannot read that way (a mirrored field holding an
//! object that is not data, text that is not JSON) keeps the base's error.

use protocore::contracts::memory::StoreModel;
use protocore::contracts::types::lax::document;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};
use serde_json::{Map, Value};

use crate::types::model::{ModelInput, split_host_mirrored};
use crate::types::pydantic::json_to_py;

/// The `ValidationError` for `input` read as the store model `T`, or
/// `fallback` when the input does not read as a document or reads cleanly.
pub(crate) fn refusal<T: StoreModel>(
    py: Python<'_>,
    title: &str,
    mirror: &[&str],
    input: ModelInput<'_, '_>,
    fallback: PyErr,
) -> PyErr {
    // The base refuses an input of the wrong kind ahead of the document (a
    // list, text, an object of another model: `model_type`), with the lines
    // Pydantic words; only its catch-all `value_error` for the whole document
    // is this reading's to improve.
    if refused_by_the_base(py, &fallback) {
        return fallback;
    }
    let document = match input {
        ModelInput::Python(None) => Value::Object(Map::new()),
        ModelInput::Python(Some(given)) => {
            match split_host_mirrored(py, title, &[], mirror, Some(given)) {
                Ok((document, _)) => document,
                Err(_) => return fallback,
            }
        }
        ModelInput::Json(text) => match serde_json::from_str(text) {
            Ok(document) => document,
            Err(error) => {
                return json_invalid(py, title, text, &error.to_string()).unwrap_or(fallback);
            }
        },
    };
    let json_mode = matches!(input, ModelInput::Json(_));
    let original = match input {
        ModelInput::Python(Some(given)) => Some(given.clone()),
        _ => None,
    };
    let Err(refused) = document::validate::<T>(&document) else {
        return fallback;
    };
    build(
        py,
        title,
        &refused.errors_value(),
        json_mode,
        original.as_ref(),
    )
    .unwrap_or(fallback)
}

fn build<'py>(
    py: Python<'py>,
    title: &str,
    lines: &Value,
    json_mode: bool,
    original: Option<&Bound<'py, PyAny>>,
) -> PyResult<PyErr> {
    let made = PyList::empty(py);
    for line in lines.as_array().into_iter().flatten() {
        let entry = PyDict::new(py);
        let kind = line["type"].as_str().unwrap_or("value_error");
        // The crate words a failure as a JSON reading words it; a reading of
        // Python objects says "a valid dictionary" where JSON says "an
        // object", which Pydantic derives from the type alone, so only a JSON
        // reading carries its own words.
        if json_mode && matches!(kind, "dict_type" | "model_type" | "list_type") {
            let context = match line.get("ctx") {
                Some(ctx) => json_to_py(py, ctx)?,
                None => py.None(),
            };
            let custom = py
                .import("pydantic_core")?
                .getattr("PydanticCustomError")?
                .call1((kind, line["msg"].as_str().unwrap_or_default(), context))?;
            entry.set_item("type", custom)?;
        } else {
            entry.set_item("type", kind)?;
        }
        let loc: Vec<Py<PyAny>> = line["loc"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| json_to_py(py, item))
            .collect::<PyResult<_>>()?;
        entry.set_item("loc", PyTuple::new(py, loc)?)?;
        // The value that was refused is the caller's own object, found by
        // following the location through what was given; a JSON reading
        // hands back what the text held.
        let given = original.and_then(|root| walk(root, &line["loc"]));
        match given {
            Some(found) => entry.set_item("input", found)?,
            None => entry.set_item("input", json_to_py(py, &line["input"])?)?,
        }
        if let Some(ctx) = line.get("ctx") {
            entry.set_item("ctx", json_to_py(py, ctx)?)?;
        }
        made.append(entry)?;
    }
    let exc = py
        .import("pydantic")?
        .getattr("ValidationError")?
        .call_method1("from_exception_data", (title, made))?;
    Ok(PyErr::from_value(exc))
}

/// Whether `err` is a `ValidationError` of lines the base worded itself.
fn refused_by_the_base(py: Python<'_>, err: &PyErr) -> bool {
    let value = err.value(py);
    let Ok(lines) = value.call_method0("errors") else {
        return false;
    };
    let Ok(lines) = lines.cast_into::<PyList>() else {
        return false;
    };
    lines.iter().any(|line| {
        line.get_item("type")
            .and_then(|kind| kind.extract::<String>())
            .is_ok_and(|kind| kind != "value_error")
    })
}

/// What `root` holds at `loc` (field names and list positions), or `None` when
/// the path leaves what was given.
fn walk<'py>(root: &Bound<'py, PyAny>, loc: &Value) -> Option<Bound<'py, PyAny>> {
    let mut at = root.clone();
    for step in loc.as_array()? {
        at = match step {
            Value::String(name) => match at.get_item(name.as_str()) {
                Ok(found) => found,
                Err(_) => at.getattr(name.as_str()).ok()?,
            },
            Value::Number(index) => at.get_item(index.as_u64()?).ok()?,
            _ => return None,
        };
    }
    Some(at)
}

/// What Pydantic raises for text that is not JSON.
fn json_invalid(py: Python<'_>, title: &str, text: &str, error: &str) -> PyResult<PyErr> {
    let entry = PyDict::new(py);
    entry.set_item("type", "json_invalid")?;
    entry.set_item("loc", PyTuple::empty(py))?;
    entry.set_item("input", text)?;
    let ctx = PyDict::new(py);
    ctx.set_item("error", error)?;
    entry.set_item("ctx", ctx)?;
    let exc = py
        .import("pydantic")?
        .getattr("ValidationError")?
        .call_method1("from_exception_data", (title, PyList::new(py, [entry])?))?;
    Ok(PyErr::from_value(exc))
}

/// Hooks of a store model: the refusal as [`refusal`] words it.
macro_rules! store_hooks {
    ($hooks:ident, $pystruct:ty, $ty:ty, $title:literal, [$($mirror:literal),*] $(, $extra:item)* $(,)?) => {
        struct $hooks;

        impl $crate::types::model::ModelHooks<$pystruct> for $hooks {
            $($extra)*
            fn refused(
                py: pyo3::Python<'_>,
                input: $crate::types::model::ModelInput<'_, '_>,
                err: pyo3::PyErr,
            ) -> pyo3::PyResult<pyo3::Py<$pystruct>> {
                Err($crate::bind::contracts_stores::typed::refusal::<$ty>(
                    py,
                    $title,
                    &[$($mirror),*],
                    input,
                    err,
                ))
            }
        }
    };
}

pub(crate) use store_hooks;
