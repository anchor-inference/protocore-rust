// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Public and private methods of the pin's `QueryEngine` over the crate
//! engine, as a method block of their own on the native engine object
//! (`multiple-pymethods`):
//!
//! * `rearm(*, recovery_budget=None)` (`query_engine.py:2595`): the crate's
//!   re-arm (every field of the state kept or rebuilt by name, the slots,
//!   the stop flag, the run state's streaks, the discovered tools over the
//!   cap, the wind-down notice), then what the host attached afterwards
//!   (`_REARM_ATTACHED_DROPPED`) and the host's run state;
//! * `_replace_history(messages, reason)`: the native half of
//!   `replace_history` (`:4519`), which `wrapper.py` awaits from a real
//!   coroutine function;
//! * `_stamp_run_outcome(event)` (`:2264`);
//! * `needs_emergency_compaction()` (`:4606`);
//! * the prompt's anchor (`note_dispatched_history`, `note_observed_prompt`,
//!   `request_overhead_tokens`, `effective_model_name`, `:4327`, `:4472-4483`);
//! * and, in [`register_slots`], the private counters and latches of the
//!   state the pin's tests read and write.

use futures::future::BoxFuture;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use protocore::ports::DriveScope;
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::QueryEngine;

use crate::compat::convert::ToHost;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;

use super::core::QueryEngineCore;
use super::history::EngineHistory;
use super::slot_attrs::{SlotAttr, register};

/// `QueryEngine._REARM_ATTACHED_DROPPED` (`query_engine.py:1106`): what the
/// host or the loop attaches after construction and a re-arm deletes.
pub(crate) const REARM_ATTACHED_DROPPED: &[&str] =
    &["_tool_dispatcher", "_outbound_system_normalized_warned"];

/// `QueryEngine._REARM_ATTACHED_KEPT` (`:1126`): the store's hand-over
/// methods, which a re-arm leaves where the host put them.
pub(crate) const REARM_ATTACHED_KEPT: &[&str] =
    &["persist_history_delta", "persist_session_history"];

/// A `TurnEvent` the crate made, handed to the awaiting host.
struct EventResult(TurnEvent);

impl IntoPy for EventResult {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::bind::leaves::events::turn_event_to_py(py, self.0)
    }
}

/// The attributes `replace_history` assigns afresh (`query_engine.py:4564-4573`).
const REPLACED_STATE: [&str; 10] = [
    "history",
    "compact_checkpoint",
    "compaction_state",
    "compaction_backoff_left",
    "compaction_backoff_prompt_tokens",
    "_proactive_suspension_gates_left",
    "_proactive_suspension_prompt_tokens",
    "_idle_compaction_probe",
    "last_observed_prompt_tokens",
    "_dispatched_history",
];

/// The native coroutine of `replace_history`.
struct ReplaceHistory {
    engine: QueryEngine,
    messages: HistorySnapshot,
    reason: String,
}

impl TurnBody for ReplaceHistory {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(async move {
            let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
            let cx = self.engine.call_cx(scope, drive.id());
            match self
                .engine
                .replace_history(&cx, self.messages, &self.reason)
                .await
            {
                Ok(event) => Ok(Some(Box::new(EventResult(event)) as Box<dyn IntoPy>)),
                Err(err) => Err(TurnFailure::Port(err)),
            }
        })
    }
}

#[pymethods]
impl QueryEngineCore {
    /// `QueryEngine._REARM_ATTACHED_DROPPED`.
    #[classattr]
    #[pyo3(name = "_REARM_ATTACHED_DROPPED")]
    fn rearm_attached_dropped(py: Python<'_>) -> PyResult<Py<pyo3::types::PyFrozenSet>> {
        Ok(pyo3::types::PyFrozenSet::new(py, REARM_ATTACHED_DROPPED)?.unbind())
    }

    /// `QueryEngine._REARM_ATTACHED_KEPT`.
    #[classattr]
    #[pyo3(name = "_REARM_ATTACHED_KEPT")]
    fn rearm_attached_kept(py: Python<'_>) -> PyResult<Py<pyo3::types::PyFrozenSet>> {
        Ok(pyo3::types::PyFrozenSet::new(py, REARM_ATTACHED_KEPT)?.unbind())
    }

    /// `rearm(*, recovery_budget=None)`: return a settled engine to PENDING.
    /// Refused with the pin's `InvalidStateTransitionError` while the engine
    /// is not terminal; then nothing changes.
    #[pyo3(signature = (*, recovery_budget = None))]
    fn rearm(slf: &Bound<'_, Self>, recovery_budget: Option<Bound<'_, PyAny>>) -> PyResult<()> {
        let py = slf.py();
        let engine = slf.get().engine_unheld("rearm")?;
        if !engine.is_terminal() {
            let error = py
                .import("protocore.runtime.loop_state")?
                .getattr("InvalidStateTransitionError")?
                .call1((engine.state().to_host(py)?, LoopState::Pending.to_host(py)?))?;
            return Err(PyErr::from_value(error));
        }
        // Every attribute the pin's re-arm starts over is the fresh
        // engine's again: what the host set that the state could not hold
        // is let go of, but for the attributes the re-arm preserves.
        slf.get().unhold_all_but(
            py,
            protocore::runtime::query_engine::rearm::REARM_PRESERVED_ATTRS,
        )?;
        slf.get().forget_all_but(
            py,
            protocore::runtime::query_engine::rearm::REARM_PRESERVED_ATTRS,
        )?;
        // `self.total_usage = TokenUsage()`: the object handed out so far
        // keeps its counts and is the engine's no more.
        super::live_surface::detach_usage(slf.get(), py)?;
        engine
            .rearm()
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        // What the host and the loop attached after construction: dropped
        // by name (`:2673-2675`).
        let this = slf.as_any();
        for name in REARM_ATTACHED_DROPPED {
            if this.hasattr(*name)? {
                this.delattr(*name)?;
            }
        }
        // `_current_turn_task` is constructor state outside the preserved
        // set: the fresh engine's `None` (`:1788`).
        slf.get().cell.set_current_task(None);
        // The run state object stays; its per-run cells and the recovery
        // budget start over (`:2680-2681`). The crate cleared its own handle;
        // the host's object is told as the pin tells it, which is the same
        // state for the extension's `RunScopedState` and the host's own
        // object otherwise.
        let run_state = this.getattr("run_state")?;
        run_state.call_method0("clear_run_scoped_streaks")?;
        run_state.setattr(
            "recovery_budget",
            recovery_budget.unwrap_or_else(|| py.None().into_bound(py)),
        )?;
        Ok(())
    }

    /// The native half of `await replace_history(messages, *, reason)`: the
    /// two refusals now (`ValueError` on a blank reason, `RuntimeError`
    /// while a turn is driving), then the rewrite and the event on a drive.
    fn _replace_history(
        slf: &Bound<'_, Self>,
        messages: Bound<'_, PyAny>,
        reason: &str,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let this = slf.get();
        let engine = this.engine_unheld("replace_history")?;
        if reason.trim().is_empty() {
            return Err(PyValueError::new_err("replace_history needs a reason"));
        }
        // `self._current_turn_task is not None` (`:4549`): a drive the host
        // opened (`driving_turn`) as well as a native one.
        let driving = this.cell.current_task.with(|t| t.is_some()) || engine.drive_active();
        if driving {
            return Err(PyRuntimeError::new_err(
                "replace_history is not allowed while a turn is driving; stop the run first",
            ));
        }
        // What the replacement assigns afresh (`:4564-4573`) is no longer
        // what the host held there; any other held value still refuses.
        for name in REPLACED_STATE {
            this.unhold(py, name)?;
            this.forget(py, name)?;
        }
        let engine = this.engine("replace_history")?;
        let history = slf.as_any().getattr("history")?;
        let messages = history
            .cast::<EngineHistory>()?
            .borrow()
            .snapshot_of(&messages)?;
        Ok(host_awaitable(
            py,
            Box::new(ReplaceHistory {
                engine: engine.clone(),
                messages,
                reason: reason.to_string(),
            }),
        )?
        .into_any())
    }

    /// `_stamp_run_outcome(event)`: a terminal `message_stop` with the
    /// run's outcome, its cause, the wind-down cause, the queued input left
    /// and when a recovery may follow; any other stop as it came.
    fn _stamp_run_outcome(slf: &Bound<'_, Self>, event: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let engine = slf.get().engine("_stamp_run_outcome")?;
        let event = crate::rt::callable::turn_event_from_py(&event)?;
        let stamped = protocore::runtime::query::stamp_run_outcome(engine, None, event)
            .map_err(|e| crate::rt::host_error::port_error_into_py(slf.py(), &e))?;
        crate::bind::leaves::events::turn_event_to_py(slf.py(), stamped)
    }

    /// `needs_emergency_compaction()`: the engine's manager asked about the
    /// prompt as it stands now (`prompt_tokens_now()`), against the
    /// emergency cliff.
    fn needs_emergency_compaction(slf: &Bound<'_, Self>) -> PyResult<bool> {
        let engine = slf.get().engine("needs_emergency_compaction")?;
        let history = engine.history();
        let messages = protocore::runtime::query::request::shared_messages(&history);
        Ok(engine.context_manager().needs_emergency_compaction(
            &messages,
            0,
            Some(engine.prompt_tokens_now()),
        ))
    }

    /// `effective_model_name`: the live model, or the configured one.
    #[getter]
    fn effective_model_name(slf: &Bound<'_, Self>) -> PyResult<String> {
        Ok(slf
            .get()
            .engine("effective_model_name")?
            .effective_model_name())
    }

    /// `request_overhead_tokens()`: the calibrated size of what the last
    /// request carried besides the history.
    fn request_overhead_tokens(slf: &Bound<'_, Self>) -> PyResult<i64> {
        Ok(slf
            .get()
            .engine("request_overhead_tokens")?
            .request_overhead_tokens())
    }

    /// `note_dispatched_history()`: remember the history the request being
    /// sent is built from.
    fn note_dispatched_history(slf: &Bound<'_, Self>) -> PyResult<()> {
        let engine = slf.get().engine("note_dispatched_history")?;
        let history = engine.history();
        engine.with_state_host(|s| s.dispatched_history = Some(history));
        Ok(())
    }

    /// `note_observed_prompt(model, prompt_tokens)`: anchor the prompt's size
    /// on the provider's count of the request just answered.
    fn note_observed_prompt(
        slf: &Bound<'_, Self>,
        model: String,
        prompt_tokens: i64,
    ) -> PyResult<()> {
        let engine = slf.get().engine("note_observed_prompt")?;
        engine.with_state_host(|s| {
            if let Some(prefix) = s.dispatched_history.clone()
                && prompt_tokens > 0
            {
                s.prompt_anchor = Some(protocore::runtime::query_engine::state::PromptAnchor {
                    model,
                    prompt_tokens,
                    prefix,
                });
            }
        });
        Ok(())
    }
}

const EVIDENCE: &str = "protocore.contracts.evidence";

fn evidence_class(name: &str) -> String {
    format!("{EVIDENCE}.{name}")
}

/// The verification lifecycle (`query_engine.py:2935-3120`); the two
/// coroutines, `seal_candidate_and_persist` and
/// `persist_verification_lifecycle`, are the Python class's (`wrapper.py`).
#[pymethods]
impl QueryEngineCore {
    /// `verification_lifecycle`: the immutable verification state.
    #[getter]
    fn verification_lifecycle(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let engine = slf.get().engine("verification_lifecycle")?;
        crate::compat::convert::model_to_host(
            slf.py(),
            &evidence_class("VerificationLifecycle"),
            &engine.verification_lifecycle(),
        )
    }

    /// `_engine_evidence_origin()`: this execution attempt's typed identity.
    fn _engine_evidence_origin(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let engine = slf.get().engine("_engine_evidence_origin")?;
        crate::compat::convert::model_to_host(
            slf.py(),
            &evidence_class("RunTreeOrigin"),
            &engine.engine_evidence_origin(),
        )
    }

    /// `replace_verification_lifecycle(value)`: install a restored
    /// lifecycle once it is bound to this engine's run tree.
    fn replace_verification_lifecycle(
        slf: &Bound<'_, Self>,
        value: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let engine = slf.get().engine("replace_verification_lifecycle")?;
        let value = crate::compat::convert::model_from_host(
            &value,
            &evidence_class("VerificationLifecycle"),
        )?;
        engine
            .replace_verification_lifecycle(value)
            .map_err(PyValueError::new_err)
    }

    /// `begin_evidence_collection(*, ledger_id)`.
    #[pyo3(signature = (*, ledger_id))]
    fn begin_evidence_collection(slf: &Bound<'_, Self>, ledger_id: &str) -> PyResult<()> {
        let engine = slf.get().engine("begin_evidence_collection")?;
        engine
            .begin_evidence_collection(ledger_id)
            .map_err(PyValueError::new_err)
    }

    /// `append_tool_evidence(records, *, producer=None)`.
    #[pyo3(signature = (records, *, producer = None))]
    fn append_tool_evidence(
        slf: &Bound<'_, Self>,
        records: Bound<'_, PyAny>,
        producer: Option<Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let engine = slf.get().engine("append_tool_evidence")?;
        let mut read = Vec::new();
        for record in records.try_iter()? {
            read.push(crate::compat::convert::model_from_host(
                &record?,
                &evidence_class("EvidenceRecord"),
            )?);
        }
        let producer: Option<protocore::contracts::evidence::EvidenceProducerBinding> =
            match producer.filter(|p| !p.is_none()) {
                Some(producer) => Some(crate::compat::convert::model_from_host(
                    &producer,
                    &evidence_class("EvidenceProducerBinding"),
                )?),
                None => None,
            };
        engine
            .append_tool_evidence(&read, producer.as_ref())
            .map_err(PyValueError::new_err)
    }

    /// `seal_candidate(candidate)`.
    fn seal_candidate(slf: &Bound<'_, Self>, candidate: Bound<'_, PyAny>) -> PyResult<()> {
        let engine = slf.get().engine("seal_candidate")?;
        let candidate = crate::compat::convert::model_from_host(
            &candidate,
            &evidence_class("CandidateBundle"),
        )?;
        engine
            .seal_candidate(candidate)
            .map_err(PyValueError::new_err)
    }

    /// `candidate_released_projection()`.
    fn candidate_released_projection(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let engine = slf.get().engine("candidate_released_projection")?;
        let projection = engine
            .candidate_released_projection()
            .map_err(PyValueError::new_err)?;
        crate::compat::convert::model_to_host(
            slf.py(),
            &evidence_class("CandidateReleasedProjection"),
            &projection,
        )
    }
}

/// A slot over one scalar field of the crate engine's state: a getter, and a
/// setter that takes only the field's type (anything else is the binding's
/// `UnbuiltError`, said by `__setattr__`).
macro_rules! scalar_slots {
    ($($name:literal => $ty:ty, |$s:ident| $field:expr;)*) => {
        [$({
            fn get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
                use pyo3::IntoPyObjectExt;
                engine.with_state_host(|$s| $field.clone()).into_py_any(py)
            }
            fn set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
                let value: $ty = value.extract()?;
                engine.with_state_host(|$s| $field = value);
                Ok(())
            }
            SlotAttr {
                name: $name,
                area: "engine-surface",
                get,
                set,
                del: None,
            }
        },)*]
    };
}

/// The private counters and latches of the pin's engine its tests read and
/// write, each over the crate engine's own field: a write is what the next
/// turn reads, and a re-arm starts it over with the state (`rearm.rs`
/// classifies each field).
pub(crate) fn register_slots(py: Python<'_>) -> PyResult<()> {
    let slots = scalar_slots! {
        // `skip_terminal_hooks` (`:1263`): the death-spiral guard.
        "skip_terminal_hooks" => bool, |s| s.skip_terminal_hooks;
        // `_consecutive_empty_responses` (`:1350`).
        "_consecutive_empty_responses" => i64, |s| s.consecutive_empty_responses;
        // The compaction attempts of the turn (`:1290-1300`).
        "_compaction_attempted_for_current_turn" => bool, |s| s.compaction_attempted_for_current_turn;
        "_reactive_compaction_attempted_for_current_turn" => bool,
            |s| s.reactive_compaction_attempted_for_current_turn;
        "_proactive_compaction_attempted_for_next_message" => bool,
            |s| s.proactive_compaction_attempted_for_next_message;
        // Proactive compaction's stand-down (`proactive_compaction_suspended`).
        "_proactive_suspension_gates_left" => i64, |s| s.proactive_suspension_gates_left;
        "_proactive_suspension_prompt_tokens" => i64, |s| s.proactive_suspension_prompt_tokens;
        // The recovery counters (`reset_recovery_state`, `:2780-2807`).
        "_max_output_recovery_count" => i64, |s| s.max_output_recovery_count;
        "_context_overflow_retry_max_tokens" => Option<i64>, |s| s.context_overflow_retry_max_tokens;
        "_context_overflow_corrective_retry_count" => i64, |s| s.context_overflow_corrective_retry_count;
        "_terminal_backstop_turn_active" => bool, |s| s.terminal_backstop_turn_active;
        // `_reset_per_turn_state`'s counters (`:1904-1970`).
        "_empty_completion_redrive_count" => i64, |s| s.per_turn.empty_completion_redrive_count;
        "_post_tool_empty_nudge_count" => i64, |s| s.per_turn.post_tool_empty_nudge_count;
    };
    for slot in slots {
        register(py, slot)?;
    }
    Ok(())
}
