// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.step_settings` under the model base, over the crate's
//! (`protocore::contracts::step_settings`).

use crate::bind::leaves::{add_function, facade_attr};
use protocore::contracts::step_settings::StepSettings;
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.step_settings";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyStepSettings,
    "StepSettings",
    "protocore.contracts.step_settings",
    StepSettings,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyStepSettings, "StepSettings");
crate::model_pydantic_schema!(PyStepSettings);

const SETTINGS: [&str; 16] = [
    "model",
    "provider_model",
    "provider_rung",
    "thinking_enabled",
    "reasoning_effort",
    "forced_tool",
    "tool_surface_digest",
    "tool_count",
    "tool_policy_digest",
    "rules_mark",
    "execution_profile",
    "run_mode",
    "max_output_tokens",
    "context_window",
    "max_turns_per_run",
    "tool_timeout_seconds",
];

/// SHA-256 over the settings fields, in their fixed order.
#[pyfunction]
fn _settings_digest(values: &Bound<'_, PyAny>) -> PyResult<String> {
    let py = values.py();
    let listed = pyo3::types::PyList::empty(py);
    for name in SETTINGS {
        listed.append(values.call_method1("get", (name,))?)?;
    }
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("ensure_ascii", false)?;
    kwargs.set_item("separators", (",", ":"))?;
    kwargs.set_item("default", py.get_type::<pyo3::types::PyString>())?;
    let payload = py
        .import("json")?
        .call_method("dumps", (listed,), Some(&kwargs))?;
    py.import("hashlib")?
        .call_method1("sha256", (payload.call_method0("encode")?,))?
        .call_method0("hexdigest")?
        .extract()
}

/// Build a step's record from its values and the record before it.
#[pyfunction]
#[pyo3(signature = (values, *, previous))]
fn settle_step_settings<'py>(
    values: &Bound<'py, PyAny>,
    previous: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::types::{PyDict, PySet};
    let py = values.py();
    let fields = PyDict::new(py);
    for pair in values.call_method0("items")?.try_iter()? {
        let (key, value): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair?.extract()?;
        let skipped = ["digest", "changed", "attempt"]
            .iter()
            .any(|name| key.eq(name).unwrap_or(false));
        if !skipped {
            fields.set_item(key, value)?;
        }
    }
    let class = facade_attr(py, MODULE, "StepSettings")?;
    let draft = class.call((), Some(&fields))?;
    let include = || PySet::new(py, SETTINGS);
    let dump = |model: &Bound<'py, PyAny>| -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("include", include()?)?;
        model.call_method("model_dump", (), Some(&kwargs))
    };
    let current = dump(&draft)?;
    let mut changed: Vec<&str> = Vec::new();
    let mut attempt: Bound<'py, PyAny> = 1_i64.into_pyobject(py)?.into_any();
    if !previous.is_none() {
        let before = dump(previous)?;
        for name in SETTINGS {
            let was = before.call_method1("get", (name,))?;
            let is = current.call_method1("get", (name,))?;
            if was.ne(is)? {
                changed.push(name);
            }
        }
        if previous.getattr("turn_id")?.eq(draft.getattr("turn_id")?)? {
            attempt = previous.getattr("attempt")?.add(1)?;
        }
    }
    let update = PyDict::new(py);
    update.set_item("digest", _settings_digest(&current)?)?;
    update.set_item("changed", pyo3::types::PyTuple::new(py, changed)?)?;
    update.set_item("attempt", attempt)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    draft.call_method("model_copy", (), Some(&kwargs))
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "SETTINGS_FIELDS" => Some(pyo3::types::PyTuple::new(py, SETTINGS)?.into_any().unbind()),
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyStepSettings>()?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_settings_digest, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        pyo3::wrap_pyfunction!(settle_step_settings, &ns)?,
    )?;
    crate::bind::contracts_core::support::chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
