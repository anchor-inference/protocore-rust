// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the effort classifier and the run-settled event keep on the engine,
//! as the pin's `QueryEngine` shows it: the tool-call ledger
//! (`record_tool_call`, `tool_call_ledger`, `tool_call_ledger_truncated`,
//! `query_engine.py:2403-2438`) and the attributes `_classify_reasoning_effort`
//! (`query.py:3098`) and `_maybe_run_settled_event` (`query.py:1230`) read
//! and write, each a slot over the crate engine's state.
//!
//! `_tool_call_ledger` itself is not a slot: the pin's attribute is the
//! list the engine appends to, and a copy handed out here would take an
//! `append` silently.

use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use protocore::runtime::query_engine::QueryEngine;

use crate::engine::core::QueryEngineCore;
use crate::engine::slot_attrs::{self, SlotAttr, SlotGet, SlotSet};

const AREA: &str = "policies";

#[pymethods]
impl QueryEngineCore {
    /// `record_tool_call(name, *, ok)` (`query_engine.py:2421`).
    #[pyo3(signature = (name, *, ok))]
    fn record_tool_call(&self, name: &str, ok: &Bound<'_, PyAny>) -> PyResult<()> {
        let ok = ok.is_truthy()?;
        self.engine("record_tool_call")?.record_tool_call(name, ok);
        Ok(())
    }

    /// `tool_call_ledger` (`:2403`): a copy, one dict per call.
    #[getter]
    fn tool_call_ledger<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyDict>>> {
        self.engine("tool_call_ledger")?
            .tool_call_ledger()
            .into_iter()
            .map(|entry| {
                let dict = PyDict::new(py);
                for (key, value) in entry {
                    dict.set_item(key, crate::types::pydantic::to_py(py, &value)?)?;
                }
                Ok(dict)
            })
            .collect()
    }

    /// `tool_call_ledger_truncated` (`:2412`).
    #[getter]
    fn tool_call_ledger_truncated(&self) -> PyResult<bool> {
        Ok(self
            .engine("tool_call_ledger_truncated")?
            .tool_call_ledger_truncated())
    }
}

fn opt_str(py: Python<'_>, value: Option<String>) -> PyResult<Py<PyAny>> {
    value.into_py_any(py)
}

fn extract_opt_str(value: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if value.is_none() {
        Ok(None)
    } else {
        value.extract()
    }
}

fn get_live(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    opt_str(
        py,
        engine.with_state_host(|s| s.live_reasoning_effort.clone()),
    )
}

fn set_live(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = extract_opt_str(value)?;
    engine.with_state_host(|s| s.live_reasoning_effort = value);
    Ok(())
}

fn get_classified(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    opt_str(
        py,
        engine.with_state_host(|s| s.classified_reasoning_effort.clone()),
    )
}

fn set_classified(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = extract_opt_str(value)?;
    engine.with_state_host(|s| s.classified_reasoning_effort = value);
    Ok(())
}

fn get_classified_flag(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.reasoning_effort_classified)
        .into_py_any(py)
}

fn set_classified_flag(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: bool = value.extract()?;
    engine.with_state_host(|s| s.reasoning_effort_classified = value);
    Ok(())
}

fn get_settled(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.run_settled_emitted)
        .into_py_any(py)
}

fn set_settled(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: bool = value.extract()?;
    engine.with_state_host(|s| s.run_settled_emitted = value);
    Ok(())
}

fn get_ledger_seq(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.tool_call_ledger_seq)
        .into_py_any(py)
}

fn set_ledger_seq(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = crate::engine::slot_attrs::engine_count("_tool_call_ledger_seq", value)?;
    engine.with_state_host(|s| s.tool_call_ledger_seq = value);
    Ok(())
}

fn get_ledger_truncated(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.tool_call_ledger_truncated)
        .into_py_any(py)
}

fn set_ledger_truncated(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: bool = value.extract()?;
    engine.with_state_host(|s| s.tool_call_ledger_truncated = value);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let slots: [(&'static str, SlotGet, SlotSet); 6] = [
        ("_live_reasoning_effort", get_live, set_live),
        (
            "_classified_reasoning_effort",
            get_classified,
            set_classified,
        ),
        (
            "_reasoning_effort_classified",
            get_classified_flag,
            set_classified_flag,
        ),
        ("_run_settled_emitted", get_settled, set_settled),
        ("_tool_call_ledger_seq", get_ledger_seq, set_ledger_seq),
        (
            "_tool_call_ledger_truncated",
            get_ledger_truncated,
            set_ledger_truncated,
        ),
    ];
    for (name, get, set) in slots {
        slot_attrs::register(
            m.py(),
            SlotAttr {
                name,
                area: AREA,
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}
