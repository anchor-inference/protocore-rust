// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The run's recovery counters and latches the turn policies spend and give
//! back (`query.py:420-817`, `:1286`, `:9374`, `:9602`), over the crate's
//! `RunCount` and the latches of the engine's state.
//!
//! The pin's functions are one attribute read or write of the engine; over
//! the native engine each is the field of the crate's state that attribute
//! is a slot of, and any other object is read and written by the attribute
//! name, as the pin does.

use protocore::runtime::query::recovery::{
    RunCount, pin_terminal_backstop, restore_reasoning_controls,
};
use protocore::runtime::query::terminal::{
    release_forced_terminal_call, release_pointer_answer_repair,
};
use pyo3::prelude::*;
use pyo3::types::PyModule;

use super::common::{module, native, native_or_none};

/// The engine attribute each counter is.
fn attribute(count: RunCount) -> &'static str {
    match count {
        RunCount::EmptyRounds => "_consecutive_empty_responses",
        RunCount::ReasoningCutRounds => "_reasoning_length_cut_count",
        RunCount::OutputRecoveries => "_max_output_recovery_count",
        RunCount::TransientRetries => "_transient_stream_retry_count",
        RunCount::TruncationRecoveries => "_tool_call_truncated_recovery_count",
        RunCount::PostToolNudges => "_post_tool_empty_nudge_count",
        RunCount::LoopGuardNudges => "_loop_guard_nudge_count",
    }
}

fn spent(engine: &Bound<'_, PyAny>, count: RunCount, name: &str) -> PyResult<Py<PyAny>> {
    match native_or_none(engine, name)? {
        Some(native) => {
            use pyo3::IntoPyObjectExt;
            count.spent(&native).into_py_any(engine.py())
        }
        None => Ok(engine.getattr(attribute(count))?.unbind()),
    }
}

fn reset(engine: &Bound<'_, PyAny>, count: RunCount, name: &str) -> PyResult<()> {
    match native_or_none(engine, name)? {
        Some(native) => {
            count.reset(&native);
            Ok(())
        }
        None => engine.setattr(attribute(count), 0),
    }
}

macro_rules! counter_fns {
    ($($count:ident: $spent_fn:ident = $spent:literal, $reset_fn:ident = $reset:literal;)*) => {
        $(
            #[pyfunction]
            #[pyo3(name = $spent)]
            fn $spent_fn(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
                spent(engine, RunCount::$count, $spent)
            }

            #[pyfunction]
            #[pyo3(name = $reset)]
            fn $reset_fn(engine: &Bound<'_, PyAny>) -> PyResult<()> {
                reset(engine, RunCount::$count, $reset)
            }
        )*

        fn register_counters(ns: &Bound<'_, PyModule>) -> PyResult<()> {
            $(
                ns.add_function(wrap_pyfunction!($spent_fn, ns)?)?;
                ns.add_function(wrap_pyfunction!($reset_fn, ns)?)?;
            )*
            Ok(())
        }
    };
}

counter_fns! {
    OutputRecoveries: output_recoveries_spent = "_output_recoveries_spent",
        reset_output_recoveries = "_reset_output_recoveries";
    ReasoningCutRounds: reasoning_cut_rounds_spent = "_reasoning_cut_rounds_spent",
        reset_reasoning_cut_rounds = "_reset_reasoning_cut_rounds";
    TransientRetries: transient_retries_spent = "_transient_retries_spent",
        reset_transient_retries = "_reset_transient_retries";
    TruncationRecoveries: truncation_recoveries_spent = "_truncation_recoveries_spent",
        reset_truncation_recoveries = "_reset_truncation_recoveries";
    PostToolNudges: post_tool_nudges_spent = "_post_tool_nudges_spent",
        reset_post_tool_nudges = "_reset_post_tool_nudges";
}

/// `_reset_empty_rounds(engine)` (`query.py:529`).
#[pyfunction]
#[pyo3(name = "_reset_empty_rounds")]
fn reset_empty_rounds(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    reset(engine, RunCount::EmptyRounds, "_reset_empty_rounds")
}

/// `_reset_loop_guard_nudges(engine)` (`query.py:1286`).
#[pyfunction]
#[pyo3(name = "_reset_loop_guard_nudges")]
fn reset_loop_guard_nudges(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    reset(
        engine,
        RunCount::LoopGuardNudges,
        "_reset_loop_guard_nudges",
    )
}

/// `_pin_terminal_backstop(engine)` (`query.py:719`).
#[pyfunction]
#[pyo3(name = "_pin_terminal_backstop")]
fn pin_terminal_backstop_py(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    match native_or_none(engine, "_pin_terminal_backstop")? {
        Some(native) => {
            pin_terminal_backstop(&native);
            Ok(())
        }
        None => engine.setattr("_terminal_backstop_turn_active", true),
    }
}

/// `_spend_short_answer_repair(engine)` (`query.py:897`).
#[pyfunction]
#[pyo3(name = "_spend_short_answer_repair")]
fn spend_short_answer_repair(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    match native_or_none(engine, "_spend_short_answer_repair")? {
        Some(native) => {
            protocore::runtime::query::spend_short_answer_repair(&native);
            Ok(())
        }
        None => engine.setattr("_finalize_prose_gate_used", true),
    }
}

/// `_restore_reasoning_after_cut(engine)` (`query.py:420`).
#[pyfunction]
#[pyo3(name = "_restore_reasoning_after_cut")]
fn restore_reasoning_after_cut(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    match native_or_none(engine, "_restore_reasoning_after_cut")? {
        Some(native) => {
            restore_reasoning_controls(&native);
            Ok(())
        }
        None => engine
            .call_method0("clear_reasoning_recovery_overrides")
            .map(drop),
    }
}

/// `_release_forced_terminal_call(engine)` (`query.py:9602`).
#[pyfunction]
#[pyo3(name = "_release_forced_terminal_call")]
fn release_forced_terminal_call_py(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    release_forced_terminal_call(&native(engine, "_release_forced_terminal_call")?);
    Ok(())
}

/// `_release_pointer_answer_repair(engine)` (`query.py:9374`).
#[pyfunction]
#[pyo3(name = "_release_pointer_answer_repair")]
fn release_pointer_answer_repair_py(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    release_pointer_answer_repair(&native(engine, "_release_pointer_answer_repair")?);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = module(m)?;
    register_counters(&ns)?;
    ns.add_function(wrap_pyfunction!(reset_empty_rounds, &ns)?)?;
    ns.add_function(wrap_pyfunction!(reset_loop_guard_nudges, &ns)?)?;
    ns.add_function(wrap_pyfunction!(pin_terminal_backstop_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(spend_short_answer_repair, &ns)?)?;
    ns.add_function(wrap_pyfunction!(restore_reasoning_after_cut, &ns)?)?;
    ns.add_function(wrap_pyfunction!(release_forced_terminal_call_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(release_pointer_answer_repair_py, &ns)?)?;
    Ok(())
}
