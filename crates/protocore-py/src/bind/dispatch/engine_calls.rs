// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_dispatch_tool(engine, tool_call, **options)` and
//! `_replay_recorded_tool_outcomes(engine)` of `protocore.runtime.query`:
//! async generators over the native engine. The crate's coroutine runs as
//! a drive of its own; what it yields goes through the drive to the host,
//! and the generator hands each event on as it arrives.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::types::{SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL, ToolCall};
use protocore::ports::DriveScope;
use protocore::runtime::query::dispatch::{
    DispatchToolOptions, RoundSink, dispatch_tool_with, replay_recorded_tool_outcomes,
};
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

use crate::bind::leaves::add_function;
use crate::compat::convert::model_from_host;
use crate::engine::view::native_engine;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::rt::turn_stream::TurnStream;
use crate::surface::unbuilt::{UnbuiltError, note_unbuilt_hit};

const MODULE: &str = "protocore.runtime.query";

enum Call {
    Dispatch {
        tool_call: ToolCall,
        options: DispatchToolOptions,
    },
    Replay,
}

struct EngineCall {
    engine: QueryEngine,
    call: Option<Call>,
}

fn failure_of(error: TurnError) -> TurnFailure {
    match error {
        TurnError::Port(err) => TurnFailure::Port(err),
        TurnError::Cancelled => TurnFailure::Cancelled,
        TurnError::Closed => TurnFailure::Closed,
        TurnError::Unbuilt { area, what } => TurnFailure::Raise(Box::new(move |_py| {
            note_unbuilt_hit();
            UnbuiltError::new_err(format!(
                "{what} is not built yet: its native translation (area {area}) has not landed \
                 in this wheel"
            ))
        })),
        other => {
            let message = other.to_string();
            TurnFailure::Raise(Box::new(move |_py| {
                pyo3::exceptions::PyRuntimeError::new_err(message)
            }))
        }
    }
}

impl TurnBody for EngineCall {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let EngineCall { engine, call } = *self;
        Box::pin(async move {
            let scope: Arc<dyn DriveScope> = drive.clone();
            let mut cx = engine.call_cx(scope, drive.id());
            let result = match call.expect("an engine call runs once") {
                Call::Dispatch { tool_call, options } => {
                    let mut sink = RoundSink::new();
                    dispatch_tool_with(&engine, &cx, &tool_call, &mut sink, options).await
                }
                Call::Replay => replay_recorded_tool_outcomes(&engine, &mut cx).await,
            };
            result.map(|()| None).map_err(failure_of)
        })
    }
}

/// `async for item in stream`: the native stream as a Python async
/// generator, opened at the first step and closed on every way out.
fn generator(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _engine_events(open_stream):\n    turn = open_stream()\n    try:\n        while True:\n            try:\n                event = await turn.next()\n            except StopAsyncIteration:\n                return\n            yield event\n    finally:\n        await turn.close()\n";
        let module = PyModule::from_code(
            py,
            code,
            c"protocore/runtime/query.py",
            c"protocore._rs._engine_events",
        )?;
        Ok(module.getattr("_engine_events")?.unbind())
    })?;
    Ok(made.bind(py))
}

/// Opens the native stream once, at the generator's first step.
#[pyclass]
struct Opener {
    engine: QueryEngine,
    call: Option<Call>,
}

#[pymethods]
impl Opener {
    fn __call__(&mut self, py: Python<'_>) -> PyResult<Py<TurnStream>> {
        let call = self.call.take();
        Py::new(
            py,
            TurnStream::new(Box::new(EngineCall {
                engine: self.engine.clone(),
                call,
            })),
        )
    }
}

fn open(py: Python<'_>, engine: QueryEngine, call: Call) -> PyResult<Py<PyAny>> {
    let opener = Py::new(
        py,
        Opener {
            engine,
            call: Some(call),
        },
    )?;
    Ok(generator(py)?.call1((opener,))?.unbind())
}

/// `_dispatch_tool(engine, tool_call, *, preapproved=False,
/// synthetic_recovery=False, synthetic_recovery_kind=..., keep_truncated_tail=False)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, *, preapproved=false, synthetic_recovery=false, synthetic_recovery_kind=None, keep_truncated_tail=false))]
fn _dispatch_tool(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    preapproved: bool,
    synthetic_recovery: bool,
    synthetic_recovery_kind: Option<String>,
    keep_truncated_tail: bool,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let tool_call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    let kind = synthetic_recovery_kind
        .unwrap_or_else(|| SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL.to_owned());
    let options = DispatchToolOptions {
        preapproved,
        synthetic_recovery: synthetic_recovery.then_some(kind),
        keep_truncated_tail,
    };
    open(py, native, Call::Dispatch { tool_call, options })
}

/// `_replay_recorded_tool_outcomes(engine)`.
#[pyfunction]
fn _replay_recorded_tool_outcomes(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    open(py, native, Call::Replay)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_dispatch_tool, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_replay_recorded_tool_outcomes, &ns)?,
    )?;
    Ok(())
}
