// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_result_entry_cap`: `cap_fresh_result` and its
//! helpers.
//!
//! `cap_fresh_result` is a native coroutine: it decides (crate), awaits the
//! host's `blob_store.put(...)` on the caller's loop when the value has to be
//! stored, cuts the text (crate, which also writes the reference's warning to
//! the module's logger) and returns `dataclasses.replace` of the outcome.

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::runtime::tool_dispatch::DispatchOutcome;
use protocore::runtime::tool_result_entry_cap::{
    Chars, EntryCapPlan, STORED_CONTENT_TYPE, TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY,
    blob_put_request, entry_cap_plan, finish_cap, head_within, middle_marker, pointer, tail_within,
};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use super::convert::{Awaiting, Resumed, dict_of, outcome_of, py_str, replace};
use crate::bind::leaves::add_function;
use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.tool_result_entry_cap";

enum State {
    Start,
    Storing(Awaiting),
    Done,
}

impl crate::gc::Trace for State {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        match self {
            State::Storing(awaiting) => crate::gc::Trace::trace(awaiting, visit),
            State::Start | State::Done => Ok(()),
        }
    }
}

struct CapBody {
    outcome: Py<PyAny>,
    native: DispatchOutcome,
    rc: Arc<LoopConstants>,
    blob_store: Py<PyAny>,
    tenant_id: Py<PyAny>,
    reserve_tokens: i64,
    plan: Option<EntryCapPlan>,
    state: State,
}

impl CapBody {
    fn finish(&mut self, py: Python<'_>, reference: &str) -> PyResult<Step> {
        self.state = State::Done;
        let plan = self.plan.as_ref().expect("a plan before the cut");
        let cut = finish_cap(&self.native, plan, reference, &self.rc);
        let outcome = self.outcome.bind(py);
        let metadata = PyDict::new(py);
        let given = outcome.getattr("metadata")?;
        if given.is_truthy()? {
            metadata.update(given.cast::<pyo3::types::PyMapping>()?)?;
        }
        let record = cut
            .metadata
            .as_ref()
            .and_then(|m| m.get(TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY))
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        metadata.set_item(TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY, dict_of(py, &record)?)?;
        let changes = PyDict::new(py);
        changes.set_item("content", cut.content)?;
        changes.set_item("canonical_content", py.None())?;
        changes.set_item("canonical_ref", reference)?;
        changes.set_item("metadata", metadata)?;
        Ok(Step::Return(replace(outcome, &changes)?.unbind()))
    }

    fn stored(&mut self, py: Python<'_>, resumed: Resumed) -> PyResult<Step> {
        match resumed {
            Resumed::Yield(value) => Ok(Step::Yield(value)),
            Resumed::Done(stored) => {
                let reference = py_str(&stored.bind(py).getattr("ref")?)?;
                self.finish(py, &reference)
            }
        }
    }
}

crate::gc::trace_fields!(CapBody {
    outcome,
    blob_store,
    tenant_id,
    state
});

impl Body for CapBody {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::Trace::trace(self, visit)
    }

    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match std::mem::replace(&mut self.state, State::Done) {
            State::Start => {
                if let Input::Throw(error) = input {
                    return Err(error);
                }
                let Some(plan) = entry_cap_plan(&self.native, &self.rc, self.reserve_tokens) else {
                    return Ok(Step::Return(self.outcome.clone_ref(py)));
                };
                self.plan = Some(plan);
                match blob_put_request(&self.native) {
                    None => {
                        let reference = self.native.canonical_ref.clone().unwrap_or_default();
                        self.finish(py, &reference)
                    }
                    Some((bytes, metadata)) => {
                        let kwargs = PyDict::new(py);
                        kwargs.set_item("tenant_id", self.tenant_id.bind(py))?;
                        kwargs.set_item("content", PyBytes::new(py, &bytes))?;
                        kwargs.set_item("content_type", STORED_CONTENT_TYPE)?;
                        kwargs.set_item("metadata", dict_of(py, &metadata)?)?;
                        let put = self
                            .blob_store
                            .bind(py)
                            .call_method("put", (), Some(&kwargs))?;
                        let (awaiting, first) = Awaiting::start(&put)?;
                        self.state = State::Storing(awaiting);
                        let step = self.stored(py, first)?;
                        Ok(step)
                    }
                }
            }
            State::Storing(awaiting) => {
                let resumed = awaiting.resume(py, input)?;
                if let Resumed::Yield(_) = resumed {
                    self.state = State::Storing(awaiting);
                }
                self.stored(py, resumed)
            }
            State::Done => match input {
                Input::Throw(error) => Err(error),
                Input::Send(_) => Err(pyo3::exceptions::PyRuntimeError::new_err(
                    "cannot reuse already awaited coroutine",
                )),
            },
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        if let State::Storing(awaiting) = std::mem::replace(&mut self.state, State::Done) {
            awaiting.close(py)?;
        }
        Ok(())
    }
}

/// ``outcome`` with its text cut to the per-result limit, or unchanged.
#[pyfunction]
#[pyo3(signature = (outcome, *, rc, blob_store, tenant_id, reserve_tokens = 0))]
fn cap_fresh_result(
    py: Python<'_>,
    outcome: Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    blob_store: Bound<'_, PyAny>,
    tenant_id: Bound<'_, PyAny>,
    reserve_tokens: i64,
) -> PyResult<Py<NativeCoroutine>> {
    let native = outcome_of(&outcome)?;
    let body = CapBody {
        outcome: outcome.unbind(),
        native,
        rc: snapshot_of(rc)?,
        blob_store: blob_store.unbind(),
        tenant_id: tenant_id.unbind(),
        reserve_tokens,
        plan: None,
        state: State::Start,
    };
    NativeCoroutine::new(py, "cap_fresh_result", body)
}

#[pyfunction]
#[pyo3(signature = (*, original_tokens, limit, kept_chars, r#ref))]
fn _pointer(original_tokens: i64, limit: i64, kept_chars: usize, r#ref: &str) -> String {
    pointer(original_tokens, limit, kept_chars, r#ref)
}

/// The line standing where the middle of a head-and-tail cut was.
#[pyfunction]
#[pyo3(signature = (*, original_tokens, limit, omitted_chars, r#ref))]
fn _middle_marker(original_tokens: i64, limit: i64, omitted_chars: usize, r#ref: &str) -> String {
    middle_marker(original_tokens, limit, omitted_chars, r#ref)
}

/// The longest prefix of ``content`` whose estimate fits ``budget_tokens``.
#[pyfunction]
fn _head_within(content: &str, budget_tokens: i64, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    let rc = snapshot_of(rc)?;
    let chars = Chars::new(content);
    Ok(chars
        .head(head_within(&chars, budget_tokens, &rc))
        .to_string())
}

/// The longest suffix of ``content`` whose estimate fits ``budget_tokens``.
#[pyfunction]
fn _tail_within(content: &str, budget_tokens: i64, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    let rc = snapshot_of(rc)?;
    let chars = Chars::new(content);
    let kept = tail_within(&chars, budget_tokens, &rc);
    Ok(if kept > 0 {
        chars.tail(kept).to_string()
    } else {
        String::new()
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add(
        "logger",
        py.import("logging")?.call_method1("getLogger", (MODULE,))?,
    )?;
    ns.add(
        "TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY",
        TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY,
    )?;
    for function in [
        wrap_pyfunction!(cap_fresh_result, &ns)?,
        wrap_pyfunction!(_pointer, &ns)?,
        wrap_pyfunction!(_middle_marker, &ns)?,
        wrap_pyfunction!(_head_within, &ns)?,
        wrap_pyfunction!(_tail_within, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
