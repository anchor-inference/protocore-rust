// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.tools.memory` over `protocore::tools::memory`: the constants,
//! the three input models (the model base over the crate's types, `kind`
//! coalesced on the way in) and the pure helpers. The tools themselves read
//! a `ToolContext` and call an `IMemory`, and wait for those contracts.

use protocore::tools::memory::{self as core, ForgetInput, RecallInput, RememberInput};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyString, PyTuple};
use serde_json::{Map, Value};

use crate::bind::leaves::{add_function, publish_lazy};
use crate::frozen_py_model;
use crate::surface::namespace;

pub(crate) const MODULE: &str = "protocore.tools.memory";

frozen_py_model!(
    PyRememberInput,
    "RememberInput",
    "protocore.tools.memory",
    RememberInput,
    interned = [],
    host = [],
    validate = core::check_remember,
    load = core::load_remember,
);
crate::model_class_meta!(PyRememberInput, "RememberInput");
crate::model_pydantic_schema!(PyRememberInput);

frozen_py_model!(
    PyRecallInput,
    "RecallInput",
    "protocore.tools.memory",
    RecallInput,
    interned = [],
    host = [],
    validate = core::check_recall,
    load = core::load_recall,
);
crate::model_class_meta!(PyRecallInput, "RecallInput");
crate::model_pydantic_schema!(PyRecallInput);

frozen_py_model!(
    PyForgetInput,
    "ForgetInput",
    "protocore.tools.memory",
    ForgetInput,
    interned = [],
    host = [],
    validate = core::check_forget,
);
crate::model_class_meta!(PyForgetInput, "ForgetInput");
crate::model_pydantic_schema!(PyForgetInput);

/// `_normalise_kind(value)`.
#[pyfunction]
fn _normalise_kind(value: Option<&str>) -> Option<String> {
    core::normalise_kind(value)
}

/// `_scannable_strings(values)`: the strings among the values of a mapping,
/// plain ones and those inside a list or a tuple.
#[pyfunction]
fn _scannable_strings<'py>(values: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyList>> {
    let py = values.py();
    let mut map = Map::new();
    for (index, value) in values.values().iter().enumerate() {
        let read = if value.is_instance_of::<PyString>() {
            Value::String(value.extract()?)
        } else if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
            Value::Array(
                value
                    .try_iter()?
                    .filter_map(Result::ok)
                    .filter(|item| item.is_instance_of::<PyString>())
                    .map(|item| item.extract::<String>().map(Value::String))
                    .collect::<PyResult<_>>()?,
            )
        } else {
            Value::Null
        };
        map.insert(index.to_string(), read);
    }
    PyList::new(py, core::scannable_strings(&map))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add("REMEMBER_TOOL_NAME", core::REMEMBER_TOOL_NAME)?;
    ns.add("RECALL_TOOL_NAME", core::RECALL_TOOL_NAME)?;
    ns.add("FORGET_TOOL_NAME", core::FORGET_TOOL_NAME)?;
    ns.add(
        "MEMORY_TOOL_NAMES",
        PyTuple::new(py, core::MEMORY_TOOL_NAMES)?,
    )?;
    ns.add("MEMORY_SCOPE_CONTEXT_KEY", core::MEMORY_SCOPE_CONTEXT_KEY)?;
    ns.add(
        "MEMORY_SCOPE_KEY_CONTEXT_KEY",
        core::MEMORY_SCOPE_KEY_CONTEXT_KEY,
    )?;
    ns.add(
        "MEMORY_ALLOWED_SCOPES_CONTEXT_KEY",
        core::MEMORY_ALLOWED_SCOPES_CONTEXT_KEY,
    )?;
    ns.add(
        "MEMORY_SCOPE_KEYS_CONTEXT_KEY",
        core::MEMORY_SCOPE_KEYS_CONTEXT_KEY,
    )?;
    ns.add(
        "MEMORY_ENABLED_CONTEXT_KEY",
        core::MEMORY_ENABLED_CONTEXT_KEY,
    )?;
    ns.add(
        "MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY",
        core::MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY,
    )?;
    ns.add(
        "MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY",
        core::MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY,
    )?;
    ns.add("TOOL_CALL_ID_CONTEXT_KEY", core::TOOL_CALL_ID_CONTEXT_KEY)?;
    ns.add("REMEMBER_TEXT_MAX_LENGTH", core::REMEMBER_TEXT_MAX_LENGTH)?;
    ns.add("RECALL_QUERY_MAX_LENGTH", core::RECALL_QUERY_MAX_LENGTH)?;
    ns.add("RECALL_DEFAULT_LIMIT", core::RECALL_DEFAULT_LIMIT)?;
    ns.add("RECALL_MAX_LIMIT", core::RECALL_MAX_LIMIT)?;
    ns.add("DEFAULT_MEMORY_KIND", core::DEFAULT_MEMORY_KIND)?;
    ns.add(
        "_EMPTY_ALLOWLIST_FALLBACK",
        PyFrozenSet::new(py, [core::EMPTY_ALLOWLIST_FALLBACK])?,
    )?;
    ns.add("RememberInput", py.get_type::<PyRememberInput>())?;
    ns.add("RecallInput", py.get_type::<PyRecallInput>())?;
    ns.add("ForgetInput", py.get_type::<PyForgetInput>())?;
    add_function(&ns, MODULE, wrap_pyfunction!(_normalise_kind, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_scannable_strings, &ns)?)?;
    super::memory_tools::register(&ns)?;
    publish_lazy(m, MODULE, super::memory_tools::lazy)?;
    Ok(())
}
