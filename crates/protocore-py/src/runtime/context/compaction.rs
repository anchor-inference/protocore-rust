// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::HashSet;

use pyo3::exceptions::{PyAttributeError, PyRuntimeError};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule, PySet, PyTuple};

use protocore::contracts::llm::LLMObservabilityContext;
use protocore::contracts::types::Message;
use protocore::runtime::context::compaction::{
    self, _SummarisationUnit, CompactionState, SkipReason, Tier1Result, Tier2Result,
};

use crate::bridge::{PyBlobStore, PyLLMProvider, RaisedError};
use crate::compat::{json_to_py, register_submodule};
use crate::contracts::llm::observability_from_py;
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::types::{message_from_py, message_to_py};
use crate::coroutine::{self, NativeCoroutine};

// ---------------------------------------------------------------------------
// history plumbing
// ---------------------------------------------------------------------------

/// Read a history sequence into the native conversation type.
pub(crate) fn messages_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Vec<Message>> {
    let mut out = Vec::new();
    for item in obj.try_iter()? {
        out.push(message_from_py(&item?)?);
    }
    Ok(out)
}

/// Write a rewritten history back onto the caller's list.
///
/// A pass that only edits messages leaves the list length alone, so only the
/// slots that actually changed are replaced and every untouched message stays
/// the object the caller already holds. A pass that drops or replaces turns
/// changes the length, and the list is rebuilt.
pub(crate) fn write_history_back(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    before: &[Message],
    after: &[Message],
) -> PyResult<()> {
    // Written through the sequence the caller actually handed over, whatever
    // class it is. A run's transcript reaches this as its own live view rather
    // than as a plain list, and requiring one meant a pass computed its rewrite
    // and then dropped it: compaction ran, said what it had freed, and left the
    // transcript exactly as long as it found it.
    let length = history.len()?;
    if before.len() == after.len() && length == after.len() {
        for (idx, message) in after.iter().enumerate() {
            if before[idx] != *message {
                history.set_item(idx, message_to_py(py, message.clone())?)?;
            }
        }
        return Ok(());
    }
    let rebuilt = PyList::new(
        py,
        after
            .iter()
            .map(|m| message_to_py(py, m.clone()))
            .collect::<PyResult<Vec<_>>>()?,
    )?;
    // One replacement of the whole contents, so a view that refuses a piecemeal
    // edit still lands the rewrite; the clear-then-append path is what a
    // sequence without slice assignment gets.
    let whole = pyo3::types::PySlice::full(py);
    if history.set_item(whole, &rebuilt).is_ok() {
        return Ok(());
    }
    history.call_method0("clear")?;
    for item in rebuilt.iter() {
        history.call_method1("append", (item,))?;
    }
    Ok(())
}

fn exhausted(py: Python<'_>, message: &str) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py
            .import("protocore.runtime.context.compaction")?
            .getattr("CompactionExhaustedError")?;
        Ok(PyErr::from_value(cls.call1((message,))?))
    };
    built().unwrap_or_else(|_| PyRuntimeError::new_err(message.to_string()))
}

// ---------------------------------------------------------------------------
// results
// ---------------------------------------------------------------------------

/// Outcome of Tier 1 — tool-result truncation.
#[pyclass(
    frozen,
    subclass,
    name = "Tier1Result",
    module = "protocore.runtime.context.compaction"
)]
#[derive(Clone)]
pub(crate) struct PyTier1Result {
    inner: Tier1Result,
}

#[pymethods]
impl PyTier1Result {
    #[new]
    #[pyo3(signature = (tokens_freed, blob_refs_created, messages_modified))]
    fn new(tokens_freed: i64, blob_refs_created: Vec<String>, messages_modified: i64) -> Self {
        Self {
            inner: Tier1Result {
                tokens_freed,
                blob_refs_created,
                messages_modified,
            },
        }
    }

    #[getter]
    fn tokens_freed(&self) -> i64 {
        self.inner.tokens_freed
    }

    #[getter]
    fn blob_refs_created(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(py, &self.inner.blob_refs_created)?
            .into_any()
            .unbind())
    }

    #[getter]
    fn messages_modified(&self) -> i64 {
        self.inner.messages_modified
    }

    fn __setattr__(&self, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(PyAttributeError::new_err(format!(
            "cannot assign to field '{name}'"
        )))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "Tier1Result(tokens_freed={}, blob_refs_created={:?}, messages_modified={})",
            self.inner.tokens_freed, self.inner.blob_refs_created, self.inner.messages_modified
        )
    }
}

/// Outcome of Tier 2 — old-turn summarisation.
#[pyclass(
    frozen,
    subclass,
    name = "Tier2Result",
    module = "protocore.runtime.context.compaction"
)]
#[derive(Clone)]
pub(crate) struct PyTier2Result {
    inner: Tier2Result,
}

#[pymethods]
impl PyTier2Result {
    #[new]
    #[pyo3(signature = (turns_summarised, tokens_freed))]
    fn new(turns_summarised: i64, tokens_freed: i64) -> Self {
        Self {
            inner: Tier2Result {
                turns_summarised,
                tokens_freed,
            },
        }
    }

    #[getter]
    fn turns_summarised(&self) -> i64 {
        self.inner.turns_summarised
    }

    #[getter]
    fn tokens_freed(&self) -> i64 {
        self.inner.tokens_freed
    }

    fn __setattr__(&self, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(PyAttributeError::new_err(format!(
            "cannot assign to field '{name}'"
        )))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "Tier2Result(turns_summarised={}, tokens_freed={})",
            self.inner.turns_summarised, self.inner.tokens_freed
        )
    }
}

pub(crate) fn tier1_to_py(py: Python<'_>, inner: Tier1Result) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, PyTier1Result { inner })?.into_any())
}

pub(crate) fn tier2_to_py(py: Python<'_>, inner: Tier2Result) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, PyTier2Result { inner })?.into_any())
}

/// One compaction attempt's combined outcome.
///
/// Carries the provenance a caller needs for its compaction events.
#[pyclass(
    subclass,
    name = "CompactionAttempt",
    module = "protocore.runtime.context.compaction"
)]
pub(crate) struct PyCompactionAttempt {
    #[pyo3(get, set)]
    tier1: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    tier2: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    tokens_before: i64,
    #[pyo3(get, set)]
    tokens_after: i64,
}

#[pymethods]
impl PyCompactionAttempt {
    #[new]
    #[pyo3(signature = (tier1=None, tier2=None, tokens_before=0, tokens_after=0))]
    fn new(
        tier1: Option<Py<PyAny>>,
        tier2: Option<Py<PyAny>>,
        tokens_before: i64,
        tokens_after: i64,
    ) -> Self {
        Self {
            tier1,
            tier2,
            tokens_before,
            tokens_after,
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "CompactionAttempt(tokens_before={}, tokens_after={})",
            self.tokens_before, self.tokens_after
        )
    }
}

/// Per-engine compaction state — counts retries and tracks summarised ids.
///
/// The collections are the caller's own, because a host reads and edits them
/// between passes and persists them across a snapshot.
#[pyclass(
    subclass,
    name = "CompactionState",
    module = "protocore.runtime.context.compaction"
)]
pub(crate) struct PyCompactionState {
    #[pyo3(get, set)]
    retry_count: i64,
    #[pyo3(get, set)]
    summarised_turn_ids: Py<PyAny>,
    #[pyo3(get, set)]
    blob_refs_created: Py<PyAny>,
}

#[pymethods]
impl PyCompactionState {
    #[new]
    #[pyo3(signature = (retry_count=0, summarised_turn_ids=None, blob_refs_created=None))]
    fn new(
        py: Python<'_>,
        retry_count: i64,
        summarised_turn_ids: Option<Py<PyAny>>,
        blob_refs_created: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let ids = match summarised_turn_ids {
            Some(ids) => ids,
            None => PySet::empty(py)?.into_any().unbind(),
        };
        let refs = match blob_refs_created {
            Some(refs) => refs,
            None => PyList::empty(py).into_any().unbind(),
        };
        Ok(Self {
            retry_count,
            summarised_turn_ids: ids,
            blob_refs_created: refs,
        })
    }

    fn reset_retries(&mut self) {
        self.retry_count = 0;
    }

    fn __repr__(&self) -> String {
        format!("CompactionState(retry_count={})", self.retry_count)
    }
}

impl PyCompactionState {
    fn read(&self, py: Python<'_>) -> PyResult<CompactionState> {
        let mut summarised_turn_ids = HashSet::new();
        for item in self.summarised_turn_ids.bind(py).try_iter()? {
            summarised_turn_ids.insert(item?.extract::<String>()?);
        }
        let mut blob_refs_created = Vec::new();
        for item in self.blob_refs_created.bind(py).try_iter()? {
            blob_refs_created.push(item?.extract::<String>()?);
        }
        Ok(CompactionState {
            retry_count: self.retry_count,
            summarised_turn_ids,
            blob_refs_created,
        })
    }

    /// Push back what a pass added, without disturbing what the caller holds.
    fn merge(&mut self, py: Python<'_>, state: &CompactionState) -> PyResult<()> {
        self.retry_count = state.retry_count;
        let ids = self.summarised_turn_ids.bind(py);
        let mut known: HashSet<String> = HashSet::new();
        for item in ids.try_iter()? {
            known.insert(item?.extract::<String>()?);
        }
        for id in &state.summarised_turn_ids {
            if !known.contains(id) {
                ids.call_method1("add", (id,))?;
            }
        }
        let refs = self.blob_refs_created.bind(py);
        let held = refs.len()?;
        for blob_ref in state.blob_refs_created.iter().skip(held) {
            refs.call_method1("append", (blob_ref,))?;
        }
        Ok(())
    }
}

/// One atomic compaction unit: the history positions that move together.
#[pyclass(
    frozen,
    subclass,
    name = "_SummarisationUnit",
    module = "protocore.runtime.context.compaction"
)]
pub(crate) struct PySummarisationUnit {
    inner: _SummarisationUnit,
}

#[pymethods]
impl PySummarisationUnit {
    #[new]
    fn new(anchor_idx: usize, indices: Vec<usize>) -> Self {
        Self {
            inner: _SummarisationUnit {
                anchor_idx,
                indices,
            },
        }
    }

    #[getter]
    fn anchor_idx(&self) -> usize {
        self.inner.anchor_idx
    }

    #[getter]
    fn indices(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(py, &self.inner.indices)?.into_any().unbind())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "_SummarisationUnit(anchor_idx={}, indices={:?})",
            self.inner.anchor_idx, self.inner.indices
        )
    }
}

// ---------------------------------------------------------------------------
// pure functions
// ---------------------------------------------------------------------------

/// Build the summariser JSON schema with the tunable maximum summary length.
#[pyfunction]
#[pyo3(name = "build_summary_schema")]
fn build_summary_schema_py(py: Python<'_>, rc: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let snapshot = snapshot_from_py(&rc)?;
    json_to_py(py, &compaction::build_summary_schema(&snapshot))
}

/// Redact the known injection patterns before sending text to the summariser.
#[pyfunction]
#[pyo3(name = "_strip_injection_patterns")]
fn strip_injection_patterns_py(text: &str) -> String {
    compaction::_strip_injection_patterns(text)
}

/// The estimation text for one content block.
#[pyfunction]
#[pyo3(name = "_block_text_for_estimation")]
fn block_text_for_estimation_py(block: Bound<'_, PyAny>) -> PyResult<String> {
    let holder = Message {
        role: protocore::contracts::types::MessageRole::Assistant,
        content_blocks: vec![crate::contracts::types::block_from_py(&block)?],
        reasoning_content: None,
        created_at: protocore::contracts::types::utc_now(),
        metadata: Default::default(),
    };
    Ok(compaction::_block_text_for_estimation(
        &holder.content_blocks[0],
    ))
}

/// The concatenated text used for estimation and for the summariser.
#[pyfunction]
#[pyo3(name = "_message_text_for_estimation")]
fn message_text_for_estimation_py(
    message: Bound<'_, PyAny>,
    rc: Bound<'_, PyAny>,
) -> PyResult<String> {
    let message = message_from_py(&message)?;
    let snapshot = snapshot_from_py(&rc)?;
    Ok(compaction::_message_text_for_estimation(
        &message, &snapshot,
    ))
}

/// Estimate the token weight of a single message, exhaustively.
#[pyfunction]
#[pyo3(name = "estimate_message_tokens")]
fn estimate_message_tokens_py(message: Bound<'_, PyAny>, rc: Bound<'_, PyAny>) -> PyResult<i64> {
    let message = message_from_py(&message)?;
    let snapshot = snapshot_from_py(&rc)?;
    Ok(compaction::estimate_message_tokens(&message, &snapshot))
}

/// A durable dedup key for one turn.
#[pyfunction]
#[pyo3(name = "_stable_turn_key")]
fn stable_turn_key_py(message: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(compaction::_stable_turn_key(&message_from_py(&message)?))
}

/// The index of the most recent assistant tool-use turn, if any.
#[pyfunction]
#[pyo3(name = "current_tool_batch_protect_index")]
fn current_tool_batch_protect_index_py(history: Bound<'_, PyAny>) -> PyResult<Option<usize>> {
    let history = messages_from_py(&history)?;
    Ok(compaction::current_tool_batch_protect_index(&history))
}

/// The eligible region's upper bound, honouring the keep window and the guard.
#[pyfunction]
#[pyo3(name = "_effective_eligible_upper")]
#[pyo3(signature = (history, keep, protect_tail_from_index))]
fn effective_eligible_upper_py(
    history: Bound<'_, PyAny>,
    keep: i64,
    protect_tail_from_index: Option<i64>,
) -> PyResult<usize> {
    let history = messages_from_py(&history)?;
    Ok(compaction::_effective_eligible_upper(
        &history,
        keep,
        protect_tail_from_index.map(|i| i.max(0) as usize),
    ))
}

/// Whether a message is an already-produced summary.
#[pyfunction]
#[pyo3(name = "_is_compaction_summary")]
fn is_compaction_summary_py(message: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(compaction::_is_compaction_summary(&message_from_py(
        &message,
    )?))
}

/// A head-and-tail excerpt of `text`, capped.
#[pyfunction]
#[pyo3(name = "_content_preview")]
fn content_preview_py(text: &str, max_chars: i64) -> String {
    compaction::_content_preview(text, max_chars)
}

/// The index of the first user turn — the original task — if any.
#[pyfunction]
#[pyo3(name = "_first_user_turn_index")]
fn first_user_turn_index_py(history: Bound<'_, PyAny>) -> PyResult<Option<usize>> {
    let history = messages_from_py(&history)?;
    Ok(compaction::_first_user_turn_index(&history))
}

/// Partition the eligible region into atomic tool-pairing units.
#[pyfunction]
#[pyo3(name = "_build_summarisation_units")]
#[pyo3(signature = (history, eligible_upper, *, protected_indices=None))]
fn build_summarisation_units_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    eligible_upper: usize,
    protected_indices: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let history = messages_from_py(&history)?;
    let mut protected: HashSet<usize> = HashSet::new();
    if let Some(indices) = protected_indices {
        for item in indices.try_iter()? {
            protected.insert(item?.extract::<usize>()?);
        }
    }
    let units = compaction::_build_summarisation_units(&history, eligible_upper, &protected);
    let wrapped: Vec<Py<PyAny>> = units
        .into_iter()
        .map(|inner| Ok(Py::new(py, PySummarisationUnit { inner })?.into_any()))
        .collect::<PyResult<_>>()?;
    Ok(PyList::new(py, wrapped)?.into_any().unbind())
}

/// Map each tool-call id to the name of the tool that produced it.
///
/// Read by the truncation pass so a shed tool result names the tool it came
/// from — the model can then re-fetch it. A result whose originating call is no
/// longer in history maps to nothing, which is honest: there is nothing left to
/// name.
#[pyfunction]
#[pyo3(name = "_tool_name_by_call_id")]
fn tool_name_by_call_id_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
) -> PyResult<Py<pyo3::types::PyDict>> {
    let history = messages_from_py(&history)?;
    let out = pyo3::types::PyDict::new(py);
    for (call_id, name) in compaction::_tool_name_by_call_id(&history) {
        out.set_item(call_id, name)?;
    }
    Ok(out.unbind())
}

/// The history positions of turns seeded from a previous run.
///
/// Withheld from the lossy summarisation pass, so a summary never collapses
/// seeded prior-run content into an untagged compacted turn — which would both
/// defeat the filter that keeps prior-run content from being persisted again
/// and rewrite that conversation under the new run's id.
#[pyfunction]
#[pyo3(name = "_session_history_seed_indices")]
fn session_history_seed_indices_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let history = messages_from_py(&history)?;
    let mut indices: Vec<usize> = compaction::_session_history_seed_indices(&history)
        .into_iter()
        .collect();
    indices.sort_unstable();
    Ok(pyo3::types::PyFrozenSet::new(py, indices)?
        .into_any()
        .unbind())
}

/// The history positions of the frozen reference blocks.
///
/// A truncation-only shed surface: over budget they become a recoverable
/// placeholder that still points at the blob. The summarisation pass must never
/// collapse them — un-blobbed that loses frozen bootstrap context, and blobbed
/// the placeholder is the only pointer left to the blob.
#[pyfunction]
#[pyo3(name = "_compaction_reference_indices")]
fn compaction_reference_indices_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let history = messages_from_py(&history)?;
    let mut indices: Vec<usize> = compaction::_compaction_reference_indices(&history)
        .into_iter()
        .collect();
    indices.sort_unstable();
    Ok(pyo3::types::PyFrozenSet::new(py, indices)?
        .into_any()
        .unbind())
}

// ---------------------------------------------------------------------------
// asynchronous entry points
// ---------------------------------------------------------------------------

/// Replace large tool-result blocks with blobbed wire-format placeholders.
#[pyfunction]
#[pyo3(name = "run_tier1_truncation")]
#[pyo3(signature = (history, blob_store, tenant_id, rc, truncation_threshold_tokens, *, keep_recent_turns=None, protect_tail_from_index=None))]
#[allow(clippy::too_many_arguments)]
fn run_tier1_truncation_py(
    py: Python<'_>,
    history: Py<PyAny>,
    blob_store: Py<PyAny>,
    tenant_id: String,
    rc: Bound<'_, PyAny>,
    truncation_threshold_tokens: i64,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
) -> PyResult<Py<NativeCoroutine>> {
    let snapshot = snapshot_from_py(&rc)?;
    let before = messages_from_py(history.bind(py))?;
    let shared = coroutine::shared();
    let raised = RaisedError::new();
    let store = PyBlobStore::new(blob_store, shared.clone(), raised.clone());
    let protect = protect_tail_from_index.map(|i| i.max(0) as usize);

    let driven = async move {
        let mut working = before.clone();
        let outcome = compaction::run_tier1_truncation(
            &mut working,
            &store,
            &tenant_id,
            &snapshot,
            truncation_threshold_tokens,
            keep_recent_turns,
            protect,
        )
        .await;
        Python::attach(|py| {
            write_history_back(py, history.bind(py), &before, &working)?;
            match outcome {
                Ok(result) => tier1_to_py(py, result),
                Err(err) => Err(raised.take_or(PyRuntimeError::new_err(err.to_string()))),
            }
        })
    };
    NativeCoroutine::spawn(py, shared, driven)
}

/// Summarise old turns via the compaction provider.
#[pyfunction]
#[pyo3(name = "run_tier2_summarisation")]
#[pyo3(signature = (history, compaction_llm, state, rc, *, model_name, observability=None, protect_tail_from_index=None, free_target_tokens=None))]
#[allow(clippy::too_many_arguments)]
fn run_tier2_summarisation_py(
    py: Python<'_>,
    history: Py<PyAny>,
    compaction_llm: Py<PyAny>,
    state: Py<PyCompactionState>,
    rc: Bound<'_, PyAny>,
    model_name: String,
    observability: Option<Bound<'_, PyAny>>,
    protect_tail_from_index: Option<i64>,
    free_target_tokens: Option<i64>,
) -> PyResult<Py<NativeCoroutine>> {
    let snapshot = snapshot_from_py(&rc)?;
    let before = messages_from_py(history.bind(py))?;
    let observability: Option<LLMObservabilityContext> = match observability {
        None => None,
        Some(obj) if obj.is_none() => None,
        Some(obj) => Some(observability_from_py(&obj)?),
    };
    let mut pure_state = state.borrow(py).read(py)?;
    let shared = coroutine::shared();
    let raised = RaisedError::new();
    let provider = PyLLMProvider::new(compaction_llm, shared.clone(), raised.clone());
    let protect = protect_tail_from_index.map(|i| i.max(0) as usize);

    let driven = async move {
        let mut working = before.clone();
        let mut skipped: Vec<(usize, SkipReason)> = Vec::new();
        let result = compaction::run_tier2_summarisation(
            &mut working,
            &provider,
            &mut pure_state,
            &snapshot,
            &model_name,
            observability,
            protect,
            free_target_tokens,
            |anchor_idx, reason| skipped.push((anchor_idx, reason)),
        )
        .await;
        Python::attach(|py| {
            write_history_back(py, history.bind(py), &before, &working)?;
            state.borrow_mut(py).merge(py, &pure_state)?;
            report_skips(py, &skipped);
            tier2_to_py(py, result)
        })
    };
    NativeCoroutine::spawn(py, shared, driven)
}

/// Report the units a pass could not use a summary for.
///
/// Each one already left the history untouched, so the record exists for the
/// operator rather than for the algorithm.
pub(crate) fn report_skips(py: Python<'_>, skipped: &[(usize, SkipReason)]) {
    if skipped.is_empty() {
        return;
    }
    let report = || -> PyResult<()> {
        let logging = py.import("logging")?;
        let logger =
            logging.call_method1("getLogger", ("protocore.runtime.context.compaction",))?;
        if logger.getattr("level")?.extract::<i32>()? == 0 {
            logger.call_method1("setLevel", (logging.getattr("WARNING")?,))?;
        }
        for (anchor_idx, reason) in skipped {
            let described = match reason {
                SkipReason::SummariserFailed => "the summariser call failed",
                SkipReason::MalformedEnvelope => {
                    "the summary response looked like JSON but would not parse"
                }
                SkipReason::EnvelopeWithoutSummary => {
                    "the summary response carried no 'summary' string field"
                }
            };
            logger.call_method1(
                "warning",
                (
                    "tier2 skipped unit anchor_idx=%s: %s",
                    *anchor_idx,
                    described,
                ),
            )?;
        }
        Ok(())
    };
    if let Err(err) = report() {
        err.restore(py);
        PyErr::fetch(py);
    }
}

pub(crate) fn attempt_to_py(
    py: Python<'_>,
    attempt: compaction::CompactionAttempt,
) -> PyResult<Py<PyAny>> {
    let tier1 = match attempt.tier1 {
        Some(t) => Some(tier1_to_py(py, t)?),
        None => None,
    };
    let tier2 = match attempt.tier2 {
        Some(t) => Some(tier2_to_py(py, t)?),
        None => None,
    };
    Ok(Py::new(
        py,
        PyCompactionAttempt {
            tier1,
            tier2,
            tokens_before: attempt.tokens_before,
            tokens_after: attempt.tokens_after,
        },
    )?
    .into_any())
}

pub(crate) fn exhausted_error(py: Python<'_>, message: &str) -> PyErr {
    exhausted(py, message)
}

pub(crate) fn state_read(
    py: Python<'_>,
    state: &Py<PyCompactionState>,
) -> PyResult<CompactionState> {
    state.borrow(py).read(py)
}

pub(crate) fn state_merge(
    py: Python<'_>,
    state: &Py<PyCompactionState>,
    pure: &CompactionState,
) -> PyResult<()> {
    state.borrow_mut(py).merge(py, pure)
}

/// Whether a tool result's content is already a compacted placeholder.
#[pyfunction]
#[pyo3(name = "_content_is_already_compacted")]
fn content_is_already_compacted_py(text: &str) -> bool {
    compaction::_content_is_already_compacted(text)
}

/// The call ids of every tool-use block on a turn.
#[pyfunction]
#[pyo3(name = "_tool_use_ids")]
fn tool_use_ids_py(py: Python<'_>, message: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let message = message_from_py(&message)?;
    Ok(
        pyo3::types::PyTuple::new(py, compaction::_tool_use_ids(&message))?
            .into_any()
            .unbind(),
    )
}

/// The call ids of every tool-result block on a turn.
#[pyfunction]
#[pyo3(name = "_tool_result_ids")]
fn tool_result_ids_py(py: Python<'_>, message: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let message = message_from_py(&message)?;
    Ok(
        pyo3::types::PyTuple::new(py, compaction::_tool_result_ids(&message))?
            .into_any()
            .unbind(),
    )
}

/// The replacement body a summarised unit is written into.
///
/// One statement of the wrapper, so the floor below and the replacement itself
/// stay byte for byte in step.
#[pyfunction]
#[pyo3(name = "_wrap_compaction_summary")]
fn wrap_compaction_summary_py(anchor_key: &str, summary_text: &str) -> String {
    compaction::_wrap_compaction_summary(anchor_key, summary_text)
}

/// What an empty wrapper weighs, which is the smallest a replacement can be.
///
/// A unit at or below this cannot be made smaller by summarising it, so it is
/// skipped before any call is spent on it.
#[pyfunction]
#[pyo3(name = "_compaction_wrapper_floor_tokens")]
fn compaction_wrapper_floor_tokens_py(anchor_key: &str, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    let rc = crate::contracts::runtime_constants::snapshot_from_py(rc)?;
    Ok(compaction::_compaction_wrapper_floor_tokens(
        anchor_key, &rc,
    ))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "compaction",
        "protocore._native.runtime.context.compaction",
    )?;
    m.add_class::<PyTier1Result>()?;
    m.add_class::<PyTier2Result>()?;
    m.add_class::<PyCompactionAttempt>()?;
    m.add_class::<PyCompactionState>()?;
    m.add_class::<PySummarisationUnit>()?;
    m.add_function(wrap_pyfunction!(build_summary_schema_py, &m)?)?;
    m.add_function(wrap_pyfunction!(strip_injection_patterns_py, &m)?)?;
    m.add_function(wrap_pyfunction!(block_text_for_estimation_py, &m)?)?;
    m.add_function(wrap_pyfunction!(message_text_for_estimation_py, &m)?)?;
    m.add_function(wrap_pyfunction!(estimate_message_tokens_py, &m)?)?;
    m.add_function(wrap_pyfunction!(stable_turn_key_py, &m)?)?;
    m.add_function(wrap_pyfunction!(current_tool_batch_protect_index_py, &m)?)?;
    m.add_function(wrap_pyfunction!(effective_eligible_upper_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_compaction_summary_py, &m)?)?;
    m.add_function(wrap_pyfunction!(content_preview_py, &m)?)?;
    m.add_function(wrap_pyfunction!(first_user_turn_index_py, &m)?)?;
    m.add_function(wrap_pyfunction!(build_summarisation_units_py, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_name_by_call_id_py, &m)?)?;
    m.add_function(wrap_pyfunction!(session_history_seed_indices_py, &m)?)?;
    m.add_function(wrap_pyfunction!(compaction_reference_indices_py, &m)?)?;
    m.add_function(wrap_pyfunction!(run_tier1_truncation_py, &m)?)?;
    m.add_function(wrap_pyfunction!(run_tier2_summarisation_py, &m)?)?;
    for function in [
        wrap_pyfunction!(content_is_already_compacted_py, &m)?,
        wrap_pyfunction!(tool_use_ids_py, &m)?,
        wrap_pyfunction!(tool_result_ids_py, &m)?,
        wrap_pyfunction!(wrap_compaction_summary_py, &m)?,
        wrap_pyfunction!(compaction_wrapper_floor_tokens_py, &m)?,
    ] {
        m.add_function(function)?;
    }
    m.add(
        "INJECTION_PATTERNS",
        pyo3::types::PyTuple::new(m.py(), compaction::INJECTION_PATTERNS)?,
    )?;
    m.add("_INJECTION_REPLACEMENT", compaction::INJECTION_REPLACEMENT)?;
    Ok(())
}
