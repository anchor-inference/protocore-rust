// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The events, history appends and log lines of `protocore.runtime.query`
//! that the turn makes over a native engine: each name calls the crate
//! function the turn calls at that point.

use protocore::contracts::runtime_constants::QueueDrainMode;
use protocore::contracts::types::HookEvent;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query::{self as q, policies, recovery, request, resume, terminal};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use crate::compat::convert::FromHost;

use super::common::{MODULE, event, host_cx, model, native, port_err, turn_err};

/// A `HistoryAppender` of the turn's policies, called on this thread.
fn append(
    engine: &Bound<'_, PyAny>,
    make: fn(
        &protocore::runtime::query_engine::QueryEngine,
    ) -> protocore::runtime::turn_policies::HistoryAppender,
) -> PyResult<()> {
    let native = native(engine)?;
    let cx = host_cx(&native);
    let state = native.turn_state();
    make(&native)(&cx, state.as_ref()).map_err(|e| port_err(engine.py(), &e))
}

/// `_append_thinking_continue_prompt(engine)`.
#[pyfunction]
fn _append_thinking_continue_prompt(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    append(engine, recovery::append_thinking_continue_prompt)
}

/// `_append_reasoning_cut_nudge(engine)`.
#[pyfunction]
fn _append_reasoning_cut_nudge(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    append(engine, recovery::append_reasoning_cut_nudge)
}

/// `_append_post_tool_empty_nudge(engine)`.
#[pyfunction]
fn _append_post_tool_empty_nudge(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    policies::append_post_tool_empty_nudge(&native(engine)?);
    Ok(())
}

/// `_append_empty_completion_redrive_nudge(engine)`.
#[pyfunction]
fn _append_empty_completion_redrive_nudge(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    policies::append_empty_completion_redrive_nudge(&native(engine)?);
    Ok(())
}

/// `_append_answer_floor_repair_turn(engine)`.
#[pyfunction]
fn _append_answer_floor_repair_turn(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let native = native(engine)?;
    let cx = host_cx(&native);
    policies::append_answer_floor_repair_turn(&native, &cx).map_err(|e| port_err(engine.py(), &e))
}

/// `_enter_soft_stop(engine, *, cause, detail="", failure=None)`: the
/// wind-down's events, none when it is off or already running.
#[pyfunction]
#[pyo3(signature = (engine, *, cause, detail = String::new(), failure = None))]
fn _enter_soft_stop<'py>(
    engine: &Bound<'py, PyAny>,
    cause: &str,
    detail: String,
    failure: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let py = engine.py();
    let native = native(engine)?;
    let failure: Option<protocore::contracts::llm::ProviderFailure> =
        match failure.filter(|f| !f.is_none()) {
            Some(f) => Some(model(f)?),
            None => None,
        };
    let cx = host_cx(&native);
    let state = native.turn_state();
    let events = terminal::enter_soft_stop(&native)(
        &cx,
        state.as_ref(),
        cause,
        Some(detail.as_str()),
        failure.as_ref(),
    )
    .map_err(|e| port_err(py, &e))?;
    let out = PyList::empty(py);
    for e in events {
        out.append(event(py, e)?)?;
    }
    Ok(out)
}

/// `_emit_state_change(engine, from_state, to_state, *, reason)`.
#[pyfunction]
#[pyo3(signature = (engine, from_state, to_state, *, reason))]
fn _emit_state_change(
    engine: &Bound<'_, PyAny>,
    from_state: &Bound<'_, PyAny>,
    to_state: &Bound<'_, PyAny>,
    reason: &str,
) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    let made = q::state_change(
        &native,
        LoopState::from_host(from_state)?,
        LoopState::from_host(to_state)?,
        reason,
    );
    event(engine.py(), made)
}

/// `_hook_denied_stop(engine, point, outcome)`.
#[pyfunction]
fn _hook_denied_stop(
    engine: &Bound<'_, PyAny>,
    point: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    let outcome = protocore::ports::contract::LifecycleOutcome::from_host(outcome)?;
    let made = q::hook_denied_stop(&native, HookEvent::from_host(point)?, &outcome);
    event(engine.py(), made)
}

/// `_interrupt_parked_event(engine, interrupt)`.
#[pyfunction]
fn _interrupt_parked_event(
    engine: &Bound<'_, PyAny>,
    interrupt: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine)?;
    let interrupt = crate::bind::resume::interrupt_from_host(interrupt)?;
    let made =
        q::dispatch::interrupt_parked_event(&native, &interrupt).map_err(|e| turn_err(py, e))?;
    event(py, made)
}

/// `_log_answer_floor_repair(engine, pointer, attempt)`.
#[pyfunction]
fn _log_answer_floor_repair(
    engine: &Bound<'_, PyAny>,
    pointer: Option<(String, i64, i64)>,
    attempt: i64,
) -> PyResult<()> {
    policies::log_answer_floor_repair(&native(engine)?, pointer.as_ref(), attempt);
    Ok(())
}

/// `_log_output_token_budget_exhausted(engine, spent, budget, turn)`.
#[pyfunction]
fn _log_output_token_budget_exhausted(
    engine: &Bound<'_, PyAny>,
    spent: i64,
    budget: i64,
    turn: i64,
) -> PyResult<()> {
    policies::log_output_token_budget_exhausted(&native(engine)?, spent, budget, turn);
    Ok(())
}

/// The event of a queue placement, `None` when nothing was placed.
fn placed(
    py: Python<'_>,
    made: Option<protocore::runtime::events::envelope::TurnEvent>,
) -> PyResult<Option<Py<PyAny>>> {
    made.map(|e| event(py, e)).transpose()
}

/// `_inject_steer_into_history(engine)`.
#[pyfunction]
fn _inject_steer_into_history(engine: &Bound<'_, PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let py = engine.py();
    let made = resume::inject_steer_into_history(&native(engine)?).map_err(|e| turn_err(py, e))?;
    placed(py, made)
}

/// `_inject_follow_up_into_history(engine)`.
#[pyfunction]
fn _inject_follow_up_into_history(engine: &Bound<'_, PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let py = engine.py();
    let made =
        resume::inject_follow_up_into_history(&native(engine)?).map_err(|e| turn_err(py, e))?;
    placed(py, made)
}

/// `_inject_queue_into_history(engine, *, kind, raw_queue, mode)`: the front
/// of `raw_queue` placed, the rest left as the engine's queue of `kind`.
#[pyfunction]
#[pyo3(signature = (engine, *, kind, raw_queue, mode))]
fn _inject_queue_into_history(
    engine: &Bound<'_, PyAny>,
    kind: &str,
    raw_queue: &Bound<'_, PyAny>,
    mode: &Bound<'_, PyAny>,
) -> PyResult<Option<Py<PyAny>>> {
    let py = engine.py();
    let native = native(engine)?;
    if !native.rc().steer_follow_up_enabled || !raw_queue.is_truthy()? {
        return Ok(None);
    }
    // `mode == "all"` places the whole queue, anything else its first item.
    let mode = if mode.eq("all")? {
        QueueDrainMode::All
    } else {
        QueueDrainMode::OneAtATime
    };
    let attr = if kind == "steer" {
        "_steer_queue"
    } else {
        "_follow_up_queue"
    };
    // The queue the crate places from is the engine's: `raw_queue` becomes
    // it, and goes back when nothing is placed.
    let before = engine.getattr(attr)?;
    let given = PyList::empty(py);
    for item in raw_queue.try_iter()? {
        given.append(item?)?;
    }
    engine.setattr(attr, given)?;
    let made = resume::inject_queue_into_history(&native, kind, mode);
    let made = match made {
        Ok(made) => made,
        Err(e) => {
            engine.setattr(attr, before)?;
            return Err(turn_err(py, e));
        }
    };
    if made.is_none() {
        engine.setattr(attr, before)?;
    }
    placed(py, made)
}

/// `_llm_history(engine)`: `(view, evicted)`. A message of the view that is
/// the history's own is the object `engine.history` holds for it.
#[pyfunction]
fn _llm_history<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    use crate::compat::convert::ToHost;
    let py = engine.py();
    let native = native(engine)?;
    let cx = host_cx(&native);
    let history_obj = engine.getattr("history")?;
    let history_obj = history_obj.cast::<crate::engine::history::EngineHistory>()?;
    let snapshot = native.history();
    let made = request::llm_history(&native, &cx, &snapshot).map_err(|e| port_err(py, &e))?;
    let members = history_obj.borrow().members();
    let view = PyList::empty(py);
    for message in &made.view {
        if members.contains(&crate::engine::history::key(message)) {
            view.append(history_obj.borrow().object_of(py, message)?)?;
        } else {
            view.append((**message).clone().to_host(py)?)?;
        }
    }
    PyTuple::new(
        py,
        [view.into_any(), PyList::new(py, made.evicted)?.into_any()],
    )
}

/// `_ensure_tool_dispatcher(engine)`: the engine's `ToolDispatcher`, made
/// over the engine's registry, gate, hooks and roles when it has none.
#[pyfunction]
fn _ensure_tool_dispatcher(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    use crate::compat::convert::facade_class;
    use pyo3::types::PyDict;
    let py = engine.py();
    native(engine)?;
    let class = facade_class(py, "protocore.runtime.tool_dispatch.ToolDispatcher")?;
    let builtins = py.import("builtins")?;
    let existing = builtins
        .getattr("getattr")?
        .call1((engine, "_tool_dispatcher", py.None()))?;
    if existing.is_instance(&class)? {
        return Ok(existing.unbind());
    }
    let config = engine.getattr("config")?;
    let roles = config.getattr("tool_roles")?;
    let gate_kwargs = PyDict::new(py);
    gate_kwargs.set_item("policies", engine.getattr("tool_safety_policies")?)?;
    gate_kwargs.set_item("roles", &roles)?;
    let gate = facade_class(py, "protocore.runtime.tool_permission.ToolPermissionGate")?
        .call((), Some(&gate_kwargs))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("registry", engine.getattr("tools")?)?;
    kwargs.set_item("permission_gate", gate)?;
    kwargs.set_item("hook_manager", engine.getattr("hooks")?)?;
    kwargs.set_item(
        "tool_error_counter",
        engine.getattr("run_state")?.getattr("tool_error_counter")?,
    )?;
    kwargs.set_item("roles", &roles)?;
    kwargs.set_item(
        "resilience_classifier",
        config.getattr("resilience_classifier")?,
    )?;
    kwargs.set_item("blob_store", engine.getattr("blobs")?)?;
    let dispatcher = class.call((), Some(&kwargs))?;
    engine.setattr("_tool_dispatcher", &dispatcher)?;
    Ok(dispatcher.unbind())
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    for function in [
        wrap_pyfunction!(_append_thinking_continue_prompt, ns)?,
        wrap_pyfunction!(_append_reasoning_cut_nudge, ns)?,
        wrap_pyfunction!(_append_post_tool_empty_nudge, ns)?,
        wrap_pyfunction!(_append_empty_completion_redrive_nudge, ns)?,
        wrap_pyfunction!(_append_answer_floor_repair_turn, ns)?,
        wrap_pyfunction!(_enter_soft_stop, ns)?,
        wrap_pyfunction!(_emit_state_change, ns)?,
        wrap_pyfunction!(_hook_denied_stop, ns)?,
        wrap_pyfunction!(_interrupt_parked_event, ns)?,
        wrap_pyfunction!(_log_answer_floor_repair, ns)?,
        wrap_pyfunction!(_log_output_token_budget_exhausted, ns)?,
        wrap_pyfunction!(_inject_steer_into_history, ns)?,
        wrap_pyfunction!(_inject_follow_up_into_history, ns)?,
        wrap_pyfunction!(_inject_queue_into_history, ns)?,
        wrap_pyfunction!(_llm_history, ns)?,
        wrap_pyfunction!(_ensure_tool_dispatcher, ns)?,
    ] {
        crate::bind::leaves::add_function(ns, MODULE, function)?;
    }
    Ok(())
}
