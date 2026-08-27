// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore._native` — PyO3 extension for the drop-in Python package.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

mod bridge;
mod compat;
mod contracts;
mod coroutine;
mod events;
mod ingress;
mod json_utils;
mod model_catalog;
mod model_meta;
mod runtime;
mod safety;
mod tests_support;
mod tools;

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", protocore::VERSION)?;
    m.add("UPSTREAM_COMMIT", protocore::UPSTREAM_COMMIT)?;
    register_constants(m)?;
    json_utils::register(m)?;
    coroutine::register(m)?;
    contracts::register(m)?;
    events::register(m)?;
    ingress::register(m)?;
    runtime::register(m)?;
    safety::register(m)?;
    tests_support::register(m)?;
    tools::register(m)?;
    // Last, so that every type the modules above published is standing when it
    // is told what its class states about itself.
    model_meta::declare_annotations(m)?;
    Ok(())
}

fn register_constants(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = PyModule::new(py, "constants")?;
    m.add(
        "MAX_TOOL_CALL_ARGUMENT_BYTES",
        protocore::constants::MAX_TOOL_CALL_ARGUMENT_BYTES,
    )?;
    m.add(
        "MAX_ENVELOPE_PAYLOAD_CHARS",
        protocore::constants::MAX_ENVELOPE_PAYLOAD_CHARS,
    )?;
    m.add(
        "MAX_DELEGATE_TASK_CHARS",
        protocore::constants::MAX_DELEGATE_TASK_CHARS,
    )?;
    m.add("MAX_REPORT_EVENTS", protocore::constants::MAX_REPORT_EVENTS)?;
    m.add(
        "MAX_TOOL_CALL_DETAILS",
        protocore::constants::MAX_TOOL_CALL_DETAILS,
    )?;
    m.add(
        "MAX_LLM_CALL_DETAILS",
        protocore::constants::MAX_LLM_CALL_DETAILS,
    )?;
    m.add("MAX_WARNINGS", protocore::constants::MAX_WARNINGS)?;
    m.add(
        "MAX_SUBAGENT_RUNS",
        protocore::constants::MAX_SUBAGENT_RUNS,
    )?;
    m.add("MAX_ARTIFACTS", protocore::constants::MAX_ARTIFACTS)?;
    m.add(
        "MAX_STRUCTURED_JSON_CHARS",
        protocore::constants::MAX_STRUCTURED_JSON_CHARS,
    )?;
    m.add(
        "MAX_DATA_NESTING_DEPTH",
        protocore::constants::MAX_DATA_NESTING_DEPTH,
    )?;
    m.add(
        "PROTOCOL_COMPACTED_TOOL_RESULT_V1",
        protocore::constants::PROTOCOL_COMPACTED_TOOL_RESULT_V1,
    )?;
    m.add("DEFAULT_MODEL", protocore::constants::DEFAULT_MODEL)?;
    m.add("PROTOCOL_VERSION", protocore::constants::PROTOCOL_VERSION)?;
    parent.add_submodule(&m)?;
    py.import("sys")?
        .getattr("modules")?
        .cast::<PyDict>()?
        .set_item("protocore._native.constants", &m)?;
    Ok(())
}


