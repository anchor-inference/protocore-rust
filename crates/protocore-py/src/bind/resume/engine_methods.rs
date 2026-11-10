// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The public methods of `QueryEngine` that belong to the resume area, as a
//! method block of their own on the native engine object
//! (`multiple-pymethods`): `snapshot()` and the live queue
//! (`queued`, `queue_input`, `withdraw_queued`, `promote_queued`,
//! `load_queued`, `merge_queued`, `query_engine.py:3164`, `:4362-4419`).
//!
//! Each is a method of the class, so the ordinary lookup finds it before
//! `QueryEngineCore.__getattr__` (the pin-member fallback that raises
//! `UnbuiltError`). The queue methods call the module functions of
//! `protocore.runtime.live_control`, as the pin's methods do; `snapshot()`
//! is the engine's own snapshot seam (the cache the turn's snapshots warm),
//! its payload handed over as a dict.

use protocore::runtime::query_engine::TurnError;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::engine::convert::config_to_native;
use crate::engine::core::QueryEngineCore;
use crate::surface::unbuilt::UnbuiltError;

const LIVE_CONTROL: &str = "protocore.runtime.live_control";

/// A refusal of the crate as the Python error the turn raises for it.
fn turn_error(error: TurnError) -> PyErr {
    match error {
        TurnError::Unbuilt { area, what } => UnbuiltError::new_err(format!(
            "{what} is not built yet: its native translation (area {area}) has not landed in \
             this wheel"
        )),
        TurnError::Admission(e) => PyValueError::new_err(e.to_string()),
        other => PyRuntimeError::new_err(other.to_string()),
    }
}

#[pymethods]
impl QueryEngineCore {
    /// `snapshot()`: the flat payload another process resumes the run from.
    fn snapshot<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let this = slf.get();
        // The config as the host holds it now (`engine.config = replace(...)`).
        this.engine
            .set_config(config_to_native(&slf.as_any().getattr("config")?)?);
        let source = this
            .engine
            .seams()
            .snapshot
            .clone()
            .ok_or_else(|| turn_error(TurnError::unbuilt("resume", "engine.snapshot()")))?;
        let payload = source.snapshot(&this.engine).map_err(turn_error)?;
        Ok(pythonize::pythonize(py, &payload)?)
    }

    /// `queued()`.
    fn queued<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        call(slf, "queued_items", (slf,), None)
    }

    /// `queue_input(kind, text, *, attachments=None, item_id=None)`.
    #[pyo3(signature = (kind, text, *, attachments = None, item_id = None))]
    fn queue_input<'py>(
        slf: &Bound<'py, Self>,
        kind: Bound<'py, PyAny>,
        text: Bound<'py, PyAny>,
        attachments: Option<Bound<'py, PyAny>>,
        item_id: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(slf.py());
        kwargs.set_item("attachments", attachments)?;
        kwargs.set_item("item_id", item_id)?;
        call(slf, "queue_input", (slf, kind, text), Some(&kwargs))
    }

    /// `withdraw_queued(item_id)`.
    fn withdraw_queued<'py>(
        slf: &Bound<'py, Self>,
        item_id: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        call(slf, "withdraw_queued", (slf, item_id), None)
    }

    /// `promote_queued(item_id)`.
    fn promote_queued<'py>(
        slf: &Bound<'py, Self>,
        item_id: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        call(slf, "promote_queued", (slf, item_id), None)
    }

    /// `load_queued(steer, follow_up)`.
    fn load_queued<'py>(
        slf: &Bound<'py, Self>,
        steer: Bound<'py, PyAny>,
        follow_up: Bound<'py, PyAny>,
    ) -> PyResult<()> {
        call(slf, "load_queued", (slf, steer, follow_up), None)?;
        Ok(())
    }

    /// `merge_queued(stored_steer, stored_follow_up)`.
    fn merge_queued<'py>(
        slf: &Bound<'py, Self>,
        stored_steer: Bound<'py, PyAny>,
        stored_follow_up: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        call(
            slf,
            "merge_queued",
            (slf, stored_steer, stored_follow_up),
            None,
        )
    }
}

/// `from protocore.runtime.live_control import <name>; return <name>(...)`.
fn call<'py, A>(
    slf: &Bound<'py, QueryEngineCore>,
    name: &str,
    args: A,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>>
where
    A: pyo3::call::PyCallArgs<'py>,
{
    crate::bind::leaves::facade_attr(slf.py(), LIVE_CONTROL, name)?.call(args, kwargs)
}

pub(super) fn register(_m: &Bound<'_, PyModule>) -> PyResult<()> {
    Ok(())
}
