// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.llm.delta_bridge` over the crate's
//! (`protocore::runtime::llm::delta_bridge`).
//!
//! The names the translation acts on and the finish-reason table are the
//! crate's. The host's events and deltas are read as the reference reads
//! them (`evt.name`, `evt.payload or {}`, `payload.get(key, default)`,
//! truthiness) and the facade's `ProviderDelta` / `TurnEvent` are made with
//! the reference's keyword arguments, so a value the model refuses is
//! refused with the model's own error.
//!
//! `stream_events_to_provider_deltas(upstream)` is an async iterator whose
//! `__anext__` is a native coroutine awaiting `anext(upstream)` in the
//! awaiting task; unlike the reference's async generator it is not an
//! `inspect.isasyncgen` object.

use protocore::runtime::llm::delta_bridge as core;
use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use super::driven::{Machine, Next, coroutine};
use crate::bind::leaves::coro::{NativeCoroutine, Ready};
use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.llm.delta_bridge";
const LLM: &str = "protocore.contracts.llm";
const EVENTS: &str = "protocore.runtime.events";

fn delta_kind<'py>(py: Python<'py>, member: &str) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, LLM, "ProviderDeltaKind")?.getattr(member)
}

/// `str(value).lower()` through the crate's table.
fn finish_reason(value: &Bound<'_, PyAny>) -> PyResult<&'static str> {
    let lowered: String = value.str()?.call_method0("lower")?.extract()?;
    Ok(core::normalise_finish_reason(&lowered).as_str())
}

/// `_normalise_finish_reason(value)`.
#[pyfunction]
fn _normalise_finish_reason(value: &Bound<'_, PyAny>) -> PyResult<&'static str> {
    finish_reason(value)
}

/// The `ProviderDelta` one event becomes (`delta_bridge.py:43-114`), `None`
/// for an event the translation skips.
fn translate<'py>(evt: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = evt.py();
    let name = evt.getattr("name")?;
    let payload = evt.getattr("payload")?;
    let payload = if payload.is_truthy()? {
        payload
    } else {
        PyDict::new(py).into_any()
    };
    // `name == "..."`: only a string equals one of the names.
    let name: Option<String> = if name.is_instance_of::<PyString>() {
        Some(name.extract()?)
    } else {
        None
    };
    let Some(name) = name else {
        return Ok(None);
    };
    let get = |key: &str| payload.call_method1("get", (key,));
    let get_or =
        |key: &str, default: Bound<'py, PyAny>| payload.call_method1("get", (key, default));
    let kwargs = PyDict::new(py);
    match name.as_str() {
        core::CONTENT_BLOCK_DELTA => {
            let text = get_or("text", PyString::new(py, "").into_any())?;
            let kind = get_or("kind", PyString::new(py, "text").into_any())?;
            let member = if kind.eq(core::THINKING_KIND)? {
                "thinking"
            } else {
                "text"
            };
            kwargs.set_item("kind", delta_kind(py, member)?)?;
            kwargs.set_item("content", text)?;
        }
        core::CONTENT_BLOCK_STOP => {
            kwargs.set_item("kind", delta_kind(py, "text")?)?;
            kwargs.set_item("content", "")?;
            kwargs.set_item("is_block_end", true)?;
        }
        core::TOOL_USE_START => {
            kwargs.set_item("kind", delta_kind(py, "tool_use_start")?)?;
            kwargs.set_item("tool_call_id", get("tool_call_id")?)?;
            kwargs.set_item("tool_name", get("tool_name")?)?;
        }
        core::TOOL_USE_INPUT_DELTA => {
            kwargs.set_item("kind", delta_kind(py, "tool_use_input")?)?;
            kwargs.set_item("tool_call_id", get("tool_call_id")?)?;
            kwargs.set_item("tool_input_delta", get("partial_input_json")?)?;
        }
        core::TOOL_USE_STOP => {
            let no = || pyo3::types::PyBool::new(py, false).to_owned().into_any();
            kwargs.set_item("kind", delta_kind(py, "tool_use_stop")?)?;
            kwargs.set_item("tool_call_id", get("tool_call_id")?)?;
            kwargs.set_item("tool_input_final", get("final_input")?)?;
            kwargs.set_item("is_block_end", true)?;
            kwargs.set_item(
                "truncated_by_output_cap",
                get_or("truncated_by_output_cap", no())?.is_truthy()?,
            )?;
            kwargs.set_item(
                "args_partial_truncated",
                get_or("args_partial_truncated", no())?.is_truthy()?,
            )?;
        }
        core::USAGE => {
            kwargs.set_item("kind", delta_kind(py, "usage")?)?;
            kwargs.set_item(
                "usage",
                py.import("builtins")?.getattr("dict")?.call1((&payload,))?,
            )?;
        }
        core::MESSAGE_STOP => {
            let stop_reason = get_or("stop_reason", PyString::new(py, "stop").into_any())?;
            kwargs.set_item("kind", delta_kind(py, "finish")?)?;
            kwargs.set_item("finish_reason", finish_reason(&stop_reason)?)?;
        }
        // `message_start`, `content_block_start` and unknown names.
        _ => return Ok(None),
    }
    Ok(Some(
        facade_attr(py, LLM, "ProviderDelta")?.call((), Some(&kwargs))?,
    ))
}

/// The async iterator `stream_events_to_provider_deltas(upstream)` returns.
#[pyclass(
    name = "provider_delta_stream",
    module = "protocore.runtime.llm.delta_bridge"
)]
pub(crate) struct PyDeltaStream {
    upstream: Py<PyAny>,
    /// `aiter(upstream)`, taken at the first `__anext__` (where the
    /// reference's generator body starts).
    iterator: Option<Py<PyAny>>,
    done: bool,
}

crate::gc::gc_class!(PyDeltaStream {
    traverse: [upstream, iterator],
    clear: [iterator]
});

/// One `__anext__`: await upstream items until one yields a delta.
struct NextDelta {
    stream: Py<PyDeltaStream>,
}

impl NextDelta {
    fn pull(&mut self, py: Python<'_>) -> PyResult<Next> {
        let stream = self.stream.bind(py);
        let iterator = {
            let mut this = stream.borrow_mut();
            if this.done {
                return Err(PyStopAsyncIteration::new_err(()));
            }
            match &this.iterator {
                Some(it) => it.clone_ref(py),
                None => {
                    let it = py
                        .import("builtins")?
                        .getattr("aiter")?
                        .call1((this.upstream.bind(py),))
                        .inspect_err(|_| this.done = true)?
                        .unbind();
                    this.iterator = Some(it.clone_ref(py));
                    it
                }
            }
        };
        let awaitable = py
            .import("builtins")?
            .getattr("anext")?
            .call1((iterator.bind(py),))
            .inspect_err(|_| stream.borrow_mut().done = true)?;
        Ok(Next::Await(awaitable.unbind()))
    }
}

impl Machine for NextDelta {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        self.pull(py)
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        let evt = match result {
            Ok(evt) => evt.into_bound(py),
            Err(error) => {
                // The upstream ended or raised: so does the generator.
                self.stream.bind(py).borrow_mut().done = true;
                return Err(error);
            }
        };
        match translate(&evt) {
            Ok(Some(delta)) => Ok(Next::Return(delta.unbind())),
            Ok(None) => self.pull(py),
            Err(error) => {
                self.stream.bind(py).borrow_mut().done = true;
                Err(error)
            }
        }
    }
}

#[pymethods]
impl PyDeltaStream {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        coroutine(
            py,
            "stream_events_to_provider_deltas",
            NextDelta { stream: slf },
        )
    }

    /// `aclose()`: the generator ends; the upstream is left as the
    /// reference's `async for` leaves it.
    fn aclose(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        slf.bind(py).borrow_mut().done = true;
        NativeCoroutine::new(
            py,
            "stream_events_to_provider_deltas.aclose",
            Ready::new(|py: Python<'_>| Ok(py.None())),
        )
    }
}

/// `stream_events_to_provider_deltas(upstream)`.
#[pyfunction]
fn stream_events_to_provider_deltas(upstream: &Bound<'_, PyAny>) -> PyResult<Py<PyDeltaStream>> {
    Py::new(
        upstream.py(),
        PyDeltaStream {
            upstream: upstream.clone().unbind(),
            iterator: None,
            done: false,
        },
    )
}

fn turn_event<'py>(
    py: Python<'py>,
    event_type: &str,
    run_id: &Bound<'py, PyAny>,
    payload: Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "type",
        facade_attr(py, EVENTS, "EventType")?.getattr(event_type)?,
    )?;
    kwargs.set_item("run_id", run_id)?;
    kwargs.set_item("payload", payload)?;
    facade_attr(py, EVENTS, "TurnEvent")?.call((), Some(&kwargs))
}

/// `delta_to_turn_events(delta, *, run_id, turn_id, block_idx)`.
#[pyfunction]
#[pyo3(signature = (delta, *, run_id, turn_id, block_idx))]
fn delta_to_turn_events<'py>(
    py: Python<'py>,
    delta: &Bound<'py, PyAny>,
    run_id: &Bound<'py, PyAny>,
    turn_id: &Bound<'py, PyAny>,
    block_idx: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let events = PyList::empty(py);
    let kind = delta.getattr("kind")?;
    let is = |member: &str| -> PyResult<bool> { Ok(kind.is(&delta_kind(py, member)?)) };
    let head = || -> PyResult<Bound<'py, PyDict>> {
        let payload = PyDict::new(py);
        payload.set_item("turn_id", turn_id)?;
        payload.set_item("block_idx", block_idx)?;
        Ok(payload)
    };
    for (member, delta_type) in [("text", "text_delta"), ("thinking", "thinking_delta")] {
        if is(member)? {
            let content = delta.getattr("content")?;
            if content.is_truthy()? {
                let inner = PyDict::new(py);
                inner.set_item("type", delta_type)?;
                inner.set_item("text", content)?;
                let payload = head()?;
                payload.set_item("delta", inner)?;
                events.append(turn_event(py, "CONTENT_BLOCK_DELTA", run_id, payload)?)?;
            }
            return Ok(events);
        }
    }
    if is("tool_use_start")? {
        let payload = head()?;
        payload.set_item("tool_call_id", delta.getattr("tool_call_id")?)?;
        payload.set_item("tool_name", delta.getattr("tool_name")?)?;
        events.append(turn_event(py, "TOOL_USE_START", run_id, payload)?)?;
        return Ok(events);
    }
    if is("tool_use_input")? {
        let payload = head()?;
        payload.set_item("tool_call_id", delta.getattr("tool_call_id")?)?;
        let partial = delta.getattr("tool_input_delta")?;
        let partial = if partial.is_truthy()? {
            partial
        } else {
            PyString::new(py, "").into_any()
        };
        payload.set_item("partial_input_json", partial)?;
        events.append(turn_event(py, "TOOL_USE_INPUT_DELTA", run_id, payload)?)?;
        return Ok(events);
    }
    if is("tool_use_stop")? {
        let payload = head()?;
        payload.set_item("tool_call_id", delta.getattr("tool_call_id")?)?;
        let final_input = delta.getattr("tool_input_final")?;
        let final_input = if final_input.is_truthy()? {
            final_input
        } else {
            PyDict::new(py).into_any()
        };
        payload.set_item("final_input", final_input)?;
        events.append(turn_event(py, "TOOL_USE_STOP", run_id, payload)?)?;
        return Ok(events);
    }
    // finish / usage are the loop's.
    Ok(events)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    for function in [
        wrap_pyfunction!(stream_events_to_provider_deltas, &ns)?,
        wrap_pyfunction!(_normalise_finish_reason, &ns)?,
        wrap_pyfunction!(delta_to_turn_events, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
