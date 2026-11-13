// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_apply_deferred_tool_history(engine, tool_call, outcome, *,
//! track_circuit_breaker=True)` of `protocore.runtime.query`
//! (`query.py:7461`): the tail of a deferred dispatch over the native
//! engine, the crate's `apply_deferred_tool_history`.

use protocore::contracts::types::{ToolCall, ToolResultImage};
use protocore::runtime::query::dispatch::apply_deferred_tool_history;
use protocore::runtime::tool_dispatch::{DispatchErrorKind, DispatchOutcome};
use pyo3::prelude::*;
use serde_json::{Map, Value};

use crate::bind::leaves::add_function;
use crate::compat::convert::{FromHost, model_from_host};
use crate::engine::view::native_engine;
use crate::surface::unbuilt::{UnbuiltError, note_unbuilt_hit};

const MODULE: &str = "protocore.runtime.query";

fn opt_string(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<String>> {
    let value = obj.getattr(name)?;
    if value.is_none() {
        Ok(None)
    } else {
        value.extract().map(Some)
    }
}

fn opt_map(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<Map<String, Value>>> {
    let value = obj.getattr(name)?;
    if value.is_none() {
        Ok(None)
    } else {
        Map::<String, Value>::from_host(&value).map(Some)
    }
}

/// The host's `DispatchOutcome` read field by field into the crate's.
/// Typed evidence on it is refused loudly: the deferred tail of the crate
/// never carries records past the ingest.
pub(super) fn outcome_from_py(outcome: &Bound<'_, PyAny>) -> PyResult<DispatchOutcome> {
    if outcome.getattr("evidence_records")?.is_truthy()?
        || !outcome.getattr("evidence_producer")?.is_none()
    {
        note_unbuilt_hit();
        return Err(UnbuiltError::new_err(
            "_apply_deferred_tool_history over an outcome carrying typed evidence is not built \
             yet: its native translation (area dispatch) has not landed in this wheel",
        ));
    }
    let tool_call: ToolCall = model_from_host(
        &outcome.getattr("tool_call")?,
        "protocore.contracts.types.ToolCall",
    )?;
    let mut native = DispatchOutcome::new(
        tool_call,
        outcome.getattr("success")?.is_truthy()?,
        outcome.getattr("content")?.extract::<String>()?,
        outcome.getattr("is_error")?.is_truthy()?,
    );
    let kind = outcome.getattr("error_kind")?;
    if !kind.is_none() {
        let value: String = kind.getattr("value")?.extract()?;
        native.error_kind = DispatchErrorKind::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value);
    }
    native.approval_required = outcome.getattr("approval_required")?.is_truthy()?;
    native.approval_token = opt_string(outcome, "approval_token")?;
    native.ask_user_required = outcome.getattr("ask_user_required")?.is_truthy()?;
    native.ask_user_payload = opt_map(outcome, "ask_user_payload")?;
    native.duration_ms = outcome.getattr("duration_ms")?.extract()?;
    native.metadata = opt_map(outcome, "metadata")?;
    native.canonical_content = opt_string(outcome, "canonical_content")?;
    native.ui_payload = opt_map(outcome, "ui_payload")?;
    native.canonical_ref = opt_string(outcome, "canonical_ref")?;
    native.path = opt_string(outcome, "path")?;
    native.images = outcome
        .getattr("images")?
        .try_iter()?
        .map(|image| {
            image.and_then(|image| {
                model_from_host::<ToolResultImage>(
                    &image,
                    "protocore.contracts.types.ToolResultImage",
                )
            })
        })
        .collect::<PyResult<_>>()?;
    native.replay_message = opt_string(outcome, "replay_message")?;
    Ok(native)
}

/// `_apply_deferred_tool_history(engine, tool_call, outcome, *,
/// track_circuit_breaker=True)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, outcome, *, track_circuit_breaker=true))]
fn _apply_deferred_tool_history(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
    track_circuit_breaker: bool,
) -> PyResult<()> {
    let native = native_engine(engine)?;
    let call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    let outcome = outcome_from_py(outcome)?;
    apply_deferred_tool_history(&native, &call, &outcome, track_circuit_breaker);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_apply_deferred_tool_history, &ns)?,
    )?;
    Ok(())
}
