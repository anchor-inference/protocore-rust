// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the run is waiting for (`query_engine.py:2824-2935`, `:3148-3162`),
//! a `#[pymethods]` block of its own on the engine: the open interrupts are
//! the crate's (`EngineState::pending_interrupts`), read and written here as
//! the facade's `PendingInterrupt` values.

use protocore::contracts::interrupt::{
    InterruptKind, PendingInterrupt, find_interrupt_for_call, interrupts_of_kind, new_interrupt_id,
    park_interrupt, release_interrupt,
};
use protocore::runtime::intent;
use protocore::runtime::query_engine::QueryEngine;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use serde_json::{Map, Value};

use crate::bind::leaves::facade_attr;
use crate::engine::core::QueryEngineCore;

const MODULE: &str = "protocore.contracts.interrupt";

/// The facade's `PendingInterrupt` of one of the crate's.
fn to_host<'py>(py: Python<'py>, interrupt: &PendingInterrupt) -> PyResult<Bound<'py, PyAny>> {
    let data = crate::types::pydantic::to_py(py, &Value::Object(interrupt.to_dict()))?;
    facade_attr(py, MODULE, "PendingInterrupt")?.call_method1("from_dict", (data,))
}

/// The crate's `PendingInterrupt` of one of the facade's (its `to_dict()`).
pub(crate) fn from_host(interrupt: &Bound<'_, PyAny>) -> PyResult<PendingInterrupt> {
    let data = interrupt.call_method0("to_dict")?;
    let data: Map<String, Value> = crate::types::pydantic::depythonize(&data).map_err(|e| {
        PyTypeError::new_err(format!(
            "a pending interrupt whose payload is not JSON cannot be held by the native \
             engine: {e}"
        ))
    })?;
    match PendingInterrupt::from_dict(&data) {
        Ok(parsed) => Ok(parsed),
        Err(e) => {
            let class = facade_attr(interrupt.py(), MODULE, "InterruptResolutionError")?;
            Err(PyErr::from_value(class.call1((e.0,))?))
        }
    }
}

fn tuple_of<'py>(
    py: Python<'py>,
    interrupts: &[PendingInterrupt],
) -> PyResult<Bound<'py, PyTuple>> {
    let items = interrupts
        .iter()
        .map(|i| to_host(py, i))
        .collect::<PyResult<Vec<_>>>()?;
    PyTuple::new(py, items)
}

/// `payload` of a park: `dict(payload or {})`, held as JSON.
fn payload_of(payload: Option<&Bound<'_, PyAny>>) -> PyResult<Map<String, Value>> {
    let Some(payload) = payload.filter(|p| !p.is_none()) else {
        return Ok(Map::new());
    };
    let dict = payload
        .py()
        .import("builtins")?
        .getattr("dict")?
        .call1((payload,))?;
    crate::types::pydantic::depythonize(&dict).map_err(|e| {
        PyTypeError::new_err(format!(
            "an interrupt payload that is not JSON cannot be held by the native engine: {e}"
        ))
    })
}

/// `int(time.time() * 1000)`, the host's clock as the reference reads it.
fn now_ms(py: Python<'_>) -> PyResult<i64> {
    let now: f64 = py.import("time")?.getattr("time")?.call0()?.extract()?;
    let ms = py
        .import("builtins")?
        .getattr("int")?
        .call1((now * 1000.0,))?
        .extract::<i64>()?;
    Ok(ms)
}

/// `_interrupt_expiry_ms(created_at_ms)` (`:2850`): an expiry past 64 bits
/// is refused loudly (`interrupt_expiry_ms`).
fn expiry_ms(engine: &QueryEngine, created_at_ms: i64) -> PyResult<Option<i64>> {
    protocore::runtime::query::dispatch::interrupt_expiry_ms(
        created_at_ms,
        engine.rc().pending_interrupt_ttl_seconds,
    )
    .map_err(|error| {
        crate::surface::unbuilt::note_unbuilt_hit();
        crate::surface::unbuilt::UnbuiltError::new_err(error.to_string())
    })
}

/// `park_interrupt(interrupt)` (`:2833`): recorded, and returned as parked.
fn park(engine: &QueryEngine, interrupt: PendingInterrupt, approval: bool) -> PendingInterrupt {
    let call = interrupt.tool_call_id.clone();
    engine.with_state_host(|s| {
        s.pending_interrupts = park_interrupt(&s.pending_interrupts, interrupt);
        if approval && let Some(at) = intent::find_intent(&s.open_intents, &call) {
            intent::mark_pending_approval(&mut s.open_intents[at]);
        }
        find_interrupt_for_call(&s.pending_interrupts, &call)
            .cloned()
            .expect("a wait just parked is recorded against its call")
    })
}

/// `tool_name or self.tool_name_for(tool_call_id)`.
fn name_for(engine: &QueryEngine, tool_call_id: &str, tool_name: &str) -> String {
    if tool_name.is_empty() {
        protocore::runtime::query::stream::tool_name_for(engine, tool_call_id)
    } else {
        tool_name.to_owned()
    }
}

#[pymethods]
impl QueryEngineCore {
    /// `pending_interrupts` (`:2824`): everything this run is waiting for, in
    /// the order it started waiting.
    #[getter]
    fn pending_interrupts<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let open = self
            .engine("pending_interrupts")?
            .with_state_host(|s| s.pending_interrupts.clone());
        tuple_of(py, &open)
    }

    /// `park_interrupt(interrupt)` (`:2833`).
    fn park_interrupt<'py>(
        &self,
        py: Python<'py>,
        interrupt: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let engine = self.engine("park_interrupt")?;
        let parked = park(engine, from_host(&interrupt)?, false);
        to_host(py, &parked)
    }

    /// `mark_pending_approval(tool_call_id, *, tool_name="", payload=None)`
    /// (`:2856`): the call parked at an approval gate, and its intent record
    /// moved off "dispatched".
    #[pyo3(signature = (tool_call_id, *, tool_name = "", payload = None))]
    fn mark_pending_approval<'py>(
        &self,
        py: Python<'py>,
        tool_call_id: &str,
        tool_name: &str,
        payload: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let engine = self.engine("mark_pending_approval")?;
        let created = now_ms(py)?;
        let interrupt = PendingInterrupt {
            interrupt_id: new_interrupt_id(),
            kind: InterruptKind::Approval,
            tool_call_id: tool_call_id.to_owned(),
            tool_name: name_for(engine, tool_call_id, tool_name),
            payload: payload_of(payload.as_ref())?,
            created_at_ms: created,
            expires_at_ms: expiry_ms(engine, created)?,
        };
        to_host(py, &park(engine, interrupt, true))
    }

    /// `mark_awaiting_answer(tool_call_id, *, tool_name="", payload=None,
    /// kind=InterruptKind.question)` (`:2891`).
    #[pyo3(signature = (tool_call_id, *, tool_name = "", payload = None, kind = None))]
    fn mark_awaiting_answer<'py>(
        &self,
        py: Python<'py>,
        tool_call_id: &str,
        tool_name: &str,
        payload: Option<Bound<'py, PyAny>>,
        kind: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let engine = self.engine("mark_awaiting_answer")?;
        let kind = match kind {
            None => InterruptKind::Question,
            Some(kind) => {
                let kind = facade_attr(py, MODULE, "InterruptKind")?.call1((kind,))?;
                kind.getattr("value")?
                    .extract::<String>()?
                    .parse::<InterruptKind>()
                    .map_err(|_| {
                        PyTypeError::new_err("an interrupt kind this build cannot place")
                    })?
            }
        };
        let created = now_ms(py)?;
        let interrupt = PendingInterrupt {
            interrupt_id: new_interrupt_id(),
            kind,
            tool_call_id: tool_call_id.to_owned(),
            tool_name: name_for(engine, tool_call_id, tool_name),
            payload: payload_of(payload.as_ref())?,
            created_at_ms: created,
            expires_at_ms: expiry_ms(engine, created)?,
        };
        to_host(py, &park(engine, interrupt, false))
    }

    /// `pending_approval_tool_call_id()` (`:2920`): the call parked for a
    /// decision, when exactly one is.
    fn pending_approval_tool_call_id(&self) -> PyResult<Option<String>> {
        let open = self
            .engine("pending_approval_tool_call_id")?
            .with_state_host(|s| s.pending_interrupts.clone());
        let approvals = interrupts_of_kind(&open, InterruptKind::Approval);
        Ok(match approvals.as_slice() {
            [one] => Some(one.tool_call_id.clone()),
            _ => None,
        })
    }

    /// `clear_pending_approval(tool_call_id)` (`:3148`).
    fn clear_pending_approval(&self, tool_call_id: &str) -> PyResult<()> {
        self.engine("clear_pending_approval")?.with_state_host(|s| {
            s.pending_interrupts =
                release_interrupt(&s.pending_interrupts, None, Some(tool_call_id));
        });
        Ok(())
    }

    /// `release_interrupt(interrupt_id)` (`:3154`).
    fn release_interrupt(&self, interrupt_id: &str) -> PyResult<()> {
        self.engine("release_interrupt")?.with_state_host(|s| {
            s.pending_interrupts =
                release_interrupt(&s.pending_interrupts, Some(interrupt_id), None);
        });
        Ok(())
    }

    /// `tool_name_for(tool_call_id)` (`:2817`).
    fn tool_name_for(&self, tool_call_id: &str) -> PyResult<String> {
        Ok(protocore::runtime::query::stream::tool_name_for(
            self.engine("tool_name_for")?,
            tool_call_id,
        ))
    }
}

/// `engine._pending_interrupts`: a tuple of the facade's values.
fn get_pending(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let open = engine.with_state_host(|s| s.pending_interrupts.clone());
    Ok(tuple_of(py, &open)?.into_any().unbind())
}

fn set_pending(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let open = value
        .try_iter()?
        .map(|item| from_host(&item?))
        .collect::<PyResult<Vec<_>>>()?;
    engine.with_state_host(|s| s.pending_interrupts = open);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    use crate::engine::slot_attrs::{SlotAttr, register};
    register(
        m.py(),
        SlotAttr {
            name: "_pending_interrupts",
            area: "resume",
            get: get_pending,
            set: set_pending,
            del: None,
        },
    )
}
