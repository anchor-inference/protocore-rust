// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_run_compaction(engine, *, force=False, reason="routine",
//! protect_tail_from_index=None)` (`query.py:2856`) of
//! `protocore.runtime.query`: the crate's pass on the wheel's engine
//! (`compaction_round::run_compaction_into`), as an async generator of its
//! events, the way the turn runs it.

use std::sync::Arc;

use futures::future::BoxFuture;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

use protocore::runtime::query_engine::QueryEngine;

use crate::engine::core::QueryEngineCore;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::rt::turn_stream::TurnStream;

/// One pass, as a drive of the engine.
struct Pass {
    engine: QueryEngine,
    force: bool,
    reason: String,
    protect_tail_from_index: Option<i64>,
}

impl TurnBody for Pass {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let Pass {
            engine,
            force,
            reason,
            protect_tail_from_index,
        } = *self;
        Box::pin(async move {
            use protocore::runtime::turn_policies::{DriveSink, PolicyStop};
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = engine.call_cx(scope, drive.id());
            let mut sink = DriveSink::new(&cx);
            match protocore::runtime::query::compaction_round::run_compaction_into(
                &engine,
                &cx,
                force,
                &reason,
                protect_tail_from_index,
                &mut sink,
            )
            .await
            {
                Ok(()) => Ok(None),
                Err(PolicyStop::Closed) => Err(TurnFailure::Closed),
                Err(PolicyStop::Port(err)) => Err(TurnFailure::Port(err)),
            }
        })
    }
}

/// A real async generator over a native stream, closed when it is.
fn events_of(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _run_compaction(turn):\n    try:\n        while True:\n            try:\n                event = await turn.next()\n            except StopAsyncIteration:\n                return\n            yield event\n    finally:\n        await turn.close()\n";
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, code, &file, c"protocore._rs._run_compaction")?;
        Ok(module.getattr("_run_compaction")?.unbind())
    })?;
    Ok(made.bind(py))
}

/// `UnbuiltError` when `protocore.runtime.correctness_bind.fire_lifecycle`
/// is no longer the facade's own: the pin's pass fires `pre_compact` through
/// the module's function, the native pass through the crate's.
fn refuse_replaced_lifecycle(py: Python<'_>) -> PyResult<()> {
    let held = crate::bind::leaves::facade_attr(
        py,
        "protocore.runtime.correctness_bind",
        "fire_lifecycle",
    )?;
    if held.is_instance_of::<crate::surface::unbuilt::Unbuilt>() {
        return Ok(());
    }
    Err(crate::surface::unbuilt::UnbuiltError::new_err(
        "protocore.runtime.correctness_bind.fire_lifecycle replaced while a compaction pass \
         runs is not built yet: the native pass fires its lifecycle coordinates through the \
         crate",
    ))
}

#[pyfunction]
#[pyo3(name = "_run_compaction", signature = (engine, *, force = false, reason = "routine", protect_tail_from_index = None))]
fn run_compaction(
    engine: &Bound<'_, PyAny>,
    force: bool,
    reason: &str,
    protect_tail_from_index: Option<i64>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let core = engine.cast::<QueryEngineCore>()?;
    core.get().refuse_replaced_manager_methods(py)?;
    refuse_replaced_lifecycle(py)?;
    let native = core.get().engine("_run_compaction")?.clone();
    let stream = Py::new(
        py,
        TurnStream::new(Box::new(Pass {
            engine: native,
            force,
            reason: reason.to_owned(),
            protect_tail_from_index,
        })),
    )?;
    Ok(events_of(py)?.call1((stream,))?.unbind())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, "protocore.runtime.query")?;
    ns.add_function(wrap_pyfunction!(run_compaction, &ns)?)?;
    Ok(())
}
