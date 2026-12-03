// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The module-level names of the turn policies' modules: the constants
//! (`output_cap.RESUME_PROMPT`, `truncated_tool_call._CHARS_PER_LINE`,
//! `_ESTIMATE_TARGET_BYTES`), `output_cap.TruncationSalvage`, the verdict
//! readers of `provider_failure` (`_classified_reason`, `_says_retryable`,
//! `_wind_down_may_help`) and the helpers of `sibling_walk`
//! (`prose_gate_just_injected`, `dispatch_parking_holds`,
//! `park_deferred_hold`).

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::llm::{PERMANENT_FAILURE_REASONS, SURFACE_INDEPENDENT_FAILURE_REASONS};
use protocore::contracts::types::{Message, ToolCall};
use protocore::ports::contract::TurnEvent;
use protocore::runtime::turn_policies::{self as tp, PolicyResult};
use pyo3::prelude::*;

use super::host_fns::{self as hf, HostCtx};
use super::host_turn;
use crate::bind::leaves::add_function;
use crate::compat::convert::model_from_host;
use crate::native_dataclass;
use crate::rt::callable::HostFn;
use crate::surface::namespace;

const OUTPUT_CAP: &str = "protocore.runtime.turn_policies.output_cap";
const TRUNCATED: &str = "protocore.runtime.turn_policies.truncated_tool_call";
const PROVIDER_FAILURE: &str = "protocore.runtime.turn_policies.provider_failure";
const SIBLING_WALK: &str = "protocore.runtime.turn_policies.sibling_walk";

native_dataclass!(
    PyTruncationSalvage,
    "TruncationSalvage",
    "protocore.runtime.turn_policies.output_cap"
);

// ---- provider_failure ----------------------------------------------------------------

/// `_classified_reason(exc)`: `str(getattr(reason, "value", reason))` of the
/// verdict attached to `exc`, or `""`.
#[pyfunction]
#[pyo3(name = "_classified_reason")]
fn classified_reason(exc: &Bound<'_, PyAny>) -> PyResult<String> {
    let classified = exc.getattr_opt("classified")?;
    let reason = match classified {
        Some(c) if !c.is_none() => c.getattr_opt("reason")?,
        _ => None,
    };
    let Some(reason) = reason.filter(|r| !r.is_none()) else {
        return Ok(String::new());
    };
    let value = reason.getattr_opt("value")?.unwrap_or(reason);
    Ok(value.str()?.to_string())
}

fn among(reason: &str, set: &[protocore::contracts::llm::ProviderFailureReason]) -> bool {
    set.iter().any(|r| r.as_str() == reason)
}

/// `_says_retryable(exc)`: the exception's flag, then the verdict's own flag
/// when it is a `bool`, then whether its reason names a permanent answer.
#[pyfunction]
#[pyo3(name = "_says_retryable")]
fn says_retryable(exc: &Bound<'_, PyAny>) -> PyResult<bool> {
    if !exc.getattr("retryable")?.is_truthy()? {
        return Ok(false);
    }
    if let Some(classified) = exc.getattr_opt("classified")?.filter(|c| !c.is_none())
        && let Some(flag) = classified.getattr_opt("retryable")?
        && flag.is_instance_of::<pyo3::types::PyBool>()
    {
        return flag.is_truthy();
    }
    Ok(!among(&classified_reason(exc)?, PERMANENT_FAILURE_REASONS))
}

/// `_wind_down_may_help(exc)`.
#[pyfunction]
#[pyo3(name = "_wind_down_may_help")]
fn wind_down_may_help(exc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(!among(
        &classified_reason(exc)?,
        SURFACE_INDEPENDENT_FAILURE_REASONS,
    ))
}

// ---- sibling_walk ----------------------------------------------------------------------

/// `prose_gate_just_injected(engine)`: the last message of `engine.history`
/// is the prose gate's repair turn.
#[pyfunction]
fn prose_gate_just_injected(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let history = engine.getattr("history")?;
    if !history.is_truthy()? {
        return Ok(false);
    }
    let last = history.get_item(-1)?;
    let message: Arc<Message> = crate::bind::context_manager::common::message_of(&last)?;
    Ok(tp::sibling_walk::is_prose_gate_repair(Some(&message)))
}

/// A `park` whose waits also go into the host's `parked` list, at the moment
/// the reference appends them.
fn parker_into(
    ctx: &HostCtx,
    park: HostFn,
    parked: Arc<Py<PyAny>>,
) -> tp::sibling_walk::CallParker {
    let inner = hf::parker(ctx, park);
    let ctx = ctx.clone();
    Arc::new(move |cx, engine, call_id, event| {
        let wait = inner(cx, engine, call_id, event)?;
        let arg = ctx.parked_arg(&wait);
        let list = parked.clone();
        super::host_engine::on_host(cx, &list, move |list| {
            let obj = crate::compat::convert::ToHost::to_host(arg, list.py())?;
            list.call_method1("append", (obj,)).map(drop)
        })?;
        Ok(wait)
    })
}

/// `async for event in dispatch_parking_holds(engine, call, *, dispatch,
/// park, parked)`.
#[pyfunction]
#[pyo3(signature = (engine, call, *, dispatch, park, parked))]
fn dispatch_parking_holds(
    engine: &Bound<'_, PyAny>,
    call: &Bound<'_, PyAny>,
    dispatch: &Bound<'_, PyAny>,
    park: &Bound<'_, PyAny>,
    parked: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let call: ToolCall = model_from_host(call, "protocore.contracts.types.ToolCall")?;
    let dispatch = HostFn::new(dispatch);
    let park = HostFn::new(park);
    let parked = Arc::new(parked.clone().unbind());
    host_turn::run_events(
        engine,
        Box::new(move |_py: Python<'_>, ctx: HostCtx| {
            let dispatch = hf::dispatcher(&ctx, dispatch);
            let park = parker_into(&ctx, park, parked);
            Box::new(move |cx, engine, out| {
                Box::pin(async move {
                    let mut held = Vec::new();
                    tp::sibling_walk::dispatch_parking_holds(
                        cx, engine, &call, &dispatch, &park, &mut held, out,
                    )
                    .await
                }) as BoxFuture<'_, PolicyResult>
            })
        }),
    )
}

/// `async for event in park_deferred_hold(engine, call_id, events, *, park,
/// parked)`.
#[pyfunction]
#[pyo3(signature = (engine, call_id, events, *, park, parked))]
fn park_deferred_hold(
    engine: &Bound<'_, PyAny>,
    call_id: String,
    events: &Bound<'_, PyAny>,
    park: &Bound<'_, PyAny>,
    parked: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let events: Vec<Py<PyAny>> = events
        .try_iter()?
        .map(|e| e.map(Bound::unbind))
        .collect::<PyResult<_>>()?;
    let park = HostFn::new(park);
    let parked = Arc::new(parked.clone().unbind());
    host_turn::run_events(
        engine,
        Box::new(move |py: Python<'_>, ctx: HostCtx| {
            // Read now, with the GIL `run_events` holds; the work runs on
            // whichever thread polls the drive and reaches no Python.
            let read: Result<Vec<TurnEvent>, protocore::ports::PortError> = events
                .iter()
                .map(|e| ctx.event_of(e.bind(py)))
                .collect::<PyResult<Vec<_>>>()
                .map_err(|err| crate::rt::host_error::port_error_from_py(py, err));
            let park = parker_into(&ctx, park, parked);
            Box::new(move |cx, engine, out| {
                Box::pin(async move {
                    let events = read?;
                    let mut held = Vec::new();
                    tp::sibling_walk::park_deferred_hold(
                        cx, engine, &call_id, events, &park, &mut held, out,
                    )
                    .await
                }) as BoxFuture<'_, PolicyResult>
            })
        }),
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let output_cap = namespace::module(m, OUTPUT_CAP)?;
    output_cap.add("RESUME_PROMPT", tp::output_cap::RESUME_PROMPT)?;
    output_cap.add_class::<PyTruncationSalvage>()?;

    let truncated = namespace::module(m, TRUNCATED)?;
    truncated.add("_CHARS_PER_LINE", tp::truncated_tool_call::CHARS_PER_LINE)?;
    truncated.add(
        "NOT_ADMITTED_PER_MESSAGE",
        tp::truncated_tool_call::NOT_ADMITTED_PER_MESSAGE,
    )?;
    truncated.add(
        "NOT_ADMITTED_BUDGET",
        tp::truncated_tool_call::NOT_ADMITTED_BUDGET,
    )?;
    truncated.add(
        "_ESTIMATE_TARGET_BYTES",
        tp::truncated_tool_call::ESTIMATE_TARGET_BYTES,
    )?;

    let failure = namespace::module(m, PROVIDER_FAILURE)?;
    for function in [
        wrap_pyfunction!(classified_reason, &failure)?,
        wrap_pyfunction!(says_retryable, &failure)?,
        wrap_pyfunction!(wind_down_may_help, &failure)?,
    ] {
        add_function(&failure, PROVIDER_FAILURE, function)?;
    }

    let walk = namespace::module(m, SIBLING_WALK)?;
    for function in [
        wrap_pyfunction!(prose_gate_just_injected, &walk)?,
        wrap_pyfunction!(dispatch_parking_holds, &walk)?,
        wrap_pyfunction!(park_deferred_hold, &walk)?,
    ] {
        add_function(&walk, SIBLING_WALK, function)?;
    }
    Ok(())
}
