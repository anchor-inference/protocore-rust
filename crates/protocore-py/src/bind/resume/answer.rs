// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `answer_pending` (`query.py:12761`, `query_engine.py:3122`): the
//! engine's coroutine and the module's function, both the crate's
//! `runtime/query/resume.rs::answer_pending` on the bridge.

use futures::future::BoxFuture;
use protocore::ports::DriveScope;
use protocore::runtime::query::resume::answer_pending;
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

use crate::engine::core::QueryEngineCore;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::surface::unbuilt::UnbuiltError;

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err("answer_pending emits no events"))
}

/// How the crate's refusal reaches the awaiting host.
pub(super) fn failure(error: TurnError) -> TurnFailure {
    match error {
        TurnError::Cancelled => TurnFailure::Cancelled,
        TurnError::Closed => TurnFailure::Closed,
        TurnError::Port(port) => TurnFailure::Port(port),
        TurnError::Unbuilt { area, what } => TurnFailure::Raise(Box::new(move |_py| {
            crate::surface::unbuilt::note_unbuilt_hit();
            UnbuiltError::new_err(format!(
                "{what} is not built yet: its native translation (area {area}) has not landed \
                 in this wheel"
            ))
        })),
        TurnError::InvalidTransition(e) => {
            let (from, to) = (
                e.from_state.as_str().to_string(),
                e.to_state.as_str().to_string(),
            );
            TurnFailure::Raise(Box::new(move |py| match crate::bind::leaves::facade_attr(
                py,
                "protocore.runtime.loop_state",
                "InvalidStateTransitionError",
            )
            .and_then(|class| {
                let state = crate::bind::leaves::facade_attr(
                    py,
                    "protocore.runtime.loop_state",
                    "LoopState",
                )?;
                class.call1((state.call1((from,))?, state.call1((to,))?))
            }) {
                Ok(error) => PyErr::from_value(error),
                Err(error) => error,
            }))
        }
        other => {
            let text = other.to_string();
            TurnFailure::Raise(Box::new(move |_py| PyRuntimeError::new_err(text)))
        }
    }
}

struct Answer {
    engine: QueryEngine,
    tool_call_id: String,
    content: String,
    is_error: bool,
    operator_words: bool,
}

impl TurnBody for Answer {
    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let this = *self;
        Box::pin(async move {
            let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
            let mut cx = this.engine.call_cx(scope, drive.id());
            match answer_pending(
                &this.engine,
                &mut cx,
                &this.tool_call_id,
                &this.content,
                this.is_error,
                this.operator_words,
            )
            .await
            {
                Ok(()) => Ok(None),
                Err(error) => Err(failure(error)),
            }
        })
    }
}

fn awaitable(
    engine: &Bound<'_, QueryEngineCore>,
    tool_call_id: String,
    content: String,
    is_error: bool,
    operator_words: bool,
) -> PyResult<Py<PyAny>> {
    let native = engine.get().engine("answer_pending")?.clone();
    Ok(host_awaitable(
        engine.py(),
        Box::new(Answer {
            engine: native,
            tool_call_id,
            content,
            is_error,
            operator_words,
        }),
    )?
    .into_any())
}

#[pymethods]
impl QueryEngineCore {
    /// `async answer_pending(tool_call_id, content, *, is_error=False,
    /// operator_words=True)` (`query_engine.py:3122`).
    #[pyo3(signature = (tool_call_id, content, *, is_error = false, operator_words = true))]
    fn answer_pending(
        slf: &Bound<'_, Self>,
        tool_call_id: String,
        content: String,
        is_error: bool,
        operator_words: bool,
    ) -> PyResult<Py<PyAny>> {
        awaitable(slf, tool_call_id, content, is_error, operator_words)
    }
}

/// `protocore.runtime.query.answer_pending(engine, tool_call_id, content, *,
/// is_error=False, operator_words=True)`.
#[pyfunction]
#[pyo3(name = "answer_pending", signature = (engine, tool_call_id, content, *, is_error = false, operator_words = true))]
fn answer_pending_fn(
    engine: &Bound<'_, PyAny>,
    tool_call_id: String,
    content: String,
    is_error: bool,
    operator_words: bool,
) -> PyResult<Py<PyAny>> {
    let engine = engine.cast::<QueryEngineCore>()?;
    awaitable(engine, tool_call_id, content, is_error, operator_words)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, "protocore.runtime.query")?;
    ns.add_function(wrap_pyfunction!(answer_pending_fn, &ns)?)?;
    Ok(())
}
