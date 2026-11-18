// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.tools.tool_search` over `protocore::tools::tool_search`: the
//! constants, `ToolSearchInput` (the model base over the crate's type; a
//! comma-separated `select` is split on the way in) and the pure helpers.
//! The tool itself reads a `ToolContext` and the registry's groups, and
//! waits for those contracts.

use protocore::tools::tool_search::{self as core, ToolSearchInput};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyFrozenSet, PyInt, PyList, PyModule, PySet, PyString, PyTuple};
use serde_json::Value;

use crate::bind::leaves::{add_function, publish_lazy};
use crate::frozen_py_model;
use crate::surface::namespace;

pub(crate) const MODULE: &str = "protocore.tools.tool_search";

frozen_py_model!(
    PyToolSearchInput,
    "ToolSearchInput",
    "protocore.tools.tool_search",
    ToolSearchInput,
    interned = [],
    host = [],
    validate = core::check_input,
    load = core::load_input,
);
crate::model_class_meta!(PyToolSearchInput, "ToolSearchInput");
crate::model_pydantic_schema!(PyToolSearchInput);

/// The strings of a list, tuple, set or frozenset, or `None` for anything else.
fn names_of(raw: &Bound<'_, PyAny>) -> PyResult<Option<Vec<String>>> {
    if !(raw.is_instance_of::<PyList>()
        || raw.is_instance_of::<PyTuple>()
        || raw.is_instance_of::<PySet>()
        || raw.is_instance_of::<PyFrozenSet>())
    {
        return Ok(None);
    }
    let mut names = Vec::new();
    for item in raw.try_iter()? {
        let item = item?;
        if item.is_instance_of::<PyString>() {
            names.push(item.extract()?);
        }
    }
    Ok(Some(names))
}

/// `_loaded_header(loaded, advertised)`.
#[pyfunction]
pub(super) fn _loaded_header(
    loaded: Vec<String>,
    advertised: &Bound<'_, PyAny>,
) -> PyResult<Vec<String>> {
    let advertised = if advertised.is_none() {
        None
    } else {
        Some(names_of(advertised)?.unwrap_or_default())
    };
    Ok(core::loaded_header(&loaded, advertised.as_deref()))
}

/// `_advertised(raw)`.
#[pyfunction]
pub(super) fn _advertised<'py>(
    raw: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyFrozenSet>>> {
    names_of(raw)?
        .map(|names| PyFrozenSet::new(raw.py(), names))
        .transpose()
}

/// `_allowlist(raw)`: as `_advertised`, `None` for an empty set too.
#[pyfunction]
pub(super) fn _allowlist<'py>(
    raw: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyFrozenSet>>> {
    match names_of(raw)? {
        Some(names) if !names.is_empty() => Ok(Some(PyFrozenSet::new(raw.py(), names)?)),
        _ => Ok(None),
    }
}

fn number(value: &Bound<'_, PyAny>) -> PyResult<Value> {
    if value.is_instance_of::<PyBool>() {
        return Ok(Value::Bool(value.extract()?));
    }
    if value.is_instance_of::<PyInt>()
        && let Ok(number) = value.extract::<i64>()
    {
        return Ok(Value::from(number));
    }
    Ok(Value::Null)
}

/// `_positive(value, default)`.
#[pyfunction]
pub(super) fn _positive(value: &Bound<'_, PyAny>, default: i64) -> PyResult<i64> {
    Ok(core::positive(&number(value)?, default))
}

/// `_non_negative(value, default)`.
#[pyfunction]
pub(super) fn _non_negative(value: &Bound<'_, PyAny>, default: i64) -> PyResult<i64> {
    Ok(core::non_negative(&number(value)?, default))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add("TOOL_SEARCH_TOOL_NAME", core::TOOL_SEARCH_TOOL_NAME)?;
    ns.add("SELECT_PREFIX", core::SELECT_PREFIX)?;
    ns.add("GROUP_PREFIX", core::GROUP_PREFIX)?;
    ns.add("_DEFAULT_MAX_RESULTS", core::DEFAULT_MAX_RESULTS)?;
    ns.add("_DEFAULT_AUTOLOAD", core::DEFAULT_AUTOLOAD)?;
    ns.add("_SUGGESTIONS", core::SUGGESTIONS)?;
    ns.add("_SUGGESTION_CUTOFF", core::SUGGESTION_CUTOFF)?;
    ns.add("ToolSearchInput", py.get_type::<PyToolSearchInput>())?;
    for function in [
        wrap_pyfunction!(_loaded_header, &ns)?,
        wrap_pyfunction!(_advertised, &ns)?,
        wrap_pyfunction!(_allowlist, &ns)?,
        wrap_pyfunction!(_positive, &ns)?,
        wrap_pyfunction!(_non_negative, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    super::tool_search_tool::register(&ns)?;
    publish_lazy(m, MODULE, super::tool_search_tool::lazy)?;
    Ok(())
}
