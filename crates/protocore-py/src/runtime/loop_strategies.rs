// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for the deep strategy's plan shape and the reading of one.
//!
//! The stream that elicits a plan belongs to the turn, so the strategy classes
//! themselves are not here yet and this module is not what a facade would
//! re-export.

use pyo3::prelude::*;
use pyo3::types::{PyModule, PyTuple};
use serde_json::{Map, Value};

use protocore::constants::MAX_DATA_NESTING_DEPTH;
use protocore::runtime::loop_strategies as strategies;

use crate::compat::{json_to_py, py_to_value, register_submodule};

fn mapping_of(obj: &Bound<'_, PyAny>) -> PyResult<Option<Map<String, Value>>> {
    if obj.is_none() {
        return Ok(None);
    }
    Ok(match py_to_value(obj)? {
        Value::Object(map) => Some(map),
        _ => None,
    })
}

/// The forced planning tool's schema.
#[pyfunction]
#[pyo3(name = "plan_tool_schema")]
fn plan_tool_schema_py(
    py: Python<'_>,
    surface_names: Vec<String>,
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    json_to_py(
        py,
        &Value::Object(strategies::plan_tool_schema(&surface_names, include_summary)),
    )
}

/// Validate and canonicalise parsed plan arguments against the schema.
#[pyfunction]
#[pyo3(name = "_validated_plan_args")]
fn validated_plan_args_py(
    py: Python<'_>,
    raw_args: Bound<'_, PyAny>,
    surface_names: Vec<String>,
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    let read = mapping_of(&raw_args)?;
    match strategies::validated_plan_args(read.as_ref(), &surface_names, include_summary) {
        None => Ok(py.None()),
        Some(canonical) => json_to_py(py, &Value::Object(canonical)),
    }
}

/// The prompted instruction the no-forced-tool fallback asks the plan with.
#[pyfunction]
#[pyo3(name = "_plan_fallback_instruction")]
fn plan_fallback_instruction_py(surface_names: Vec<String>, include_summary: bool) -> String {
    strategies::plan_fallback_instruction(&surface_names, include_summary)
}

/// Recover a plan object from the model's own text.
#[pyfunction]
#[pyo3(name = "_parse_plan_text")]
fn parse_plan_text_py(py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
    match strategies::parse_plan_text(text, MAX_DATA_NESTING_DEPTH) {
        None => Ok(py.None()),
        Some(parsed) => json_to_py(py, &Value::Object(parsed)),
    }
}

/// The per-call output cap for the planning step.
#[pyfunction]
#[pyo3(name = "_plan_max_tokens_from")]
fn plan_max_tokens_py(window: i64, output_ratio: f64) -> i64 {
    strategies::plan_max_tokens(window, output_ratio)
}

/// The reasoning step one plan produces.
#[pyfunction]
#[pyo3(name = "_reasoning_step_payload_from")]
fn reasoning_step_payload_py(
    py: Python<'_>,
    turn_id: &str,
    plan_args: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let read = mapping_of(&plan_args)?.unwrap_or_default();
    json_to_py(
        py,
        &Value::Object(strategies::reasoning_step_payload(turn_id, &read)),
    )
}

/// The reasoning a recorded planning turn carries, which is never empty.
#[pyfunction]
#[pyo3(name = "_plan_turn_reasoning_from")]
fn plan_turn_reasoning_py(captured: &str, plan_args: Bound<'_, PyAny>) -> PyResult<String> {
    let read = mapping_of(&plan_args)?.unwrap_or_default();
    Ok(strategies::plan_turn_reasoning(captured, &read))
}

/// The strategy a run mode selects.
#[pyfunction]
#[pyo3(name = "_select_strategy_name")]
fn select_strategy_name_py(run_mode: &str) -> &'static str {
    strategies::select_strategy(run_mode)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "loop_strategies",
        "protocore._native.runtime.loop_strategies",
    )?;
    m.add("PLAN_TOOL_NAME", strategies::PLAN_TOOL_NAME)?;
    m.add("PLAN_SUMMARY_MAX_LENGTH", strategies::PLAN_SUMMARY_MAX_LENGTH)?;
    m.add(
        "_DEEP_PLAN_REASONING_ATTR",
        strategies::DEEP_PLAN_REASONING_ATTR,
    )?;
    m.add("_PLAN_RECORDED_RESULT", strategies::PLAN_RECORDED_RESULT)?;
    let formats = PyTuple::new(
        m.py(),
        strategies::PLAN_FALLBACK_RESPONSE_FORMATS
            .iter()
            .map(|format| match format {
                None => Ok(m.py().None()),
                Some(kind) => {
                    let mapping = pyo3::types::PyDict::new(m.py());
                    mapping.set_item("type", *kind)?;
                    Ok(mapping.into_any().unbind())
                }
            })
            .collect::<PyResult<Vec<Py<PyAny>>>>()?,
    )?;
    m.add("_PLAN_FALLBACK_RESPONSE_FORMATS", formats)?;
    m.add_function(wrap_pyfunction!(plan_tool_schema_py, &m)?)?;
    m.add_function(wrap_pyfunction!(validated_plan_args_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_fallback_instruction_py, &m)?)?;
    m.add_function(wrap_pyfunction!(parse_plan_text_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_max_tokens_py, &m)?)?;
    m.add_function(wrap_pyfunction!(reasoning_step_payload_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_turn_reasoning_py, &m)?)?;
    m.add_function(wrap_pyfunction!(select_strategy_name_py, &m)?)?;
    Ok(())
}
