// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.loop_strategies`: the plan tool's name, schema and
//! definition, the prompted-JSON instruction and the tolerant plan parser.
//!
//! The text, the schema and the parsing are the crate's
//! (`protocore::runtime::loop_strategies`); this side reads the Python
//! arguments and builds the Python objects the reference returns.

use protocore::contracts::types::ToolDefinition;
use protocore::ports::PortError;
use protocore::runtime::loop_strategies as strategies;
use pyo3::exceptions::{PyRecursionError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use pythonize::pythonize;

use crate::bind::leaves::add_function;
use crate::compat::convert::model_to_host;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.loop_strategies";

/// `list[str]` of the surface: any `list` of `str`.
fn names_of(surface_names: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    surface_names.extract()
}

/// The OpenAI-style forced `Plan` tool schema.
#[pyfunction]
fn plan_tool_schema<'py>(
    py: Python<'py>,
    surface_names: &Bound<'py, PyAny>,
    include_summary: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let schema = strategies::plan_tool_schema(&names_of(surface_names)?, include_summary);
    Ok(pythonize(py, &schema)?)
}

/// The plan schema as the core `ToolDefinition` an `LLMRequest` carries.
#[pyfunction]
#[pyo3(name = "_plan_tool_definition")]
fn plan_tool_definition(
    py: Python<'_>,
    surface_names: &Bound<'_, PyAny>,
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    let definition: ToolDefinition =
        strategies::plan_tool_definition(&names_of(surface_names)?, include_summary);
    model_to_host(py, "protocore.contracts.types.ToolDefinition", &definition)
}

/// The prompted-JSON plan instruction for the no-forced-tool fallback.
#[pyfunction]
#[pyo3(name = "_plan_fallback_instruction")]
fn plan_fallback_instruction(
    surface_names: &Bound<'_, PyAny>,
    include_summary: bool,
) -> PyResult<String> {
    Ok(strategies::plan_fallback_instruction(
        &names_of(surface_names)?,
        include_summary,
    ))
}

/// The exception a parser error of the crate was, as Python raises it.
fn raised(error: PortError) -> PyErr {
    let raised = error.raised();
    let message = raised.message().to_owned();
    if raised.is_instance("builtins.RecursionError") {
        PyRecursionError::new_err(message)
    } else {
        PyValueError::new_err(message)
    }
}

/// Tolerantly parse a prompted-JSON plan object from model text.
#[pyfunction]
#[pyo3(name = "_parse_plan_text")]
fn parse_plan_text<'py>(py: Python<'py>, text: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    match strategies::parse_plan_text(text).map_err(raised)? {
        None => Ok(None),
        Some(map) => {
            let object = pythonize(py, &map)?;
            Ok(Some(object.cast_into::<PyDict>()?.into_any()))
        }
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("PLAN_TOOL_NAME", strategies::PLAN_TOOL_NAME)?;
    ns.add(
        "PLAN_SUMMARY_MAX_LENGTH",
        strategies::PLAN_SUMMARY_MAX_LENGTH,
    )?;
    ns.add(
        "_DEEP_PLAN_REASONING_ATTR",
        strategies::DEEP_PLAN_REASONING_ATTR,
    )?;
    let formats: Vec<_> = strategies::plan_fallback_response_formats()
        .iter()
        .map(|format| pythonize(ns.py(), format))
        .collect::<Result<_, _>>()?;
    ns.add(
        "_PLAN_FALLBACK_RESPONSE_FORMATS",
        PyTuple::new(ns.py(), formats)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(plan_tool_schema, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(plan_tool_definition, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(plan_fallback_instruction, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(parse_plan_text, &ns)?)?;
    Ok(())
}
