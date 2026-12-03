// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A turn's compaction pass through the host's manager.
//!
//! When the host replaced `force_compaction`, `run_compaction` or
//! `has_proactive_work` of the engine's manager (on the object or its class),
//! or a tier of the manager's module, the reference's turn reaches the
//! replacement through `engine.context_manager` (`query.py:2945-3001`,
//! `:6074-6087`). The turn then calls the method on the object with the
//! reference's keywords, over the engine's own history and compaction state
//! (live views of the crate engine's), and reads back the `CompactionAttempt`
//! it returns, or the `CompactionExhaustedError` it raises with its cause.

use indexmap::IndexMap;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};

use protocore::runtime::context::compaction::{
    CompactionAttempt, FloorResult, Tier1Result, Tier2Result, Tier3Result,
};
use protocore::runtime::context::manager::TierFailure;
use protocore::runtime::query_engine::{HostPassCall, HostPassOutcome};

use crate::bind::leaves::facade_attr;
use crate::compat::convert::model_to_host;

const COMPACTION: &str = "protocore.runtime.context.compaction";

/// `_host_pass` awaits the host's pass and reads its exhaustion;
/// `_record_summariser_request` is what the reference hands the pass as
/// `record_request` (`query.py:2977`): with no request manifest sink - the
/// only case a turn reaches the host's manager - it records nothing.
const HELPER: &std::ffi::CStr = c"async def _host_pass(method, kwargs, exhausted):\n    try:\n        return True, await method(**kwargs)\n    except exhausted as error:\n        return False, error\n\n\nasync def _record_summariser_request(request):\n    return None\n";

fn helper_module(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyModule>> = pyo3::sync::PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyModule>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file =
            std::ffi::CString::new(file).map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(PyModule::from_code(py, HELPER, &file, c"protocore._rs._host_pass")?.unbind())
    })?;
    Ok(made.bind(py))
}

fn helper(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    helper_module(py)?.getattr("_host_pass")
}

/// The coroutine of `engine.context_manager.<pass>(**keywords)`.
pub(crate) fn start(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    call: &HostPassCall,
) -> PyResult<Py<PyAny>> {
    let method = engine.getattr("context_manager")?.getattr(if call.force {
        "force_compaction"
    } else {
        "run_compaction"
    })?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("history", engine.getattr("history")?)?;
    kwargs.set_item("compaction_state", engine.getattr("compaction_state")?)?;
    kwargs.set_item("tenant_id", &call.tenant_id)?;
    kwargs.set_item("model_name", &call.model_name)?;
    kwargs.set_item(
        "observability",
        match &call.observability {
            Some(context) => model_to_host(
                py,
                "protocore.contracts.llm.LLMObservabilityContext",
                context,
            )?,
            None => py.None(),
        },
    )?;
    // The reactive pass hands `reactive=True` and none of the turn pass's
    // `protect_tail_from_index`, `record_request` and `llm_tiers`
    // (`query.py:6074-6086`): a replacement is called with exactly the
    // reference's keywords. The turn's pass hands all three (`:2946-2970`).
    if call.reactive {
        kwargs.set_item("reactive", true)?;
    } else {
        kwargs.set_item("protect_tail_from_index", call.protect_tail_from_index)?;
        kwargs.set_item(
            "record_request",
            helper_module(py)?.getattr("_record_summariser_request")?,
        )?;
        kwargs.set_item("llm_tiers", call.llm_tiers)?;
    }
    kwargs.set_item("overhead_tokens", call.overhead_tokens)?;
    if !call.reactive {
        kwargs.set_item("measured_prompt_tokens", call.measured_prompt_tokens)?;
    }
    let exhausted = facade_attr(py, COMPACTION, "CompactionExhaustedError")?;
    Ok(helper(py)?.call1((method, kwargs, exhausted))?.unbind())
}

fn counts(value: &Bound<'_, PyAny>) -> PyResult<IndexMap<String, i64>> {
    let mut out = IndexMap::new();
    if value.is_none() {
        return Ok(out);
    }
    for (key, count) in value.cast::<PyDict>()?.iter() {
        out.insert(key.extract()?, count.extract()?);
    }
    Ok(out)
}

fn optional<T>(
    attempt: &Bound<'_, PyAny>,
    name: &str,
    read: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T>,
) -> PyResult<Option<T>> {
    let value = attempt.getattr(name)?;
    if value.is_none() {
        return Ok(None);
    }
    read(&value).map(Some)
}

/// The crate's `CompactionAttempt` of the facade's.
fn attempt_of(a: &Bound<'_, PyAny>) -> PyResult<CompactionAttempt> {
    let int = |name: &str| -> PyResult<i64> { a.getattr(name)?.extract() };
    Ok(CompactionAttempt {
        tier1: optional(a, "tier1", |r| {
            Ok(Tier1Result {
                tokens_freed: r.getattr("tokens_freed")?.extract()?,
                blob_refs_created: r
                    .getattr("blob_refs_created")?
                    .try_iter()?
                    .map(|i| i?.extract::<String>())
                    .collect::<PyResult<_>>()?,
                messages_modified: r.getattr("messages_modified")?.extract()?,
                masked_by_age: r.getattr("masked_by_age")?.extract()?,
            })
        })?,
        tier2: optional(a, "tier2", |r| {
            Ok(Tier2Result {
                turns_summarised: r.getattr("turns_summarised")?.extract()?,
                tokens_freed: r.getattr("tokens_freed")?.extract()?,
                units_attempted: r.getattr("units_attempted")?.extract()?,
                failures: counts(&r.getattr("failures")?)?,
                recovered: counts(&r.getattr("recovered")?)?,
            })
        })?,
        tier3: optional(a, "tier3", |r| {
            Ok(Tier3Result {
                spans_folded: r.getattr("spans_folded")?.extract()?,
                messages_folded: r.getattr("messages_folded")?.extract()?,
                tokens_freed: r.getattr("tokens_freed")?.extract()?,
                spans_attempted: r.getattr("spans_attempted")?.extract()?,
                failures: counts(&r.getattr("failures")?)?,
            })
        })?,
        floor: optional(a, "floor", |r| {
            Ok(FloorResult {
                messages_dropped: r.getattr("messages_dropped")?.extract()?,
                tokens_freed: r.getattr("tokens_freed")?.extract()?,
                reached: r.getattr("reached")?.extract()?,
            })
        })?,
        tokens_before: int("tokens_before")?,
        tokens_after: int("tokens_after")?,
        prompt_before: int("prompt_before")?,
        prompt_after: int("prompt_after")?,
        trigger_tokens: int("trigger_tokens")?,
        configured_trigger_tokens: int("configured_trigger_tokens")?,
        trigger_limited_by: a.getattr("trigger_limited_by")?.extract()?,
        target_tokens: int("target_tokens")?,
        fixed_tokens: int("fixed_tokens")?,
        ledger_tokens: int("ledger_tokens")?,
        outcome: a.getattr("outcome")?.extract()?,
    })
}

/// What `_host_pass` answered: `(True, attempt)` or `(False, error)`.
pub(crate) fn finish(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<HostPassOutcome> {
    let pair = value.cast::<PyTuple>()?;
    let (ok, item) = (pair.get_item(0)?.is_truthy()?, pair.get_item(1)?);
    if ok {
        return attempt_of(&item).map(Ok);
    }
    let message: String = item.str()?.extract()?;
    let cause = item.getattr("__cause__")?;
    let cause = (!cause.is_none()).then(|| {
        TierFailure::Port(crate::rt::host_error::port_error_from_py(
            py,
            PyErr::from_value(cause),
        ))
    });
    Ok(Err((message, cause)))
}

/// `_proactive_pass_is_idle(engine, *, force, protect_tail_from_index,
/// llm_tiers)` (`query.py:2802`): the turn's own probe memory, the host's
/// `has_proactive_work` asked when the host replaced it.
#[pyfunction]
#[pyo3(name = "_proactive_pass_is_idle", signature = (engine, *, force, protect_tail_from_index, llm_tiers))]
fn proactive_pass_is_idle(
    engine: &Bound<'_, PyAny>,
    force: bool,
    protect_tail_from_index: Option<i64>,
    llm_tiers: bool,
) -> PyResult<bool> {
    let py = engine.py();
    let core = engine.cast::<crate::engine::core::QueryEngineCore>()?;
    core.get().refuse_replaced_manager_methods(py)?;
    let native = core.get().engine("_proactive_pass_is_idle")?.clone();
    let mut raised: Option<PyErr> = None;
    let answer = protocore::runtime::query::compaction_round::proactive_pass_is_idle_by(
        &native,
        force,
        protect_tail_from_index,
        llm_tiers,
        |_host| {
            let kwargs = PyDict::new(py);
            let asked = (|| -> PyResult<bool> {
                kwargs.set_item("force", force)?;
                kwargs.set_item("protect_tail_from_index", protect_tail_from_index)?;
                kwargs.set_item("llm_tiers", llm_tiers)?;
                engine
                    .getattr("context_manager")?
                    .getattr("has_proactive_work")?
                    .call(
                        (
                            engine.getattr("history")?,
                            engine.getattr("compaction_state")?,
                        ),
                        Some(&kwargs),
                    )?
                    .is_truthy()
            })();
            asked.map_err(|err| {
                raised = Some(err);
                protocore::runtime::query_engine::TurnError::Internal(
                    "has_proactive_work raised".into(),
                )
            })
        },
    );
    if let Some(err) = raised {
        return Err(err);
    }
    answer.map_err(|err| {
        crate::rt::host_error::port_error_into_py(py, &protocore::ports::PortError::from(err))
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, "protocore.runtime.query")?;
    ns.add_function(wrap_pyfunction!(proactive_pass_is_idle, &ns)?)?;
    Ok(())
}
