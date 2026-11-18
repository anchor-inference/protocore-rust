// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The async generators of `protocore.runtime.query` that drive part of a
//! turn over a native engine: the crate's function runs as a drive of its
//! own and every event it emits is handed on as the pin's generator yields
//! it (`bind::terminal::engine_gens`).

use protocore::contracts::types::ToolCall;
use protocore::runtime::query::dispatch::{self, RoundSink};
use protocore::runtime::query::{self as q, policies};
use protocore::runtime::query_engine::TurnError;
use protocore::runtime::turn_policies::DriveSink;
use pyo3::prelude::*;

use super::common::{MODULE, model, native};
use crate::bind::terminal::engine_gens;

/// `async for event in _drive_turn(engine)`: one whole turn.
#[pyfunction]
fn _drive_turn(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    engine_gens::events(
        engine,
        native,
        Box::new(|engine, mut cx| {
            Box::pin(async move { q::drive_turn(&engine, &mut cx).await.map(|()| None) })
        }),
    )
}

/// `async for event in _handle_context_window_exceeded(engine, exc)`: the
/// one compaction and the smaller output caps of a context-window
/// rejection.
#[pyfunction]
fn _handle_context_window_exceeded(
    engine: &Bound<'_, PyAny>,
    exc: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine)?;
    let error = crate::rt::host_error::port_error_from_py(py, PyErr::from_value(exc.clone()));
    engine_gens::events(
        engine,
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let mut sink = DriveSink::new(&cx);
                q::compaction_round::handle_context_window_exceeded(&engine, &cx, &error, &mut sink)
                    .await
                    .map_err(TurnError::from)
                    .map(|()| None)
            })
        }),
    )
}

/// One of the skeleton's terminal emitters as an async generator.
macro_rules! terminal_gen {
    ($(#[$doc:meta])* $name:ident => |$engine:ident, $cx:ident, $sink:ident| $call:expr) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
            let native = native(engine)?;
            engine_gens::events(
                engine,
                native,
                Box::new(|$engine, $cx| {
                    Box::pin(async move {
                        let mut $sink = DriveSink::new(&$cx);
                        $call.await.map_err(TurnError::from).map(|()| None)
                    })
                }),
            )
        }
    };
}

terminal_gen! {
    /// `async for event in _emit_dispatch_cancel_teardown(engine)`.
    _emit_dispatch_cancel_teardown =>
        |engine, cx, sink| policies::cancel_teardown(&engine, &cx, &mut sink)
}

terminal_gen! {
    /// `async for event in _emit_empty_completion_terminal(engine)`.
    _emit_empty_completion_terminal =>
        |engine, cx, sink| policies::empty_completion_terminal(&engine, &mut sink)
}

terminal_gen! {
    /// `async for event in _emit_tool_precondition_terminal(engine)`.
    _emit_tool_precondition_terminal =>
        |engine, cx, sink| policies::tool_precondition_terminal(&engine, &mut sink)
}

/// `async for event in _emit_voluntary_completion(engine)`: the closing
/// `message_stop` of a model that finished on its own, after the wind-down's
/// `soft_stop_finalized` when one is running.
#[pyfunction]
fn _emit_voluntary_completion(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    use protocore::runtime::turn_policies::EventSink;
    let native = native(engine)?;
    engine_gens::events(
        engine,
        native,
        Box::new(|engine, cx| {
            Box::pin(async move {
                let events = q::voluntary_completion_events(&engine)?;
                let mut sink = DriveSink::new(&cx);
                for event in events {
                    sink.emit(event).await.map_err(|_| TurnError::Closed)?;
                }
                Ok(None)
            })
        }),
    )
}

/// `async for event in _answer_with_group_rules(engine, tool_call)`: the
/// rules of the call's group as its result, the tool not run.
#[pyfunction]
fn _answer_with_group_rules(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    let tool_call: ToolCall = model(tool_call)?;
    engine_gens::events(
        engine,
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let mut sink = RoundSink::plain();
                dispatch::answer_with_group_rules_held(&engine, &cx, &tool_call, &mut sink)
                    .await
                    .map(|()| None)
            })
        }),
    )
}

/// `async for event in _background_wake_events(engine)`: the wake check,
/// and once per run the report of a detached pool.
#[pyfunction]
fn _background_wake_events(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    engine_gens::events(
        engine,
        native,
        Box::new(|engine, mut cx| {
            Box::pin(async move {
                q::background::background_wake_events(&engine, &mut cx)
                    .await
                    .map(|()| None)
            })
        }),
    )
}

/// `async for event in _complete_on_delivered_answer(engine, reason)`: the
/// closing events of a voluntary finish after the state change naming
/// `reason`, then `COMPLETED` - the forced terminal call's completion.
#[pyfunction]
fn _complete_on_delivered_answer(engine: &Bound<'_, PyAny>, reason: String) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    engine_gens::events(
        engine,
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let complete = q::terminal::complete_on_delivered_answer(&engine);
                let state = engine.turn_state();
                let mut sink = DriveSink::new(&cx);
                complete(&cx, &*state, &reason, &mut sink)
                    .await
                    .map_err(TurnError::from)
                    .map(|()| None)
            })
        }),
    )
}

/// `async for event in _complete_run_on_preserved_answer(engine, *,
/// reason)`: a run that already delivered its answer completes on it after
/// a stream error.
#[pyfunction]
#[pyo3(signature = (engine, *, reason))]
fn _complete_run_on_preserved_answer(
    engine: &Bound<'_, PyAny>,
    reason: String,
) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    engine_gens::events(
        engine,
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let finish = q::terminal::complete_run_on_preserved_answer(&engine);
                let state = engine.turn_state();
                let mut sink = DriveSink::new(&cx);
                finish(&cx, &*state, &reason, &mut sink)
                    .await
                    .map_err(TurnError::from)
                    .map(|()| None)
            })
        }),
    )
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    for function in [
        wrap_pyfunction!(_answer_with_group_rules, ns)?,
        wrap_pyfunction!(_background_wake_events, ns)?,
        wrap_pyfunction!(_complete_on_delivered_answer, ns)?,
        wrap_pyfunction!(_complete_run_on_preserved_answer, ns)?,
        wrap_pyfunction!(_drive_turn, ns)?,
        wrap_pyfunction!(_handle_context_window_exceeded, ns)?,
        wrap_pyfunction!(_emit_dispatch_cancel_teardown, ns)?,
        wrap_pyfunction!(_emit_empty_completion_terminal, ns)?,
        wrap_pyfunction!(_emit_tool_precondition_terminal, ns)?,
        wrap_pyfunction!(_emit_voluntary_completion, ns)?,
    ] {
        crate::bind::leaves::add_function(ns, MODULE, function)?;
    }
    Ok(())
}
