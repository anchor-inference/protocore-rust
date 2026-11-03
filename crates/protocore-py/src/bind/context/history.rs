// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The context area's names that take messages and blocks: the wire format's
//! placeholder, result eviction, tool image retention, the token estimates
//! and the span the summariser reads.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pyo3::exceptions::{PyOverflowError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyTuple};

use protocore::contracts::types::{CompactionSourceRef, Message, ToolResultBlock};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::context::compaction::estimate::{
    estimate_message_tokens_uncached, message_text_for_estimation, py_round,
};
use protocore::runtime::context::compaction::render_span_for_summary as core_render_span;
use protocore::runtime::{result_eviction as ev, tool_image_retention as ti, wire_format as wf};

use super::models::{History, HostRender, core_of, py_of};
use crate::bind::leaves::add_function;
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const WIRE: &str = "protocore.runtime.wire_format";
const EVICTION: &str = "protocore.runtime.result_eviction";
const RETENTION: &str = "protocore.runtime.tool_image_retention";
const COMPACTION: &str = "protocore.runtime.context.compaction";

fn roles_of(
    roles: Option<PyRef<'_, PyToolRoleMap>>,
) -> protocore::contracts::tool_roles::ToolRoleMap {
    roles.map(|r| r.inner.clone()).unwrap_or_default()
}

fn strings(items: Option<&Bound<'_, PyAny>>) -> PyResult<HashSet<String>> {
    let mut out = HashSet::new();
    if let Some(items) = items {
        for item in items.try_iter()? {
            out.insert(item?.extract::<String>()?);
        }
    }
    Ok(out)
}

// ---- wire_format -------------------------------------------------------------

/// `render_compacted_placeholder(ref, variant="SNAPSHOT")`.
#[pyfunction]
#[pyo3(signature = (r#ref, variant="SNAPSHOT"))]
fn render_compacted_placeholder(r#ref: &Bound<'_, PyAny>, variant: &str) -> PyResult<String> {
    let reference: CompactionSourceRef = core_of(r#ref, "CompactionSourceRef")?;
    let rendered = wf::render_compacted_placeholder(&reference, wf::CompactionVariant::Snapshot);
    // The reference formats any variant it is given into the frame.
    Ok(match rendered.split_once(":SNAPSHOT|") {
        Some((marker, rest)) if variant != "SNAPSHOT" => format!("{marker}:{variant}|{rest}"),
        _ => rendered,
    })
}

/// `parse_compacted_placeholder(text)`.
#[pyfunction]
fn parse_compacted_placeholder<'py>(
    py: Python<'py>,
    text: &str,
) -> PyResult<Option<Bound<'py, PyTuple>>> {
    match wf::parse_compacted_placeholder(text) {
        Ok(None) => Ok(None),
        Ok(Some((reference, variant))) => {
            let made = py_of(py, "CompactionSourceRef", &reference)?;
            Ok(Some(PyTuple::new(
                py,
                [
                    made.into_bound(py),
                    variant.as_str().into_pyobject(py)?.into_any(),
                ],
            )?))
        }
        Err(wf::WireFormatError::Tokens(tokens)) => Err(PyOverflowError::new_err(format!(
            "the token count {tokens:?} does not fit a 64-bit integer"
        ))),
        Err(_) => {
            // A tail that does not decode: let the reference's own decoder
            // raise what it raises (`binascii.Error`, `UnicodeDecodeError`).
            let first = text.trim().split('\n').next().unwrap_or("");
            let base64 = py.import("base64")?;
            for token in first.rsplitn(3, '|').take(2) {
                if !token.is_empty() {
                    base64
                        .call_method1(
                            "urlsafe_b64decode",
                            (pyo3::types::PyBytes::new(py, token.as_bytes()),),
                        )?
                        .call_method1("decode", ("utf-8",))?;
                }
            }
            Err(PyValueError::new_err(
                "the placeholder's tail does not decode",
            ))
        }
    }
}

// ---- result_eviction ---------------------------------------------------------

/// `tool_names_by_call_id(history)`.
#[pyfunction]
fn tool_names_by_call_id<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let history = History::read(history)?;
    let names = ev::tool_names_by_call_id(history.messages.iter().map(|m| m.as_ref()));
    let out = PyDict::new(py);
    // The reference's dict keeps the first call's order of appearance.
    for message in &history.messages {
        for block in &message.content_blocks {
            if let protocore::contracts::types::ContentBlock::ToolUse(b) = block
                && let Some(name) = names.get(b.tool_call_id.as_str())
                && !out.contains(&b.tool_call_id)?
            {
                out.set_item(&b.tool_call_id, *name)?;
            }
        }
    }
    Ok(out)
}

/// `tool_name_for_result(history, tool_call_id)`.
#[pyfunction]
fn tool_name_for_result(
    history: &Bound<'_, PyAny>,
    tool_call_id: &str,
) -> PyResult<Option<String>> {
    let history = History::read(history)?;
    Ok(
        ev::tool_name_for_result(history.messages.iter().map(|m| m.as_ref()), tool_call_id)
            .map(str::to_string),
    )
}

/// `pins_invalidated_by_writes(history, *, roles=EMPTY_TOOL_ROLE_MAP)`.
#[pyfunction]
#[pyo3(signature = (history, *, roles=None))]
fn pins_invalidated_by_writes<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    roles: Option<PyRef<'py, PyToolRoleMap>>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let history = History::read(history)?;
    let snapshot: HistorySnapshot = history.messages.iter().cloned().collect();
    PyFrozenSet::new(
        py,
        ev::pins_invalidated_by_writes(&snapshot, &roles_of(roles)),
    )
}

/// `is_pinned_result(block, pinned_ids, *, keep_marked, invalidated_ids=())`.
#[pyfunction]
#[pyo3(signature = (block, pinned_ids, *, keep_marked, invalidated_ids=None))]
fn is_pinned_result(
    block: &Bound<'_, PyAny>,
    pinned_ids: &Bound<'_, PyAny>,
    keep_marked: bool,
    invalidated_ids: Option<&Bound<'_, PyAny>>,
) -> PyResult<bool> {
    let block: ToolResultBlock = core_of(block, "ToolResultBlock")?;
    Ok(ev::is_pinned_result(
        &block,
        &strings(Some(pinned_ids))?,
        keep_marked,
        &strings(invalidated_ids)?,
    ))
}

/// `evict_history_for_llm(history, rc, prompts, pinned_ids=(), roles=EMPTY_TOOL_ROLE_MAP)`.
#[pyfunction]
#[pyo3(signature = (history, rc, prompts, pinned_ids=None, roles=None))]
fn evict_history_for_llm<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    prompts: &Bound<'py, PyAny>,
    pinned_ids: Option<&Bound<'py, PyAny>>,
    roles: Option<PyRef<'py, PyToolRoleMap>>,
) -> PyResult<Bound<'py, PyTuple>> {
    let rc = snapshot_of(rc)?;
    let history = History::read(history)?;
    let snapshot: HistorySnapshot = history.messages.iter().cloned().collect();
    let pinned = strings(pinned_ids)?;
    let roles = roles_of(roles);
    let mut host = HostRender::new(prompts.clone());
    let answer = ev::evict_history_for_llm(
        &snapshot,
        &rc,
        &mut |name: &str, ctx: &serde_json::Map<String, serde_json::Value>| host.render(name, ctx),
        &pinned,
        &roles,
    );
    let (view, evicted) = answer.map_err(|e| host.error(e))?;
    let view = PyList::new(py, history.answer(py, &view)?)?;
    let evicted = PyList::new(py, evicted)?;
    PyTuple::new(py, [view.into_any(), evicted.into_any()])
}

// ---- tool_image_retention ----------------------------------------------------

/// `evicted_image_tokens(history, rc)`.
#[pyfunction]
fn evicted_image_tokens(history: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    let rc = snapshot_of(rc)?;
    let history = History::read(history)?;
    Ok(ti::evicted_image_tokens(
        history.messages.iter().map(|m| m.as_ref()),
        &rc,
    ))
}

/// `retain_recent_tool_images(history, rc, prompts)`.
#[pyfunction]
fn retain_recent_tool_images<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    prompts: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let rc = snapshot_of(rc)?;
    let history = History::read(history)?;
    let mut host = HostRender::new(prompts.clone());
    let view =
        ti::retain_recent_tool_images(&history.messages, &rc, &mut |name: &str,
                                                                    ctx: &serde_json::Map<
            String,
            serde_json::Value,
        >| {
            host.render(name, ctx)
        })
        .map_err(|e| host.error(e))?;
    PyList::new(py, history.answer(py, &view)?)
}

// ---- compaction: estimates and the summariser's span -------------------------

/// The values of `LoopConstants` a per-message estimate depends on
/// (`_token_estimate_signature`).
fn signature(rc: &protocore::contracts::runtime_constants::LoopConstants) -> [u64; 6] {
    [
        rc.token_count_chars_per_token_latin.to_bits(),
        rc.token_count_chars_per_token_cyrillic.to_bits(),
        rc.token_count_chars_per_token_cyrillic_json_escape
            .to_bits(),
        rc.token_count_chars_per_token_cjk.to_bits(),
        rc.token_count_chars_per_token_json_struct.to_bits(),
        rc.token_count_image_tokens as u64,
    ]
}

struct Entry {
    message: Py<PyAny>,
    core: Arc<Message>,
    signature: [u64; 6],
    tokens: i64,
}

/// `TokenEstimator`: per-message estimates keyed by the message object.
///
/// Keyed by `id(message)` and checked against the object it was made for,
/// as the reference does. The reference holds the message by a weak
/// reference; the facade's `Message` takes none, so an entry holds it
/// strongly, bounded by `max_entries` like every entry.
#[pyclass(
    name = "TokenEstimator",
    module = "protocore.runtime.context.compaction"
)]
pub(crate) struct PyTokenEstimator {
    max_entries: usize,
    entries: indexmap::IndexMap<usize, Entry>,
}

impl PyTokenEstimator {
    fn estimate(
        &mut self,
        message: &Bound<'_, PyAny>,
        rc: &protocore::contracts::runtime_constants::LoopConstants,
        sig: [u64; 6],
    ) -> PyResult<(i64, Arc<Message>)> {
        let key = message.as_ptr() as usize;
        if let Some(entry) = self.entries.get(&key)
            && entry.signature == sig
            && entry.message.bind(message.py()).is(message)
        {
            let at = self.entries.get_index_of(&key).expect("present");
            let last = self.entries.len() - 1;
            self.entries.move_index(at, last);
            let entry = &self.entries[&key];
            return Ok((entry.tokens, entry.core.clone()));
        }
        let core = Arc::new(core_of::<Message>(message, "Message")?);
        let tokens = estimate_message_tokens_uncached(&core, rc);
        self.entries.shift_remove(&key);
        self.entries.insert(
            key,
            Entry {
                message: message.clone().unbind(),
                core: core.clone(),
                signature: sig,
                tokens,
            },
        );
        while self.entries.len() > self.max_entries {
            self.entries.shift_remove_index(0);
        }
        Ok((tokens, core))
    }

    fn history_sum(
        &mut self,
        history: &Bound<'_, PyAny>,
        rc: &protocore::contracts::runtime_constants::LoopConstants,
        calibration: Option<f64>,
    ) -> PyResult<i64> {
        let sig = signature(rc);
        let mut seen: Vec<Arc<Message>> = Vec::new();
        let mut sum = 0i64;
        for item in history.try_iter()? {
            let (raw, core) = self.estimate(&item?, rc, sig)?;
            seen.push(core);
            sum += match calibration {
                Some(c) => py_round(raw as f64 * c),
                None => raw,
            };
        }
        let evicted = ti::evicted_image_tokens(seen.iter().map(|m| m.as_ref()), rc);
        Ok(sum
            - match calibration {
                Some(c) => py_round(evicted as f64 * c),
                None => evicted,
            })
    }
}

#[pymethods]
impl PyTokenEstimator {
    #[new]
    #[pyo3(signature = (*, max_entries=None))]
    fn new(max_entries: Option<i64>) -> Self {
        let max =
            max_entries.unwrap_or(protocore::constants::MAX_TOKEN_ESTIMATE_CACHE_ENTRIES as i64);
        Self {
            max_entries: usize::try_from(max).unwrap_or(0),
            entries: indexmap::IndexMap::new(),
        }
    }

    fn estimate_message(
        &mut self,
        message: &Bound<'_, PyAny>,
        rc: &Bound<'_, PyAny>,
    ) -> PyResult<i64> {
        let rc = snapshot_of(rc)?;
        let (raw, _) = self.estimate(message, &rc, signature(&rc))?;
        Ok(py_round(raw as f64 * rc.token_estimate_calibration))
    }

    fn estimate_history(
        &mut self,
        history: &Bound<'_, PyAny>,
        rc: &Bound<'_, PyAny>,
    ) -> PyResult<i64> {
        let rc = snapshot_of(rc)?;
        let calibration = rc.token_estimate_calibration;
        self.history_sum(history, &rc, Some(calibration))
    }

    fn estimate_history_uncalibrated(
        &mut self,
        history: &Bound<'_, PyAny>,
        rc: &Bound<'_, PyAny>,
    ) -> PyResult<i64> {
        let rc = snapshot_of(rc)?;
        self.history_sum(history, &rc, None)
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn __len__(&self) -> usize {
        self.entries.len()
    }
}

/// The process-wide estimator the module functions answer from.
fn shared(py: Python<'_>) -> PyResult<Bound<'_, PyTokenEstimator>> {
    static SHARED: pyo3::sync::PyOnceLock<Py<PyTokenEstimator>> = pyo3::sync::PyOnceLock::new();
    Ok(SHARED
        .get_or_try_init(py, || Py::new(py, PyTokenEstimator::new(None)))?
        .bind(py)
        .clone())
}

/// `estimate_message_tokens(message, rc)`.
#[pyfunction]
fn estimate_message_tokens(message: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    shared(message.py())?
        .borrow_mut()
        .estimate_message(message, rc)
}

/// `estimate_history_tokens(history, rc)`.
#[pyfunction]
fn estimate_history_tokens(history: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    shared(history.py())?
        .borrow_mut()
        .estimate_history(history, rc)
}

/// `estimate_history_tokens_uncalibrated(history, rc)`.
#[pyfunction]
fn estimate_history_tokens_uncalibrated(
    history: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<i64> {
    shared(history.py())?
        .borrow_mut()
        .estimate_history_uncalibrated(history, rc)
}

/// `_message_text_for_estimation(message, rc)`.
#[pyfunction]
#[pyo3(name = "_message_text_for_estimation")]
fn message_text(message: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    let _ = snapshot_of(rc)?;
    Ok(message_text_for_estimation(&core_of::<Message>(
        message, "Message",
    )?))
}

/// `render_span_for_summary(messages, rc, *, tool_names, originals, max_tokens)`.
#[pyfunction]
#[pyo3(signature = (messages, rc, *, tool_names, originals, max_tokens))]
fn render_span_for_summary(
    messages: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    tool_names: HashMap<String, String>,
    originals: HashMap<String, String>,
    max_tokens: i64,
) -> PyResult<String> {
    let rc = snapshot_of(rc)?;
    let history = History::read(messages)?;
    Ok(core_render_span(
        history.messages.iter().map(|m| m.as_ref()),
        &rc,
        &tool_names,
        &originals,
        max_tokens,
    ))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, WIRE)?;
    add_function(
        &ns,
        WIRE,
        wrap_pyfunction!(render_compacted_placeholder, &ns)?,
    )?;
    add_function(
        &ns,
        WIRE,
        wrap_pyfunction!(parse_compacted_placeholder, &ns)?,
    )?;

    let ns = namespace::module(m, EVICTION)?;
    for f in [
        wrap_pyfunction!(tool_names_by_call_id, &ns)?,
        wrap_pyfunction!(tool_name_for_result, &ns)?,
        wrap_pyfunction!(pins_invalidated_by_writes, &ns)?,
        wrap_pyfunction!(is_pinned_result, &ns)?,
        wrap_pyfunction!(evict_history_for_llm, &ns)?,
    ] {
        add_function(&ns, EVICTION, f)?;
    }

    let ns = namespace::module(m, RETENTION)?;
    add_function(&ns, RETENTION, wrap_pyfunction!(evicted_image_tokens, &ns)?)?;
    add_function(
        &ns,
        RETENTION,
        wrap_pyfunction!(retain_recent_tool_images, &ns)?,
    )?;

    let ns = namespace::module(m, COMPACTION)?;
    ns.add_class::<PyTokenEstimator>()?;
    for f in [
        wrap_pyfunction!(estimate_message_tokens, &ns)?,
        wrap_pyfunction!(estimate_history_tokens, &ns)?,
        wrap_pyfunction!(estimate_history_tokens_uncalibrated, &ns)?,
        wrap_pyfunction!(message_text, &ns)?,
        wrap_pyfunction!(render_span_for_summary, &ns)?,
    ] {
        add_function(&ns, COMPACTION, f)?;
    }
    Ok(())
}
