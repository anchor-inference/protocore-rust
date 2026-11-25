// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The members of the pin's `QueryEngine` a host or a turn policy reaches
//! besides the turn, as a method block of their own on the native engine
//! object (`multiple-pymethods`), each over the crate's own logic:
//!
//! * `new_tool_call_id()` (`query_engine.py:4744`);
//! * `last_request_manifest`, `note_request_manifest(manifest)`,
//!   `note_step_settings(settings)` (`:4644-4672`): the engine's record of
//!   the request being made, through the private attributes the snapshot
//!   writes (`_last_request_manifest`, `_last_step_settings`);
//! * `_run_outcome(stop_reason, windup_cause)` (`:2321`);
//! * `_reset_per_turn_state()` (`:1916`), `_history_can_be_continued()`
//!   (`:1984`), `_interrupt_expiry_ms(created_at_ms)` (`:2862`);
//! * `_project_public_turn_event(event)` (`:2205`);
//! * `_live_prompt_anchor()`, `_prompt_anchor_record()` (`:4513-4535`);
//! * `_live_background_task_ids()` (`:3544`);
//! * `_evidence_origin_belongs_to_exact_engine(origin)`,
//!   `_evidence_origin_belongs_to_engine_tree(origin)` (`:2981-2995`).
//!
//! `persist_snapshot()` and `_restore_provider_chain_position(snapshot)`
//! are coroutine functions of `wrapper.py`: the first awaits whatever
//! `_persist_snapshot` the object resolves to, the second the native walk
//! (`bind/resume/engine_methods.rs`).

use pyo3::exceptions::PyIndexError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use serde_json::Value;

use protocore::contracts::evidence::RunTreeOrigin;
use protocore::contracts::observability::REQUEST_MANIFEST_SCHEMA_KEY;
use protocore::runtime::query_engine::QueryEngine;

use super::core::QueryEngineCore;
use crate::compat::convert::{model_from_host, model_to_host};
use crate::rt::drive::TurnFailure;
use crate::rt::host_error::port_error_into_py;

const RUN_TREE_ORIGIN: &str = "protocore.contracts.evidence.RunTreeOrigin";

fn origin_of(origin: &Bound<'_, PyAny>) -> PyResult<RunTreeOrigin> {
    model_from_host(origin, RUN_TREE_ORIGIN)
}

/// `str` (an enum of `str` included) as its text; anything else compares
/// equal to no stop reason, as `==` does in the reference.
fn reason_text(value: &Bound<'_, PyAny>) -> Option<String> {
    value.extract::<String>().ok()
}

/// A refusal of the crate as the exception the turn raises for it.
fn turn_err(py: Python<'_>, error: protocore::runtime::query_engine::TurnError) -> PyErr {
    match super::turn::failure(error) {
        TurnFailure::Port(e) => port_error_into_py(py, &e),
        TurnFailure::Raise(make) => make(py),
        TurnFailure::Cancelled => pyo3::exceptions::asyncio::CancelledError::new_err(()),
        TurnFailure::Closed => pyo3::exceptions::PyGeneratorExit::new_err(()),
        TurnFailure::Panic(message) => pyo3::panic::PanicException::new_err(message),
    }
}

#[pymethods]
impl QueryEngineCore {
    /// `new_tool_call_id()`: a fresh id in the providers' `toolu_` shape.
    fn new_tool_call_id(&self) -> String {
        QueryEngine::new_tool_call_id()
    }

    /// `last_request_manifest`: a copy of the reference to the last request
    /// the run manifested, or `None`; a property without a setter.
    #[setter]
    fn set_last_request_manifest(&self, value: Option<Bound<'_, PyAny>>) -> PyResult<()> {
        Err(pyo3::exceptions::PyAttributeError::new_err(format!(
            "property 'last_request_manifest' of 'QueryEngine' object has no {}",
            if value.is_some() { "setter" } else { "deleter" }
        )))
    }

    #[getter]
    fn last_request_manifest<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let reference = slf.as_any().getattr("_last_request_manifest")?;
        if reference.is_none() {
            return Ok(reference);
        }
        let copy = PyDict::new(slf.py());
        copy.call_method1("update", (reference,))?;
        Ok(copy.into_any())
    }

    /// `note_request_manifest(manifest)`: keep the manifest's id, its
    /// schema version and its attempt id, nothing else.
    fn note_request_manifest(slf: &Bound<'_, Self>, manifest: Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        let mut reference = serde_json::Map::new();
        for (key, attr) in [
            ("manifest_id", "manifest_id"),
            (REQUEST_MANIFEST_SCHEMA_KEY, "manifest_schema_version"),
            ("attempt_id", "attempt_id"),
        ] {
            let value: Value = crate::types::pydantic::depythonize(&manifest.getattr(attr)?)
                .map_err(|e| pyo3::exceptions::PyTypeError::new_err(e.to_string()))?;
            reference.insert(key.to_owned(), value);
        }
        let this = slf.get();
        let engine = this.engine("note_request_manifest")?;
        // As an assignment of the attribute would: what was held or read
        // for it before is the engine's no more.
        this.unhold(py, "_last_request_manifest")?;
        this.forget(py, "_last_request_manifest")?;
        engine.with_state_host(|s| s.last_request_manifest = Some(reference));
        Ok(())
    }

    /// `note_step_settings(settings)`: the settings of the request now
    /// being made.
    fn note_step_settings(slf: &Bound<'_, Self>, settings: Bound<'_, PyAny>) -> PyResult<()> {
        slf.as_any().setattr("_last_step_settings", settings)
    }

    /// `_run_outcome(stop_reason, windup_cause)`: the run's outcome and its
    /// typed cause (`(RunOutcome, RunCause | None)`).
    fn _run_outcome<'py>(
        slf: &Bound<'py, Self>,
        stop_reason: Bound<'py, PyAny>,
        windup_cause: Option<String>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let engine = slf.get().engine("_run_outcome")?;
        let reason = reason_text(&stop_reason);
        let (outcome, cause) = protocore::runtime::query::run_outcome(
            engine,
            reason.as_deref(),
            windup_cause.as_deref(),
        );
        let outcome = serde_json::to_value(outcome)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let outcome =
            crate::bind::leaves::facade_attr(py, "protocore.contracts.outcome", "RunOutcome")?
                .call1((crate::types::pydantic::to_py(py, &outcome)?,))?;
        let cause = match cause {
            Some(cause) => model_to_host(py, "protocore.contracts.outcome.RunCause", &cause)?,
            None => py.None(),
        };
        PyTuple::new(py, [outcome.unbind(), cause])
    }

    /// `_reset_per_turn_state()`: the per-turn counters and latches back at
    /// their turn-start value. Idempotent.
    fn _reset_per_turn_state(&self) -> PyResult<()> {
        let engine = self.engine("_reset_per_turn_state")?;
        engine.with_state_host(protocore::runtime::query_engine::rearm::reset_per_turn_state);
        Ok(())
    }

    /// `_history_can_be_continued()`: whether the history gives the model
    /// something to answer. `self.history[-1]` of an empty history is the
    /// reference's `IndexError`.
    fn _history_can_be_continued(&self) -> PyResult<bool> {
        let engine = self.engine("_history_can_be_continued")?;
        let history = engine.history();
        if history.is_empty() {
            return Err(PyIndexError::new_err("list index out of range"));
        }
        Ok(protocore::runtime::query_engine::history::history_can_be_continued(&history))
    }

    /// `_interrupt_expiry_ms(created_at_ms)`: when a parked wait made at
    /// `created_at_ms` expires, or `None` without a time to live. Python's
    /// arithmetic, as the pin's: an integer past 64 bits is one, not an
    /// overflow, and a value of another type answers as `+` and `*` do.
    fn _interrupt_expiry_ms<'py>(
        slf: &Bound<'py, Self>,
        created_at_ms: &Bound<'py, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let seconds = slf
            .as_any()
            .getattr("config")?
            .getattr("rc")?
            .getattr("pending_interrupt_ttl_seconds")?;
        if seconds.le(0)? {
            return Ok(None);
        }
        Ok(Some(created_at_ms.add(seconds.mul(1000)?)?))
    }

    /// `_project_public_turn_event(event)`: the events the public delivery
    /// boundary lets through for `event` (the terminal stop stamped with the
    /// run's outcome; a gated run's reader envelope held), as a tuple.
    fn _project_public_turn_event<'py>(
        slf: &Bound<'py, Self>,
        event: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let engine = slf.get().engine("_project_public_turn_event")?;
        let event = crate::rt::callable::turn_event_from_py(&event)?;
        let projected = protocore::runtime::query::project_public_turn_event(engine, None, event)
            .map_err(|e| turn_err(py, e))?;
        let items = projected
            .into_iter()
            .map(|event| crate::bind::leaves::events::turn_event_to_py(py, event))
            .collect::<PyResult<Vec<_>>>()?;
        PyTuple::new(py, items)
    }

    /// `_live_prompt_anchor()`: the prompt anchor while the history it
    /// counted is still the start of the history on the same model, else
    /// `None`. A live anchor's prefix is the history's first messages, the
    /// very objects the history hands out, so its weak references are the
    /// ones the pin's anchor holds.
    fn _live_prompt_anchor<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let engine = slf.get().engine("_live_prompt_anchor")?;
        let Some(anchor) = engine.live_prompt_anchor() else {
            return Ok(py.None().into_bound(py));
        };
        let history = slf.as_any().getattr("history")?;
        let weakref = py.import("weakref")?.getattr("ref")?;
        let prefix = (0..anchor.prefix.len())
            .map(|i| weakref.call1((history.get_item(i)?,)))
            .collect::<PyResult<Vec<_>>>()?;
        let fields = PyDict::new(py);
        fields.set_item("model", &anchor.model)?;
        fields.set_item("prompt_tokens", anchor.prompt_tokens)?;
        fields.set_item("prefix", PyTuple::new(py, prefix)?)?;
        crate::bind::leaves::facade_attr(py, super::MODULE, "PromptAnchor")?.call((), Some(&fields))
    }

    /// `_prompt_anchor_record()`: the live anchor as the snapshot writes it
    /// (`{"model", "prompt_tokens", "prefix_length"}`), or `None`.
    fn _prompt_anchor_record(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let engine = self.engine("_prompt_anchor_record")?;
        match engine.prompt_anchor_record() {
            Some(record) => Ok(crate::types::pydantic::to_py(py, &Value::Object(record))?.unbind()),
            None => Ok(py.None()),
        }
    }

    /// `_live_background_task_ids()`: the ids of this session's unfinished
    /// background commands, sorted.
    fn _live_background_task_ids(slf: &Bound<'_, Self>) -> PyResult<Vec<String>> {
        slf.get().engine("_live_background_task_ids")?;
        crate::bind::resume::engine_methods::live_background_task_ids(slf.as_any())
    }

    /// `_evidence_origin_belongs_to_exact_engine(origin)`.
    fn _evidence_origin_belongs_to_exact_engine(
        slf: &Bound<'_, Self>,
        origin: Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let engine = slf
            .get()
            .engine("_evidence_origin_belongs_to_exact_engine")?;
        engine.set_config(slf.get().native_config(&slf.as_any().getattr("config")?)?);
        Ok(engine.belongs_to_exact_engine(&origin_of(&origin)?))
    }

    /// `_evidence_origin_belongs_to_engine_tree(origin)`.
    fn _evidence_origin_belongs_to_engine_tree(
        slf: &Bound<'_, Self>,
        origin: Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let engine = slf
            .get()
            .engine("_evidence_origin_belongs_to_engine_tree")?;
        engine.set_config(slf.get().native_config(&slf.as_any().getattr("config")?)?);
        Ok(engine.belongs_to_engine_tree(&origin_of(&origin)?))
    }
}
