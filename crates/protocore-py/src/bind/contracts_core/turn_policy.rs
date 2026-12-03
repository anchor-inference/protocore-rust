// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.turn_policy`: the turn's flags, a policy's answer,
//! and the consultation context.
//!
//! The three are the pin's mutable, slotted dataclasses made native
//! (`mutable_dataclass!`): every field is the Python object it was given, a
//! policy writes `turn.outcome.directive = ...` and the loop reads it back.
//! The three defaults a callback field falls back to are functions here too;
//! `_no_events()` returns an empty async iterator (an object with
//! `__aiter__` / `__anext__`), not an async generator object: `aclose`,
//! `asend` and `athrow` of a generator are not on it.

use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::prelude::*;
use pyo3::wrap_pyfunction;

use crate::bind::contracts_core::dataclass::mutable_dataclass;
use crate::bind::leaves::add_function;

const MODULE: &str = "protocore.contracts.turn_policy";

mutable_dataclass!(
    PyTurnFlags, "TurnFlags", "protocore.contracts.turn_policy", (slots);
    (0, assistant_message_idx, set_assistant_message_idx),
    (1, terminal_yielded, set_terminal_yielded),
    (2, backstop_armed, set_backstop_armed),
    (3, message_closed, set_message_closed),
    (4, approval_pending, set_approval_pending),
    (5, terminal_tool_completed, set_terminal_tool_completed),
    (6, terminal_nudge_used, set_terminal_nudge_used),
);

mutable_dataclass!(
    PyTurnPolicyOutcome, "TurnPolicyOutcome", "protocore.contracts.turn_policy", (slots);
    (0, directive, set_directive),
    (1, extra_turn, set_extra_turn),
    (2, turn_budget, set_turn_budget),
    (3, rebuild_context, set_rebuild_context),
    (4, reason, set_reason),
    (5, tool_calls, set_tool_calls),
);

mutable_dataclass!(
    PyTurnContext, "TurnContext", "protocore.contracts.turn_policy", (slots);
    (0, engine, set_engine),
    (1, flags, set_flags),
    (2, coordinate, set_coordinate),
    (3, outcome, set_outcome),
    (4, text_emitted, set_text_emitted),
    (5, reasoning_emitted, set_reasoning_emitted),
    (6, terminal_tool_finished, set_terminal_tool_finished),
    (7, turn_budget, set_turn_budget),
    (8, stored_stream_error, set_stored_stream_error),
    (9, tool_calls_pending, set_tool_calls_pending),
    (10, pending_tool_calls, set_pending_tool_calls),
    (11, finish_reason, set_finish_reason),
    (12, stream_cut_reason, set_stream_cut_reason),
    (13, stream_error, set_stream_error),
    (14, reasoning_chars, set_reasoning_chars),
    (15, tool_results_ready, set_tool_results_ready),
    (16, record_partial_attempt, set_record_partial_attempt),
    (17, cancel_checkpoint, set_cancel_checkpoint),
    (18, stream_repeat_guard, set_stream_repeat_guard),
    (19, dispatched_tools, set_dispatched_tools),
);

/// The default for a callback the loop did not offer at this coordinate.
#[pyfunction]
fn _do_nothing() {}

/// The default for the repeat probe the loop did not offer here.
#[pyfunction]
fn _nothing_repeated() {}

/// An event source with nothing to say.
#[pyclass(name = "_EmptyEvents", module = "protocore.contracts.turn_policy")]
struct EmptyEvents;

#[pymethods]
impl EmptyEvents {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__(&self) -> PyResult<Option<Py<PyAny>>> {
        Err(PyStopAsyncIteration::new_err(()))
    }
}

/// The default for an event source the loop did not offer here.
#[pyfunction]
fn _no_events(py: Python<'_>) -> PyResult<Py<EmptyEvents>> {
    Py::new(py, EmptyEvents)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyTurnFlags>()?;
    ns.add_class::<PyTurnPolicyOutcome>()?;
    ns.add_class::<PyTurnContext>()?;
    ns.add(
        "STREAM_CUT_REASONING_ONLY",
        protocore::contracts::turn_policy::STREAM_CUT_REASONING_ONLY,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_do_nothing, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_nothing_repeated, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_no_events, &ns)?)?;
    Ok(())
}
