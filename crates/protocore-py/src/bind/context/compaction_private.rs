// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The private names of `protocore.runtime.context.compaction`: the crate's
//! own helpers the tiers run on, called as the pin's module calls them.
//!
//! A helper that reads messages takes the caller's objects and, where the
//! pin answers with messages of the history, answers with those same
//! objects. A helper the pin awaits is a native coroutine over the bridge's
//! trampoline (`rt::host_awaitable`), as the tiers are: the arguments are
//! read when it is first stepped, and every call into the host's store or
//! summariser goes through the compat adapters in the awaiting task.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::future::BoxFuture;
use pyo3::exceptions::{PyIndexError, PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyString, PyTuple};

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{CompactionSourceRef, ContentBlock, Message, ToolResultBlock};
use protocore::ports::prompts::PromptTemplateProvider;
use protocore::runtime::context::compaction::{
    self as cp, CompactionStore, FloorOptions, SummarisationUnit, SummaryOutcome, Tier2Options,
    estimate, floor, fold, summariser, tier2, units,
};

use super::models::{History, core_of};
use super::tiers::{PyCompactionState, PySummarisationUnit, tier_error};
use crate::bind::context_manager::common::{
    HostModel, cx_of, message_of, message_to_py, messages_of, ports_with,
};
use crate::bind::leaves::{add_function, publish_lazy};
use crate::compat::detect;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::surface::namespace;
use crate::types::pydantic::py_to_value;
use crate::types::runtime_constants::snapshot_of;

const COMPACTION: &str = "protocore.runtime.context.compaction";

crate::native_dataclass!(
    PySummaryOutcome,
    "_SummaryOutcome",
    "protocore.runtime.context.compaction",
    subclass
);

crate::native_dataclass!(
    PyTier2Plan,
    "_Tier2Plan",
    "protocore.runtime.context.compaction",
    subclass
);

// ---- reading the caller's values ---------------------------------------------

/// The crate's block of a facade content block, read through its dump.
fn block_of(block: &Bound<'_, PyAny>) -> PyResult<ContentBlock> {
    if !block.hasattr("model_dump")? {
        return Err(PyTypeError::new_err(format!(
            "expected a content block, got {}",
            block.get_type().name()?
        )));
    }
    let kwargs = PyDict::new(block.py());
    kwargs.set_item("mode", "json")?;
    let value = py_to_value(&block.call_method("model_dump", (), Some(&kwargs))?)?;
    serde_json::from_value(value)
        .map_err(|e| PyTypeError::new_err(format!("not a content block: {e}")))
}

/// A position the pin would index a history with: a negative one counts from
/// the end, and one outside the history is the list's `IndexError`.
fn position(index: i64, len: usize) -> PyResult<usize> {
    let at = if index < 0 { index + len as i64 } else { index };
    usize::try_from(at)
        .ok()
        .filter(|at| *at < len)
        .ok_or_else(|| PyIndexError::new_err("list index out of range"))
}

/// An `eligible_upper` the pin hands `range()`: negative selects nothing.
fn upper(eligible_upper: i64) -> usize {
    usize::try_from(eligible_upper.max(0)).unwrap_or(usize::MAX)
}

/// A `_SummarisationUnit` of the crate's unit.
fn py_unit(py: Python<'_>, unit: &SummarisationUnit) -> PyResult<Py<PySummarisationUnit>> {
    Py::new(
        py,
        PySummarisationUnit::of(
            unit.anchor_idx.into_pyobject(py)?.into_any().unbind(),
            PyTuple::new(py, &unit.indices)?.into_any().unbind(),
        ),
    )
}

/// The crate's unit of a `_SummarisationUnit` (or any object with its two
/// attributes); an empty unit is the `IndexError` the pin's indexing raises.
fn unit_of(unit: &Bound<'_, PyAny>, len: usize) -> PyResult<SummarisationUnit> {
    let anchor: i64 = unit.getattr("anchor_idx")?.extract()?;
    let mut indices = Vec::new();
    for index in unit.getattr("indices")?.try_iter()? {
        indices.push(position(index?.extract()?, len)?);
    }
    if indices.is_empty() {
        return Err(PyIndexError::new_err("tuple index out of range"));
    }
    Ok(SummarisationUnit {
        anchor_idx: position(anchor, len)?,
        indices,
    })
}

/// A `_SummaryOutcome` of the crate's outcome.
fn py_outcome(py: Python<'_>, outcome: &SummaryOutcome) -> PyResult<Py<PyAny>> {
    let replacement = match &outcome.replacement {
        Some(message) => message_to_py(py, &Arc::new(message.clone()))?,
        None => py.None(),
    };
    let values = vec![
        PyString::new(py, &outcome.anchor_key).into_any().unbind(),
        replacement,
        outcome.tokens_freed.into_pyobject(py)?.into_any().unbind(),
        pyo3::types::PyBool::new(py, outcome.repeatable_failure)
            .to_owned()
            .into_any()
            .unbind(),
        PyString::new(py, &outcome.failure).into_any().unbind(),
        PyString::new(py, &outcome.recovered).into_any().unbind(),
        PyString::new(py, &outcome.pointer).into_any().unbind(),
    ];
    Ok(Py::new(py, PySummaryOutcome::of(values))?.into_any())
}

// ---- token estimates -----------------------------------------------------------

/// `_block_text_for_estimation(block)`.
#[pyfunction]
fn _block_text_for_estimation(block: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(cp::block_text_for_estimation(&block_of(block)?).into_owned())
}

/// `_token_estimate_signature(rc)`: the ratios and the flat image cost.
#[pyfunction]
fn _token_estimate_signature<'py>(
    py: Python<'py>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let rc = snapshot_of(rc)?;
    let ratios = [
        rc.token_count_chars_per_token_latin,
        rc.token_count_chars_per_token_cyrillic,
        rc.token_count_chars_per_token_cyrillic_json_escape,
        rc.token_count_chars_per_token_cjk,
        rc.token_count_chars_per_token_json_struct,
    ];
    let mut items: Vec<Bound<'py, PyAny>> = ratios
        .iter()
        .map(|r| pyo3::types::PyFloat::new(py, *r).into_any())
        .collect();
    items.push(rc.token_count_image_tokens.into_pyobject(py)?.into_any());
    PyTuple::new(py, items)
}

/// `_estimate_message_tokens_uncached(message, rc)`.
#[pyfunction]
fn _estimate_message_tokens_uncached(
    message: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<i64> {
    Ok(estimate::estimate_message_tokens_uncached(
        &*message_of(message)?,
        &*snapshot_of(rc)?,
    ))
}

/// `_reasoning_items_tokens(message, rc)`.
#[pyfunction]
fn _reasoning_items_tokens(message: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(estimate::reasoning_items_tokens(
        &*message_of(message)?,
        &*snapshot_of(rc)?,
    ))
}

/// `_CachedEstimate(message, signature, tokens)`: one remembered estimate,
/// holding its message by a weak reference (`message` is the reference).
#[pyclass(
    subclass,
    name = "_CachedEstimate",
    module = "protocore.runtime.context.compaction"
)]
pub(crate) struct PyCachedEstimate {
    #[pyo3(get, set)]
    message: Py<PyAny>,
    #[pyo3(get, set)]
    signature: Py<PyAny>,
    #[pyo3(get, set)]
    tokens: Py<PyAny>,
}

crate::gc::gc_class!(PyCachedEstimate {
    traverse: [message, signature, tokens]
});

#[pymethods]
impl PyCachedEstimate {
    #[new]
    fn new(
        py: Python<'_>,
        message: &Bound<'_, PyAny>,
        signature: Py<PyAny>,
        tokens: Py<PyAny>,
    ) -> PyResult<Self> {
        Ok(Self {
            message: py
                .import("weakref")?
                .getattr("ref")?
                .call1((message,))?
                .unbind(),
            signature,
            tokens,
        })
    }

    #[classattr]
    fn __slots__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, ["message", "signature", "tokens"])?.unbind())
    }
}

// ---- tier 1 ------------------------------------------------------------------

/// `_content_is_already_compacted(text)`.
#[pyfunction]
fn _content_is_already_compacted(text: &str) -> bool {
    cp::content_is_already_compacted(text)
}

/// `_effective_eligible_upper(history, keep, protect_tail_from_index, rc)`.
#[pyfunction]
fn _effective_eligible_upper(
    history: &Bound<'_, PyAny>,
    keep: i64,
    protect_tail_from_index: Option<i64>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<usize> {
    Ok(cp::effective_eligible_upper(
        &messages_of(history)?,
        keep,
        protect_tail_from_index,
        &*snapshot_of(rc)?,
    ))
}

/// `_content_preview(text, max_chars)`.
#[pyfunction]
fn _content_preview(text: &str, max_chars: i64) -> String {
    cp::content_preview(text, max_chars)
}

/// `_tier1_sheds_reasoning(message, rc)`.
#[pyfunction]
fn _tier1_sheds_reasoning(message: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::tier1_sheds_reasoning(
        &*message_of(message)?,
        &*snapshot_of(rc)?,
    ))
}

/// `_tier1_reference_candidate(message, rc)`.
#[pyfunction]
fn _tier1_reference_candidate(message: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::tier1_reference_candidate(
        &*message_of(message)?,
        &*snapshot_of(rc)?,
    ))
}

/// `_tier1_sheds_result(block, rc, threshold)`.
#[pyfunction]
fn _tier1_sheds_result(
    block: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    threshold: i64,
) -> PyResult<bool> {
    Ok(cp::tier1_sheds_result(
        &block_of(block)?,
        &*snapshot_of(rc)?,
        threshold,
    ))
}

/// A compaction error raised as the pin raises it.
fn raise(py: Python<'_>, error: cp::CompactionError) -> PyErr {
    match tier_error(error) {
        TurnFailure::Raise(make) => make(py),
        TurnFailure::Port(e) => crate::rt::host_error::port_error_into_py(py, &e),
        _ => PyRuntimeError::new_err("the compaction helper was cancelled"),
    }
}

/// `_age_mask_candidates(history, eligible_upper, rc)`.
#[pyfunction]
fn _age_mask_candidates(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    eligible_upper: i64,
    rc: &Bound<'_, PyAny>,
) -> PyResult<Vec<usize>> {
    cp::age_mask_candidates(
        &messages_of(history)?,
        upper(eligible_upper),
        &*snapshot_of(rc)?,
    )
    .map_err(|e| raise(py, e))
}

/// `_kept_read_ids(history, rc)`.
#[pyfunction]
fn _kept_read_ids<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let ids =
        cp::kept_read_ids(&messages_of(history)?, &*snapshot_of(rc)?).map_err(|e| raise(py, e))?;
    PyFrozenSet::new(py, ids)
}

/// `_keep_reads_matcher(pattern)`: the pattern compiled by `re`, as the pin
/// hands it to its caller; the crate's matcher is checked too, so a pattern
/// the tiers could not run is refused here as well.
#[pyfunction]
fn _keep_reads_matcher<'py>(py: Python<'py>, pattern: &str) -> PyResult<Bound<'py, PyAny>> {
    let compiled = py.import("re")?.call_method1("compile", (pattern,))?;
    cp::keep_reads_matcher(pattern).map_err(|e| raise(py, e))?;
    Ok(compiled)
}

/// `_masked_text(ref, preview, distinct)`.
#[pyfunction]
fn _masked_text(
    r#ref: &Bound<'_, PyAny>,
    preview: &str,
    distinct: Vec<String>,
) -> PyResult<String> {
    let reference: CompactionSourceRef = core_of(r#ref, "CompactionSourceRef")?;
    Ok(cp::masked_text(&reference, preview, &distinct))
}

// ---- tool pairing and the protected set -----------------------------------------

/// `_tool_use_ids(message)`.
#[pyfunction]
fn _tool_use_ids<'py>(
    py: Python<'py>,
    message: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(
        py,
        units::tool_use_ids(&*message_of(message)?).collect::<Vec<_>>(),
    )
}

/// `_tool_result_ids(message)`.
#[pyfunction]
fn _tool_result_ids<'py>(
    py: Python<'py>,
    message: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(
        py,
        units::tool_result_ids(&*message_of(message)?).collect::<Vec<_>>(),
    )
}

/// `_compaction_reference_indices(history)`.
#[pyfunction]
fn _compaction_reference_indices<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    PyFrozenSet::new(
        py,
        units::compaction_reference_indices(&messages_of(history)?),
    )
}

/// `_compaction_wrapper_floor_tokens(anchor_key, rc)`.
#[pyfunction]
fn _compaction_wrapper_floor_tokens(anchor_key: &str, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(cp::compaction_wrapper_floor_tokens(
        anchor_key,
        &*snapshot_of(rc)?,
    ))
}

/// `_operator_turn_indices(history)`.
#[pyfunction]
fn _operator_turn_indices<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(py, cp::operator_turn_indices(&messages_of(history)?))
}

/// `_clip_middle(text, max_tokens, rc)`.
#[pyfunction]
fn _clip_middle(text: &str, max_tokens: i64, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(cp::clip_middle(text, max_tokens, &*snapshot_of(rc)?))
}

/// `_budget_words(budget_tokens)`.
#[pyfunction]
fn _budget_words(budget_tokens: i64) -> i64 {
    cp::budget_words(budget_tokens)
}

// ---- tier 2 --------------------------------------------------------------------

/// `_prune_failed_anchor_keys(state, history)`: the state's
/// `failed_anchor_keys` becomes a new dict of the keys still present, as the
/// pin assigns one; nothing is assigned when it is empty.
#[pyfunction]
fn _prune_failed_anchor_keys(
    py: Python<'_>,
    state: &Bound<'_, PyCompactionState>,
    history: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let mut core = state.borrow().to_core(py)?;
    if core.failed_anchor_keys.is_empty() {
        return Ok(());
    }
    tier2::prune_failed_anchor_keys(&mut core, &messages_of(history)?);
    let failed = PyDict::new(py);
    for (key, count) in &core.failed_anchor_keys {
        failed.set_item(key, count)?;
    }
    state.setattr("failed_anchor_keys", failed)
}

/// One tier-2 job as the pin's 5-tuple, its messages the caller's objects.
fn py_job<'py>(
    py: Python<'py>,
    history: &History<'py>,
    job: &tier2::Tier2Job,
) -> PyResult<Bound<'py, PyTuple>> {
    let messages = PyList::new(py, job.unit.indices.iter().map(|i| &history.objects[*i]))?;
    PyTuple::new(
        py,
        [
            py_unit(py, &job.unit)?.into_bound(py).into_any(),
            PyString::new(py, &job.anchor_key).into_any(),
            messages.into_any(),
            job.before_tokens.into_pyobject(py)?.into_any(),
            pyo3::types::PyBool::new(py, job.seed_only)
                .to_owned()
                .into_any(),
        ],
    )
}

/// `_plan_tier2(history, state, rc, *, keep_recent_turns, protect_tail_from_index,
/// compact_seeded_history, seeds_first_keep_turns, retry_failed_units)`: the aged recovery nudges are
/// removed from `history` in place, as the pin's working copy loses them.
#[pyfunction]
#[pyo3(signature = (history, state, rc, *, keep_recent_turns, protect_tail_from_index, compact_seeded_history, seeds_first_keep_turns, seeded_answers_budget_tokens=None, retry_failed_units))]
#[allow(clippy::too_many_arguments)]
fn _plan_tier2<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    state: &Bound<'py, PyCompactionState>,
    rc: &Bound<'py, PyAny>,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
    retry_failed_units: bool,
) -> PyResult<Option<Py<PyAny>>> {
    let read = History::read(history)?;
    let core_state = state.borrow().to_core(py)?;
    let mut working = read.messages.clone();
    let plan = tier2::plan_tier2(
        &mut working,
        &core_state,
        &*snapshot_of(rc)?,
        &Tier2Options {
            keep_recent_turns,
            protect_tail_from_index,
            compact_seeded_history,
            seeds_first_keep_turns,
            seeded_answers_budget_tokens,
            retry_failed_units,
            ..Tier2Options::default()
        },
    );
    let Some(plan) = plan else {
        return Ok(None);
    };
    // The working copy as the caller's objects: the nudges are gone.
    let at: HashMap<*const Message, usize> = read
        .messages
        .iter()
        .enumerate()
        .map(|(i, m)| (Arc::as_ptr(m), i))
        .collect();
    let kept: Vec<Bound<'py, PyAny>> = working
        .iter()
        .map(|m| read.objects[at[&Arc::as_ptr(m)]].clone())
        .collect();
    if plan.synthetic_removed > 0 {
        history.set_item(pyo3::types::PySlice::full(py), PyList::new(py, &kept)?)?;
    }
    let after = History {
        objects: kept,
        messages: working,
    };
    let jobs = plan
        .jobs
        .iter()
        .map(|job| py_job(py, &after, job))
        .collect::<PyResult<Vec<_>>>()?;
    let values = vec![
        plan.synthetic_removed
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        plan.synthetic_tokens_freed
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        PyList::new(py, jobs)?.into_any().unbind(),
    ];
    Ok(Some(Py::new(py, PyTier2Plan::of(values))?.into_any()))
}

/// `_group_small_units(history, candidates, rc)`: `candidates` are the pin's
/// 6-tuples `(unit, anchor_key, messages, before_tokens, seed_only, over_floor)`.
#[pyfunction]
fn _group_small_units<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    candidates: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let read = History::read(history)?;
    let len = read.messages.len();
    let mut jobs = Vec::new();
    for candidate in candidates.try_iter()? {
        let candidate = candidate?;
        let unit = unit_of(&candidate.get_item(0)?, len)?;
        let messages = unit
            .indices
            .iter()
            .map(|i| read.messages[*i].clone())
            .collect();
        jobs.push(tier2::Tier2Job {
            unit,
            anchor_key: candidate.get_item(1)?.extract()?,
            messages,
            before_tokens: candidate.get_item(3)?.extract()?,
            seed_only: candidate.get_item(4)?.is_truthy()?,
        });
    }
    let grouped = tier2::group_small_units(&read.messages, jobs, &*snapshot_of(rc)?);
    let out = grouped
        .iter()
        .map(|job| py_job(py, &read, job))
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, out)
}

// ---- tier 3 and the floor ----------------------------------------------------------

/// `_fold_spans(history, eligible_upper, rc, *, compact_seeded_history=False,
/// seeds_first_keep_turns=None)`.
#[pyfunction]
#[pyo3(signature = (history, eligible_upper, rc, *, compact_seeded_history=false, seeds_first_keep_turns=None))]
fn _fold_spans(
    history: &Bound<'_, PyAny>,
    eligible_upper: i64,
    rc: &Bound<'_, PyAny>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
) -> PyResult<Vec<(usize, usize)>> {
    Ok(cp::fold_spans(
        &messages_of(history)?,
        upper(eligible_upper),
        &*snapshot_of(rc)?,
        compact_seeded_history,
        seeds_first_keep_turns,
    ))
}

/// `_expected_summary_tokens(anchor_key, before_tokens, rc)`.
#[pyfunction]
fn _expected_summary_tokens(
    anchor_key: &str,
    before_tokens: i64,
    rc: &Bound<'_, PyAny>,
) -> PyResult<i64> {
    Ok(cp::expected_summary_tokens(
        anchor_key,
        before_tokens,
        &*snapshot_of(rc)?,
    ))
}

/// `_is_operator_words(message)`.
#[pyfunction]
fn _is_operator_words(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::is_operator_words(&*message_of(message)?))
}

/// `_is_seeded_turn_start(message)`.
#[pyfunction]
fn _is_seeded_turn_start(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::is_seeded_turn_start(&*message_of(message)?))
}

/// `_seeds_eligible(compact_seeded_history, seeds_first_keep_turns)`.
#[pyfunction]
fn _seeds_eligible(compact_seeded_history: bool, seeds_first_keep_turns: Option<i64>) -> bool {
    cp::seeds_eligible(compact_seeded_history, seeds_first_keep_turns)
}

/// `_seed_protected_indices(history, *, compact_seeded_history, seeds_first_keep_turns)`.
#[pyfunction]
#[pyo3(signature = (history, *, compact_seeded_history, seeds_first_keep_turns))]
fn _seed_protected_indices<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    PyFrozenSet::new(
        py,
        cp::seed_protected_indices(
            &messages_of(history)?,
            compact_seeded_history,
            seeds_first_keep_turns,
        ),
    )
}

/// `is_text_only_assistant(message)`.
#[pyfunction]
fn is_text_only_assistant(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::is_text_only_assistant(&*message_of(message)?))
}

/// `_seeded_answer_indices(history, rc, *, budget_tokens=None, keep_turns=None)`.
#[pyfunction]
#[pyo3(signature = (history, rc, *, budget_tokens=None, keep_turns=None))]
fn _seeded_answer_indices<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    budget_tokens: Option<i64>,
    keep_turns: Option<i64>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    PyFrozenSet::new(
        py,
        cp::seeded_answer_indices(
            &messages_of(history)?,
            &*snapshot_of(rc)?,
            budget_tokens,
            keep_turns,
        ),
    )
}

/// `_fold_item_text(message)`.
#[pyfunction]
fn _fold_item_text(message: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(cp::fold_item_text(&*message_of(message)?))
}

/// `_fold_anchor_key(members)`.
#[pyfunction]
fn _fold_anchor_key(members: &Bound<'_, PyAny>) -> PyResult<String> {
    let members = messages_of(members)?;
    Ok(cp::fold_anchor_key(members.iter().map(|m| m.as_ref())))
}

/// `_bounded_span(history, start, end, rc)`: the pin's `range(start, end)`
/// over the history's own positions.
#[pyfunction]
fn _bounded_span(
    history: &Bound<'_, PyAny>,
    start: i64,
    end: i64,
    rc: &Bound<'_, PyAny>,
) -> PyResult<i64> {
    let messages = messages_of(history)?;
    if start >= end {
        return Ok(end);
    }
    let first =
        usize::try_from(start).map_err(|_| PyIndexError::new_err("list index out of range"))?;
    let last = usize::try_from(end).unwrap_or(0);
    if last > messages.len() {
        // The pin reads every position up to `end` unless it stops first.
        let stop = fold::bounded_span(&messages, first, messages.len(), &*snapshot_of(rc)?);
        if stop < messages.len() {
            return Ok(stop as i64);
        }
        return Err(PyIndexError::new_err("list index out of range"));
    }
    Ok(fold::bounded_span(&messages, first, last, &*snapshot_of(rc)?) as i64)
}

/// `_floor_units(history, rc, *, keep_recent_turns, protect_tail_from_index,
/// compact_seeded_history, seeds_first_keep_turns=None,
/// seeded_answers_budget_tokens=None)`.
#[pyfunction]
#[pyo3(signature = (history, rc, *, keep_recent_turns, protect_tail_from_index, compact_seeded_history, seeds_first_keep_turns=None, seeded_answers_budget_tokens=None))]
#[allow(
    clippy::too_many_arguments,
    reason = "the pin's keyword-only signature, keyword for keyword"
)]
fn _floor_units<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
) -> PyResult<Bound<'py, PyList>> {
    let units = floor::floor_units(
        &messages_of(history)?,
        &*snapshot_of(rc)?,
        &FloorOptions {
            keep_recent_turns,
            protect_tail_from_index,
            compact_seeded_history,
            seeds_first_keep_turns,
            seeded_answers_budget_tokens,
        },
    );
    PyList::new(
        py,
        units
            .iter()
            .map(|unit| PyTuple::new(py, unit))
            .collect::<PyResult<Vec<_>>>()?,
    )
}

/// `_floor_digest(members, *, pointer, rc)`.
#[pyfunction]
#[pyo3(signature = (members, *, pointer, rc))]
fn _floor_digest(
    members: &Bound<'_, PyAny>,
    pointer: &str,
    rc: &Bound<'_, PyAny>,
) -> PyResult<String> {
    Ok(cp::floor_digest(
        &messages_of(members)?,
        pointer,
        &*snapshot_of(rc)?,
    ))
}

/// `_ledger_position(history, protect_tail_from_index)`.
#[pyfunction]
fn _ledger_position(
    history: &Bound<'_, PyAny>,
    protect_tail_from_index: Option<i64>,
) -> PyResult<i64> {
    let messages = messages_of(history)?;
    // A negative bound is the pin's `min(len(history), bound)`: every step
    // after it leaves the position at that bound.
    if let Some(bound) = protect_tail_from_index.filter(|b| *b < 0) {
        return Ok(bound);
    }
    Ok(cp::ledger_position(&messages, protect_tail_from_index) as i64)
}

// ---- the coroutines ---------------------------------------------------------------

/// Makes the answer of a coroutine on the loop's thread.
pub(crate) type MakeAnswer = Box<dyn FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send>;

/// What a coroutine answers, made on the loop's thread.
pub(crate) struct Answer(pub(crate) MakeAnswer);

impl IntoPy for Answer {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        (self.0)(py)
    }
}

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err(
        "a compaction helper emits no events",
    ))
}

pub(crate) type Admit<R> = Box<dyn FnOnce(Python<'_>) -> PyResult<R> + Send>;
pub(crate) type Run<R> = Box<dyn FnOnce(R, Drive) -> BoxFuture<'static, DriveResult> + Send>;

/// A helper the pin awaits: its arguments read at the first step, its work on
/// the runtime.
pub(crate) struct Helper<R: Send + 'static> {
    admit: Option<Admit<R>>,
    read: Option<R>,
    run: Run<R>,
}

impl<R: Send + 'static> TurnBody for Helper<R> {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let read_args = self.admit.take().expect("admitted once");
        self.read = Some(read_args(py)?);
        Ok(())
    }

    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let Helper {
            read, run: body, ..
        } = *self;
        body(read.expect("admitted"), drive)
    }
}

pub(crate) fn awaitable<R: Send + 'static>(
    py: Python<'_>,
    admit: Admit<R>,
    run: Run<R>,
) -> PyResult<Py<PyAny>> {
    Ok(host_awaitable(
        py,
        Box::new(Helper {
            admit: Some(admit),
            read: None,
            run,
        }),
    )?
    .into_any())
}

/// The blob store of the host, `None` for `None`.
fn store_of(blob_store: Option<&Bound<'_, PyAny>>, tenant_id: String) -> CompactionStore {
    CompactionStore {
        blob_store: blob_store
            .filter(|b| !b.is_none())
            .map(|b| detect::blob_store(b)),
        tenant_id,
    }
}

fn none_blobs(py: Python<'_>) -> Arc<dyn protocore::ports::stores::BlobStore> {
    detect::blob_store(&py.None().into_bound(py))
}

fn none_llm(py: Python<'_>) -> Arc<dyn protocore::ports::llm::LlmProvider> {
    detect::llm_provider(&py.None().into_bound(py))
}

/// `await _originals_for(messages, blob_store, tenant_id)`.
#[pyfunction]
fn _originals_for(
    py: Python<'_>,
    messages: Py<PyAny>,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
) -> PyResult<Py<PyAny>> {
    awaitable(
        py,
        Box::new(move |py| {
            let messages = messages_of(messages.bind(py))?;
            let store = store_of(blob_store.as_ref().map(|b| b.bind(py)), tenant_id);
            let ports = ports_with(
                py,
                none_llm(py),
                store.blob_store.clone().unwrap_or_else(|| none_blobs(py)),
            );
            Ok((messages, store, ports))
        }),
        Box::new(|(messages, store, ports), drive| {
            Box::pin(async move {
                let cx = cx_of(&drive, ports, &store.tenant_id);
                let found = summariser::originals_for(&cx, &messages, &store)
                    .await
                    .map_err(TurnFailure::Port)?;
                // The pin's dict is in the order the outputs were read.
                let mut order: Vec<(String, String)> = Vec::new();
                let mut seen = HashSet::new();
                for message in &messages {
                    for id in units::tool_result_ids(message) {
                        if let Some(text) = found.get(id)
                            && seen.insert(id.to_string())
                        {
                            order.push((id.to_string(), text.clone()));
                        }
                    }
                }
                Ok(Some(Box::new(Answer(Box::new(move |py| {
                    let out = PyDict::new(py);
                    for (id, text) in order {
                        out.set_item(id, text)?;
                    }
                    Ok(out.into_any().unbind())
                }))) as Box<dyn IntoPy>))
            })
        }),
    )
}

/// `await _store_originals(messages, blob_store, tenant_id, *, label)`.
#[pyfunction]
#[pyo3(signature = (messages, blob_store, tenant_id, *, label))]
fn _store_originals(
    py: Python<'_>,
    messages: Py<PyAny>,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
    label: String,
) -> PyResult<Py<PyAny>> {
    awaitable(
        py,
        Box::new(move |py| {
            let messages = messages_of(messages.bind(py))?;
            let store = store_of(blob_store.as_ref().map(|b| b.bind(py)), tenant_id);
            let ports = ports_with(
                py,
                none_llm(py),
                store.blob_store.clone().unwrap_or_else(|| none_blobs(py)),
            );
            Ok((messages, store, ports, label))
        }),
        Box::new(|(messages, store, ports, label), drive| {
            Box::pin(async move {
                let cx = cx_of(&drive, ports, &store.tenant_id);
                let pointer = summariser::store_originals(&cx, &messages, &store, &label)
                    .await
                    .map_err(TurnFailure::Port)?;
                Ok(Some(Box::new(Answer(Box::new(move |py| {
                    Ok(PyString::new(py, &pointer).into_any().unbind())
                }))) as Box<dyn IntoPy>))
            })
        }),
    )
}

/// `await _mask_result(block, *, tool_name, blob_store, tenant_id, rc)`:
/// `(masked block, tokens freed, blob created or None)`.
#[pyfunction]
#[pyo3(signature = (block, *, tool_name, blob_store, tenant_id, rc))]
fn _mask_result(
    py: Python<'_>,
    block: Py<PyAny>,
    tool_name: String,
    blob_store: Py<PyAny>,
    tenant_id: String,
    rc: Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    awaitable(
        py,
        Box::new(move |py| {
            let block: ToolResultBlock = core_of(block.bind(py), "ToolResultBlock")?;
            let blobs = detect::blob_store(blob_store.bind(py));
            let ports = ports_with(py, none_llm(py), blobs.clone());
            Ok((
                block,
                blobs,
                ports,
                snapshot_of(rc.bind(py))?,
                tool_name,
                tenant_id,
            ))
        }),
        Box::new(|(block, blobs, ports, rc, tool_name, tenant_id), drive| {
            Box::pin(async move {
                let cx = cx_of(&drive, ports, &tenant_id);
                let (masked, freed, created) =
                    cp::mask_result(&cx, &block, &tool_name, blobs.as_ref(), &tenant_id, &rc)
                        .await
                        .map_err(super::tiers::tier_error)?;
                Ok(Some(Box::new(Answer(Box::new(move |py| {
                    let made = super::models::py_model(
                        py,
                        "protocore.contracts.types",
                        "ToolResultBlock",
                        &masked,
                    )?;
                    Ok(PyTuple::new(
                        py,
                        [
                            made.into_bound(py),
                            freed.into_pyobject(py)?.into_any(),
                            created.into_pyobject(py)?.into_any(),
                        ],
                    )?
                    .into_any()
                    .unbind())
                }))) as Box<dyn IntoPy>))
            })
        }),
    )
}

/// What every summariser coroutine reads of the host.
struct ModelRead {
    model: HostModel,
    rc: Arc<LoopConstants>,
    store: CompactionStore,
    ports: protocore::ports::Ports,
}

#[allow(clippy::too_many_arguments)]
fn model_read(
    py: Python<'_>,
    compaction_llm: &Py<PyAny>,
    rc: &Py<PyAny>,
    prompts: Option<&Py<PyAny>>,
    model_name: String,
    observability: Option<&Py<PyAny>>,
    record_request: Option<&Py<PyAny>>,
    blob_store: Option<&Py<PyAny>>,
    tenant_id: String,
) -> PyResult<ModelRead> {
    let prompts: Option<Arc<dyn PromptTemplateProvider>> = prompts
        .map(|p| p.bind(py))
        .filter(|p| !p.is_none())
        .map(|p| detect::prompt_provider(p).0);
    let model = HostModel::read(
        compaction_llm.bind(py),
        record_request.map(|r| r.bind(py)),
        observability.map(|o| o.bind(py)),
        prompts,
        model_name,
    )?;
    let store = store_of(blob_store.map(|b| b.bind(py)), tenant_id);
    let ports = ports_with(
        py,
        model.llm.clone(),
        store.blob_store.clone().unwrap_or_else(|| none_blobs(py)),
    );
    Ok(ModelRead {
        model,
        rc: snapshot_of(rc.bind(py))?,
        store,
        ports,
    })
}

/// The pin renders the instruction with the provider it is handed: `None`
/// is the `AttributeError` of that call.
fn no_prompts(py: Python<'_>, prompts: Option<&Py<PyAny>>) -> PyResult<()> {
    match prompts {
        Some(p) if !p.bind(py).is_none() => Ok(()),
        _ => Err(pyo3::exceptions::PyAttributeError::new_err(
            "'NoneType' object has no attribute 'render'",
        )),
    }
}

fn outcome_answer(outcome: SummaryOutcome) -> DriveResult {
    Ok(Some(
        Box::new(Answer(Box::new(move |py| py_outcome(py, &outcome)))) as Box<dyn IntoPy>,
    ))
}

/// `await _run_summariser(system_prompt, material, *, request_line, anchor_key,
/// unit_label, before_tokens, budget_tokens, kind, messages_count, pointer,
/// compaction_llm, rc, model_name, observability, record_request)`.
#[pyfunction]
#[pyo3(signature = (system_prompt, material, *, request_line, anchor_key, unit_label, before_tokens, budget_tokens, kind, messages_count, pointer, compaction_llm, rc, model_name, observability, record_request))]
#[allow(clippy::too_many_arguments)]
fn _run_summariser(
    py: Python<'_>,
    system_prompt: String,
    material: String,
    request_line: String,
    anchor_key: String,
    unit_label: String,
    before_tokens: i64,
    budget_tokens: i64,
    kind: String,
    messages_count: usize,
    pointer: String,
    compaction_llm: Py<PyAny>,
    rc: Py<PyAny>,
    model_name: String,
    observability: Option<Py<PyAny>>,
    record_request: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    awaitable(
        py,
        Box::new(move |py| {
            model_read(
                py,
                &compaction_llm,
                &rc,
                None,
                model_name,
                observability.as_ref(),
                record_request.as_ref(),
                None,
                String::new(),
            )
        }),
        Box::new(move |read, drive| {
            Box::pin(async move {
                let cx = cx_of(&drive, read.ports.clone(), "");
                let model = read.model.for_drive(&drive);
                let outcome = summariser::run_summariser(
                    &cx,
                    &model,
                    &read.rc,
                    summariser::Exchange {
                        system_prompt,
                        material,
                        request_line: &request_line,
                        anchor_key,
                        unit_label,
                        before_tokens,
                        budget_tokens,
                        kind: &kind,
                        messages_count,
                        pointer,
                    },
                )
                .await
                .map_err(TurnFailure::Port)?;
                outcome_answer(outcome)
            })
        }),
    )
}

/// `await _summarise_unit(unit_messages, *, anchor_key, unit_label, before_tokens,
/// compaction_llm, rc, prompts, model_name, observability, record_request,
/// tool_names, blob_store, tenant_id)`.
#[pyfunction]
#[pyo3(signature = (unit_messages, *, anchor_key, unit_label, before_tokens, compaction_llm, rc, prompts, model_name, observability, record_request, tool_names, blob_store, tenant_id))]
#[allow(clippy::too_many_arguments)]
fn _summarise_unit(
    py: Python<'_>,
    unit_messages: Py<PyAny>,
    anchor_key: String,
    unit_label: String,
    before_tokens: i64,
    compaction_llm: Py<PyAny>,
    rc: Py<PyAny>,
    prompts: Option<Py<PyAny>>,
    model_name: String,
    observability: Option<Py<PyAny>>,
    record_request: Option<Py<PyAny>>,
    tool_names: HashMap<String, String>,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
) -> PyResult<Py<PyAny>> {
    awaitable(
        py,
        Box::new(move |py| {
            no_prompts(py, prompts.as_ref())?;
            let read = model_read(
                py,
                &compaction_llm,
                &rc,
                prompts.as_ref(),
                model_name,
                observability.as_ref(),
                record_request.as_ref(),
                blob_store.as_ref(),
                tenant_id,
            )?;
            Ok((read, messages_of(unit_messages.bind(py))?))
        }),
        Box::new(move |(read, messages), drive| {
            Box::pin(async move {
                let cx = cx_of(&drive, read.ports.clone(), &read.store.tenant_id);
                let model = read.model.for_drive(&drive);
                let outcome = summariser::summarise_unit(
                    &cx,
                    &model,
                    &read.store,
                    &read.rc,
                    &messages,
                    &anchor_key,
                    unit_label,
                    before_tokens,
                    &tool_names,
                )
                .await
                .map_err(TurnFailure::Port)?;
                outcome_answer(outcome)
            })
        }),
    )
}

/// `await _fold_span(members, *, compaction_llm, rc, prompts, model_name,
/// observability, record_request, seed_only, blob_store=None, tenant_id="")`.
#[pyfunction]
#[pyo3(signature = (members, *, compaction_llm, rc, prompts, model_name, observability, record_request, seed_only, blob_store=None, tenant_id=String::new()))]
#[allow(clippy::too_many_arguments)]
fn _fold_span(
    py: Python<'_>,
    members: Py<PyAny>,
    compaction_llm: Py<PyAny>,
    rc: Py<PyAny>,
    prompts: Option<Py<PyAny>>,
    model_name: String,
    observability: Option<Py<PyAny>>,
    record_request: Option<Py<PyAny>>,
    seed_only: bool,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
) -> PyResult<Py<PyAny>> {
    awaitable(
        py,
        Box::new(move |py| {
            no_prompts(py, prompts.as_ref())?;
            let read = model_read(
                py,
                &compaction_llm,
                &rc,
                prompts.as_ref(),
                model_name,
                observability.as_ref(),
                record_request.as_ref(),
                blob_store.as_ref(),
                tenant_id,
            )?;
            Ok((read, messages_of(members.bind(py))?))
        }),
        Box::new(move |(read, members), drive| {
            Box::pin(async move {
                let cx = cx_of(&drive, read.ports.clone(), &read.store.tenant_id);
                let model = read.model.for_drive(&drive);
                let outcome =
                    fold::fold_span(&cx, &model, &read.store, &read.rc, &members, seed_only)
                        .await
                        .map_err(TurnFailure::Port)?;
                outcome_answer(outcome)
            })
        }),
    )
}

// ---- the namespace ---------------------------------------------------------------

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (COMPACTION,))?
                .unbind(),
        ),
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, COMPACTION)?;
    ns.add_class::<PySummaryOutcome>()?;
    ns.add_class::<PyTier2Plan>()?;
    ns.add_class::<PyCachedEstimate>()?;
    let re = py.import("re")?;
    let patterns = cp::INJECTION_PATTERNS
        .iter()
        .map(|p| re.call_method1("compile", (*p,)))
        .collect::<PyResult<Vec<_>>>()?;
    ns.add("_INJECTION_PATTERNS", PyTuple::new(py, patterns)?)?;
    ns.add("_INJECTION_REPLACEMENT", cp::INJECTION_REPLACEMENT)?;
    ns.add("_SPAN_REQUEST_LINE", summariser::SPAN_REQUEST_LINE)?;
    ns.add("_FOLD_REQUEST_LINE", summariser::FOLD_REQUEST_LINE)?;
    ns.add(
        "_shared_estimator",
        super::history::shared_estimator_object(py)?,
    )?;
    for f in [
        wrap_pyfunction!(_block_text_for_estimation, &ns)?,
        wrap_pyfunction!(_token_estimate_signature, &ns)?,
        wrap_pyfunction!(_estimate_message_tokens_uncached, &ns)?,
        wrap_pyfunction!(_reasoning_items_tokens, &ns)?,
        wrap_pyfunction!(_content_is_already_compacted, &ns)?,
        wrap_pyfunction!(_effective_eligible_upper, &ns)?,
        wrap_pyfunction!(_content_preview, &ns)?,
        wrap_pyfunction!(_tier1_sheds_reasoning, &ns)?,
        wrap_pyfunction!(_tier1_reference_candidate, &ns)?,
        wrap_pyfunction!(_tier1_sheds_result, &ns)?,
        wrap_pyfunction!(_age_mask_candidates, &ns)?,
        wrap_pyfunction!(_kept_read_ids, &ns)?,
        wrap_pyfunction!(_keep_reads_matcher, &ns)?,
        wrap_pyfunction!(_masked_text, &ns)?,
        wrap_pyfunction!(_tool_use_ids, &ns)?,
        wrap_pyfunction!(_tool_result_ids, &ns)?,
        wrap_pyfunction!(_compaction_reference_indices, &ns)?,
        wrap_pyfunction!(_compaction_wrapper_floor_tokens, &ns)?,
        wrap_pyfunction!(_operator_turn_indices, &ns)?,
        wrap_pyfunction!(_clip_middle, &ns)?,
        wrap_pyfunction!(_budget_words, &ns)?,
        wrap_pyfunction!(_prune_failed_anchor_keys, &ns)?,
        wrap_pyfunction!(_plan_tier2, &ns)?,
        wrap_pyfunction!(_group_small_units, &ns)?,
        wrap_pyfunction!(_fold_spans, &ns)?,
        wrap_pyfunction!(_fold_item_text, &ns)?,
        wrap_pyfunction!(_expected_summary_tokens, &ns)?,
        wrap_pyfunction!(_is_operator_words, &ns)?,
        wrap_pyfunction!(_is_seeded_turn_start, &ns)?,
        wrap_pyfunction!(_seeds_eligible, &ns)?,
        wrap_pyfunction!(_seed_protected_indices, &ns)?,
        wrap_pyfunction!(is_text_only_assistant, &ns)?,
        wrap_pyfunction!(_seeded_answer_indices, &ns)?,
        wrap_pyfunction!(_fold_anchor_key, &ns)?,
        wrap_pyfunction!(_bounded_span, &ns)?,
        wrap_pyfunction!(_floor_units, &ns)?,
        wrap_pyfunction!(_floor_digest, &ns)?,
        wrap_pyfunction!(_ledger_position, &ns)?,
        wrap_pyfunction!(_originals_for, &ns)?,
        wrap_pyfunction!(_store_originals, &ns)?,
        wrap_pyfunction!(_mask_result, &ns)?,
        wrap_pyfunction!(_run_summariser, &ns)?,
        wrap_pyfunction!(_summarise_unit, &ns)?,
        wrap_pyfunction!(_fold_span, &ns)?,
    ] {
        add_function(&ns, COMPACTION, f)?;
    }
    publish_lazy(m, COMPACTION, lazy)
}
