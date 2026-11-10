// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The reasoning controls a length cut overrides, on the native engine:
//! the attributes `_reasoning_recovery_thinking_enabled` and
//! `_reasoning_recovery_effort` (`query_engine.py:1561-1562`) as slots over
//! the crate's `ReasoningRecovery`, and the methods
//! `clear_reasoning_recovery_overrides()` / `reset_reasoning_recovery()`
//! (`:4348`, `:4353`).

use protocore::runtime::query::recovery::{
    ReasoningRecovery, clear_reasoning_recovery_overrides, reasoning_recovery,
    reset_reasoning_recovery, set_reasoning_recovery,
};
use protocore::runtime::query_engine::QueryEngine;
use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;

use crate::engine::core::QueryEngineCore;
use crate::engine::slot_attrs::{self, SlotAttr, SlotGet, SlotSet};

const AREA: &str = "stream";

fn get_thinking(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    reasoning_recovery(engine).thinking_enabled.into_py_any(py)
}

fn set_thinking(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let thinking_enabled: Option<bool> = value.extract()?;
    let current = reasoning_recovery(engine);
    set_reasoning_recovery(
        engine,
        ReasoningRecovery {
            thinking_enabled,
            ..current
        },
    );
    Ok(())
}

fn get_effort(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    reasoning_recovery(engine).effort.into_py_any(py)
}

fn set_effort(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let effort: Option<String> = value.extract()?;
    let current = reasoning_recovery(engine);
    set_reasoning_recovery(engine, ReasoningRecovery { effort, ..current });
    Ok(())
}

#[pymethods]
impl QueryEngineCore {
    /// `clear_reasoning_recovery_overrides()`: drop the temporary controls
    /// without refunding the retry budget.
    fn clear_reasoning_recovery_overrides(slf: &Bound<'_, Self>) -> PyResult<()> {
        clear_reasoning_recovery_overrides(slf.get().engine("clear_reasoning_recovery_overrides")?);
        Ok(())
    }

    /// `reset_reasoning_recovery()`: clear the temporary controls and start
    /// a fresh retry budget.
    fn reset_reasoning_recovery(slf: &Bound<'_, Self>) -> PyResult<()> {
        reset_reasoning_recovery(slf.get().engine("reset_reasoning_recovery")?);
        Ok(())
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    for (name, get, set) in [
        (
            "_reasoning_recovery_thinking_enabled",
            get_thinking as SlotGet,
            set_thinking as SlotSet,
        ),
        ("_reasoning_recovery_effort", get_effort, set_effort),
    ] {
        slot_attrs::register(
            py,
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
