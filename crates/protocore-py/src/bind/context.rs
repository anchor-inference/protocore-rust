// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of compaction, the carrier, the ledger, the request budget, result
//! eviction and the wire format: the names whose arguments and answers are
//! plain values (strings, numbers, `LoopConstants`, `ToolRoleMap`).
//!
//! A name that takes or returns a message, a block, a `CompactionSourceRef` or
//! an `LLMRequest` waits for the Python objects of those models (the types
//! area); until then the facade keeps its stand-in for it, and the native
//! turn calls the crate's functions directly.

mod carrier;
pub(crate) mod compaction_private;
pub(crate) mod engine_state;
mod history;
mod ledger;
pub(crate) mod models;
mod private;
pub(crate) mod tiers;

use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyList, PyTuple};

use protocore::runtime::context::compaction as cp;
use protocore::runtime::context::ledger as lg;
use protocore::runtime::{request_budget as rb, result_eviction as ev, wire_format as wf};

use super::leaves::add_function;
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const WIRE: &str = "protocore.runtime.wire_format";
const LEDGER: &str = "protocore.runtime.context.ledger";
const COMPACTION: &str = "protocore.runtime.context.compaction";
const BUDGET: &str = "protocore.runtime.request_budget";
const EVICTION: &str = "protocore.runtime.result_eviction";
const RETENTION: &str = "protocore.runtime.tool_image_retention";

/// The names a host's own `tool_names_by_call_id` gave for `history`, when it
/// replaced the one the extension builds in the module `module` of the
/// facade (`monkeypatch.setattr(module, "tool_names_by_call_id", ...)`):
/// the pin looks the function up in its module at every call, so the
/// replacement is what a pass asks. `None` when the module holds the
/// extension's own.
pub(crate) fn replaced_tool_names(
    py: Python<'_>,
    module: &str,
    history: &Bound<'_, PyAny>,
) -> PyResult<Option<std::collections::HashMap<String, String>>> {
    let held = super::leaves::facade_attr(py, module, "tool_names_by_call_id")?;
    let native = py
        .import("sys")?
        .getattr("modules")?
        .get_item("protocore._rs.runtime.result_eviction")?
        .getattr("tool_names_by_call_id")?;
    if held.is(&native) {
        return Ok(None);
    }
    held.call1((history,))?.extract().map(Some)
}

// ---- wire_format -------------------------------------------------------------

/// `wire_format.is_compacted_placeholder(text)`.
#[pyfunction]
#[pyo3(name = "is_compacted_placeholder")]
fn wire_is_compacted_placeholder(text: &str) -> bool {
    wf::is_compacted_placeholder(text)
}

// ---- ledger ------------------------------------------------------------------

/// `extract_identifiers(text, *, from_tool_output)`.
#[pyfunction]
#[pyo3(signature = (text, *, from_tool_output))]
fn extract_identifiers<'py>(
    py: Python<'py>,
    text: &str,
    from_tool_output: bool,
) -> PyResult<Bound<'py, PyList>> {
    let found = lg::extract_identifiers(text, from_tool_output);
    let items = found
        .into_iter()
        .map(|(kind, value)| PyTuple::new(py, [kind.to_string(), value]))
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, items)
}

/// `distinct_lines(text, *, limit)`.
#[pyfunction]
#[pyo3(signature = (text, *, limit))]
fn distinct_lines(text: &str, limit: i64) -> Vec<String> {
    lg::distinct_lines_py(text, limit)
}

// ---- compaction --------------------------------------------------------------

/// `summariser_input_cap(rc)`.
#[pyfunction]
fn summariser_input_cap(rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(cp::summariser_input_cap(&*snapshot_of(rc)?))
}

/// `_wrap_compaction_summary(anchor_key, summary_text, *, attributes="")`.
#[pyfunction]
#[pyo3(name = "_wrap_compaction_summary", signature = (anchor_key, summary_text, *, attributes=""))]
fn wrap_compaction_summary(anchor_key: &str, summary_text: &str, attributes: &str) -> String {
    cp::wrap_compaction_summary(anchor_key, summary_text, attributes)
}

/// `_stable_turn_key(message)`.
#[pyfunction]
#[pyo3(name = "_stable_turn_key")]
fn stable_turn_key(message: &Bound<'_, PyAny>) -> PyResult<String> {
    let message = match crate::types::contracts::types::shared_message(message) {
        Some(shared) => shared,
        None => std::sync::Arc::new(models::core_of::<protocore::contracts::types::Message>(
            message, "Message",
        )?),
    };
    Ok(cp::stable_turn_key(&message))
}

/// `_strip_injection_patterns(text)`.
#[pyfunction]
#[pyo3(name = "_strip_injection_patterns")]
fn strip_injection_patterns(text: &str) -> String {
    cp::strip_injection_patterns(text)
}

// ---- tool_image_retention ----------------------------------------------------

/// `evicted_image_count(total, rc)`.
#[pyfunction]
fn evicted_image_count(total: i64, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(protocore::runtime::tool_image_retention::evicted_image_count(total, &*snapshot_of(rc)?))
}

// ---- request_budget ----------------------------------------------------------

/// `near_limit(estimate, limit, rc)`.
#[pyfunction]
fn near_limit(estimate: i64, limit: i64, rc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(rb::near_limit(estimate, limit, &*snapshot_of(rc)?))
}

/// `worst_case_ratio(rc)`.
#[pyfunction]
fn worst_case_ratio(rc: &Bound<'_, PyAny>) -> PyResult<f64> {
    Ok(rb::worst_case_ratio(&*snapshot_of(rc)?))
}

// ---- result_eviction ---------------------------------------------------------

/// `result_eviction.is_compacted_placeholder(content)`.
#[pyfunction]
#[pyo3(name = "is_compacted_placeholder")]
fn eviction_is_compacted_placeholder(content: &str) -> bool {
    ev::is_compacted_placeholder(content)
}

/// `apply_line_cap(content, max_lines)`.
#[pyfunction]
fn apply_line_cap(content: &str, max_lines: i64) -> String {
    ev::apply_line_cap(content, max_lines)
}

/// `evictable_tool_names(rc, roles=EMPTY_TOOL_ROLE_MAP)`.
#[pyfunction]
#[pyo3(signature = (rc, roles=None))]
fn evictable_tool_names<'py>(
    py: Python<'py>,
    rc: &Bound<'py, PyAny>,
    roles: Option<PyRef<'py, PyToolRoleMap>>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let rc = snapshot_of(rc)?;
    let names = match roles {
        Some(map) => ev::evictable_tool_names(&rc, &map.inner),
        None => ev::evictable_tool_names(&rc, &Default::default()),
    };
    PyFrozenSet::new(py, names)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, WIRE)?;
    add_function(
        &ns,
        WIRE,
        wrap_pyfunction!(wire_is_compacted_placeholder, &ns)?,
    )?;

    carrier::register(m)?;
    history::register(m)?;
    ledger::register(m)?;
    tiers::register(m)?;
    private::register(m)?;
    compaction_private::register(m)?;
    engine_state::register(m.py())?;

    let ns = namespace::module(m, LEDGER)?;
    ns.add("RANK_OPERATOR", lg::RANK_OPERATOR)?;
    ns.add("RANK_STATED", lg::RANK_STATED)?;
    ns.add("RANK_CALL", lg::RANK_CALL)?;
    ns.add("RANK_EARLIER", lg::RANK_EARLIER)?;
    add_function(&ns, LEDGER, wrap_pyfunction!(extract_identifiers, &ns)?)?;
    add_function(&ns, LEDGER, wrap_pyfunction!(distinct_lines, &ns)?)?;

    let ns = namespace::module(m, COMPACTION)?;
    ns.add(
        "COMPACTION_FOLD_METADATA_KEY",
        cp::COMPACTION_FOLD_METADATA_KEY,
    )?;
    ns.add(
        "COMPACTION_FLOOR_METADATA_KEY",
        cp::COMPACTION_FLOOR_METADATA_KEY,
    )?;
    add_function(
        &ns,
        COMPACTION,
        wrap_pyfunction!(summariser_input_cap, &ns)?,
    )?;
    add_function(
        &ns,
        COMPACTION,
        wrap_pyfunction!(strip_injection_patterns, &ns)?,
    )?;
    add_function(
        &ns,
        COMPACTION,
        wrap_pyfunction!(wrap_compaction_summary, &ns)?,
    )?;
    add_function(&ns, COMPACTION, wrap_pyfunction!(stable_turn_key, &ns)?)?;

    let ns = namespace::module(m, RETENTION)?;
    add_function(&ns, RETENTION, wrap_pyfunction!(evicted_image_count, &ns)?)?;

    let ns = namespace::module(m, BUDGET)?;
    add_function(&ns, BUDGET, wrap_pyfunction!(near_limit, &ns)?)?;
    add_function(&ns, BUDGET, wrap_pyfunction!(worst_case_ratio, &ns)?)?;

    let ns = namespace::module(m, EVICTION)?;
    add_function(
        &ns,
        EVICTION,
        wrap_pyfunction!(eviction_is_compacted_placeholder, &ns)?,
    )?;
    add_function(&ns, EVICTION, wrap_pyfunction!(apply_line_cap, &ns)?)?;
    add_function(&ns, EVICTION, wrap_pyfunction!(evictable_tool_names, &ns)?)?;
    Ok(())
}
