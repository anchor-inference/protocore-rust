// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule};

use protocore::contracts::llm::{LLMStreamEvent, ProviderDelta};
use protocore::runtime::llm::delta_bridge;

use crate::compat::{read_model, register_submodule, wrap_model};
use crate::coroutine::{NativeAsyncGenerator, await_py, emit, shared};
use crate::runtime::events::envelope::turn_event_to_py;

fn delta_to_py(py: Python<'_>, delta: &ProviderDelta) -> PyResult<Py<PyAny>> {
    wrap_model(py, "protocore.contracts.llm", "ProviderDelta", delta)
}

/// Translate a stream of provider events into the deltas the loop reads.
///
/// The upstream belongs to the caller, so each step of it is awaited on the
/// caller's own event loop; an event this layer does not know is dropped and
/// the iteration carries on, which is what makes a telemetry-only event
/// harmless rather than a stall.
#[pyfunction]
#[pyo3(name = "stream_events_to_provider_deltas")]
fn stream_events_to_provider_deltas_py(
    py: Python<'_>,
    upstream: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let iterator: Py<PyAny> = match upstream.call_method0("__aiter__") {
        Ok(iterator) => iterator.unbind(),
        Err(_) => upstream.unbind(),
    };
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        loop {
            let step = Python::attach(|py| {
                iterator
                    .bind(py)
                    .call_method0("__anext__")
                    .map(Bound::unbind)
            })?;
            let event = match await_py(&driven_shared, step).await {
                Ok(event) => event,
                Err(err) => {
                    let done = Python::attach(|py| err.is_instance_of::<PyStopAsyncIteration>(py));
                    if done {
                        break;
                    }
                    return Err(err);
                }
            };
            let read: LLMStreamEvent =
                Python::attach(|py| read_model(event.bind(py), "LLMStreamEvent"))?;
            let Some(delta) = delta_bridge::event_to_provider_delta(&read) else {
                continue;
            };
            let item = Python::attach(|py| delta_to_py(py, &delta))?;
            emit(&driven_shared, item).await?;
        }
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Translate one delta into the envelopes a reader sees, if any.
#[pyfunction]
#[pyo3(name = "delta_to_turn_events")]
#[pyo3(signature = (delta, *, run_id, turn_id, block_idx))]
fn delta_to_turn_events_py(
    py: Python<'_>,
    delta: Bound<'_, PyAny>,
    run_id: &str,
    turn_id: &str,
    block_idx: i64,
) -> PyResult<Py<PyAny>> {
    let read: ProviderDelta = read_model(&delta, "ProviderDelta")?;
    let events = delta_bridge::delta_to_turn_events(&read, run_id, turn_id, block_idx);
    let out = PyList::empty(py);
    for event in events {
        out.append(turn_event_to_py(py, event)?)?;
    }
    Ok(out.into_any().unbind())
}

/// Map a provider's own stop reason onto the four the loop knows.
#[pyfunction]
#[pyo3(name = "_normalise_finish_reason")]
fn normalise_finish_reason_py(value: &Bound<'_, PyAny>) -> PyResult<&'static str> {
    let stated = match value.extract::<String>() {
        Ok(text) => serde_json::Value::String(text),
        Err(_) => serde_json::Value::String(value.str()?.to_string_lossy().into_owned()),
    };
    Ok(protocore::runtime::llm::delta_bridge::normalise_finish_reason(&stated))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "delta_bridge",
        "protocore._native.runtime.llm.delta_bridge",
    )?;
    m.add_function(wrap_pyfunction!(stream_events_to_provider_deltas_py, &m)?)?;
    m.add_function(wrap_pyfunction!(delta_to_turn_events_py, &m)?)?;
    m.add_function(wrap_pyfunction!(normalise_finish_reason_py, &m)?)?;
    Ok(())
}
