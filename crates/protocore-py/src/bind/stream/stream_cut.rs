// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The stream cuts of `protocore.runtime.query` (`query.py:6091-6470`): what
//! a host reads of the reasoning-only watch, and the closing of the streams
//! behind a provider's.
//!
//! The decisions are the crate's ([`ReasoningOnlyWatch`]). A host's stream is
//! closed through its own `aclose()`, which is a call into the host: the two
//! functions that do it, `_close_provider_streams(*streams)` and
//! `_as_provider_deltas(upstream)`, are the reference's own few lines over
//! the host's iterators, and run in the module this file builds.

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;

use pyo3::types::{PyDict, PyList};

use protocore::contracts::llm::{LLMRequest, ProviderDelta, StreamCutNotice};
use protocore::contracts::types::ToolCall;
use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::query::recovery::reasoning_cut_change;
use protocore::runtime::query::stream::{
    ReasoningOnlyWatch, StreamCallWatch, charge_cut_stream_usage, reasoning_cut_retries,
    stream_call_room,
};

use crate::compat::convert::FromHost;
use crate::engine::core::QueryEngineCore;
use crate::surface::namespace;

const QUERY: &str = "protocore.runtime.query";

static GLUE_MODULE: pyo3::sync::PyOnceLock<Py<PyModule>> = pyo3::sync::PyOnceLock::new();

const GLUE: &str = r#"
from __future__ import annotations

import inspect

from protocore.logging_utils import get_logger


def build():
    _logger = get_logger("protocore.runtime.query")

    async def _close_provider_streams(*streams: object) -> None:
        """Close each stream, outermost first, so the provider request is dropped.

        A stream that cannot be closed is logged and left: the stream was already
        abandoned, and a failure to say so to the provider is not the run's.
        """
        for stream in streams:
            aclose = getattr(stream, "aclose", None)
            if aclose is None:
                continue
            try:
                await aclose()
            except Exception as exc:
                _logger.warning(
                    "DIAG llm_stream.close_failed error_type=%s error=%s",
                    type(exc).__name__,
                    exc,
                )

    async def _as_provider_deltas(upstream):
        """Adapt either a :class:`ProviderDelta` or :class:`LLMStreamEvent` stream.

     The vLLM adapter (the host) emits :class:`ProviderDelta` natively.
     The in-memory mock emits :class:`LLMStreamEvent` — translate
     via :func:`stream_events_to_provider_deltas`.
     """
        from protocore.contracts.llm import LLMStreamEvent, ProviderDelta
        from protocore.runtime.llm.delta_bridge import stream_events_to_provider_deltas

        if inspect.iscoroutine(upstream):
            upstream = await upstream

        try:
            first = None
            async for item in upstream:
                first = item
                break

            if first is None:
                return

            if isinstance(first, ProviderDelta):
                yield first
                async for item in upstream:
                    if isinstance(item, ProviderDelta):
                        yield item
                return

            if isinstance(first, LLMStreamEvent):
                first_evt = first

                async def _chain():
                    yield first_evt
                    async for tail_item in upstream:
                        if isinstance(tail_item, LLMStreamEvent):
                            yield tail_item

                chained = _chain()
                converted = stream_events_to_provider_deltas(chained)
                try:
                    async for delta in converted:
                        yield delta
                finally:
                    await _close_provider_streams(converted, chained)
                return
        finally:
            await _close_provider_streams(upstream)

        _logger.warning("unknown LLM stream item type: %s", type(first).__name__)

    for function in (_close_provider_streams, _as_provider_deltas):
        function.__module__ = "protocore.runtime.query"
    return _close_provider_streams, _as_provider_deltas


async def read_watched(watch, stream):
    """``stream`` with the frames of the calls past the room held back.

    A stream that fails after the cut ends here instead: the calls kept are
    whole, and what failed was the part nobody was going to read.
    """
    try:
        async for delta in stream:
            for passed in watch._pass(delta):
                yield passed
    except Exception as exc:
        if not watch.cut:
            raise
        watch._failed_after_cut(type(exc).__name__)
"#;

/// `_stream_call_room(engine)`: how many calls of the message in flight the
/// admission runs, with what is left of the run's tool-call budget, or `None`.
#[pyfunction]
fn _stream_call_room(engine: &Bound<'_, PyAny>) -> PyResult<Option<(i64, Option<i64>)>> {
    let native = engine_of(engine, "_stream_call_room")?.engine("_stream_call_room")?;
    Ok(stream_call_room(native))
}

/// `_StreamCallWatch` (`query.py:6091`): stops reading one model message once
/// its tool calls are past what would run.
#[pyclass(name = "_StreamCallWatch", module = "protocore.runtime.query", frozen)]
struct PyStreamCallWatch {
    watch: LevelLock<StreamCallWatch>,
}

#[pymethods]
impl PyStreamCallWatch {
    #[new]
    #[pyo3(signature = (engine, room, *, budget_left))]
    fn new(engine: &Bound<'_, PyAny>, room: i64, budget_left: Option<i64>) -> PyResult<Self> {
        let native = engine_of(engine, "_StreamCallWatch")?.engine("_StreamCallWatch")?;
        Ok(Self {
            watch: LevelLock::new(Level::Cell, StreamCallWatch::new(native, room, budget_left)),
        })
    }

    /// `for_stream(engine)`: a watch for the stream about to be read, or
    /// `None` when nothing bounds it.
    #[classmethod]
    fn for_stream(
        _cls: &Bound<'_, pyo3::types::PyType>,
        engine: &Bound<'_, PyAny>,
    ) -> PyResult<Option<Self>> {
        let native = engine_of(engine, "_StreamCallWatch.for_stream")?
            .engine("_StreamCallWatch.for_stream")?;
        Ok(StreamCallWatch::for_stream(native).map(|watch| Self {
            watch: LevelLock::new(Level::Cell, watch),
        }))
    }

    /// `read(stream)`: `stream` with the frames of the calls past the room
    /// held back. A stream that fails after the cut ends there instead.
    fn read<'py>(
        slf: &Bound<'py, Self>,
        stream: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        GLUE_MODULE
            .get(slf.py())
            .ok_or_else(|| PyValueError::new_err("the stream cut helpers are not built"))?
            .bind(slf.py())
            .getattr("read_watched")?
            .call1((slf, stream))
    }

    /// `_pass(delta)`: what the loop is shown for `delta`.
    fn _pass(&self, py: Python<'_>, delta: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        use crate::compat::convert::ToHost;
        let delta = ProviderDelta::from_host(delta)?;
        let shown = self.watch.with(|w| w.pass(delta));
        let list = PyList::empty(py);
        for item in shown {
            list.append(item.to_host(py)?)?;
        }
        Ok(list.into_any().unbind())
    }

    /// `request(request)`: `request` asking the adapter to close finished
    /// calls once past the room.
    fn request(&self, py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        use crate::compat::convert::ToHost;
        let request = LLMRequest::from_host(request)?;
        let hinted = self.watch.with(|w| w.request(&request));
        hinted.to_host(py)
    }

    /// `finishing(delta)`: whether `delta` is something the stream already
    /// finished, read after the cut.
    fn finishing(&self, delta: &Bound<'_, PyAny>) -> PyResult<bool> {
        let delta = ProviderDelta::from_host(delta)?;
        Ok(self.watch.with(|w| w.finishing(&delta)))
    }

    /// `completed(call)`: count `call`, just completed; `True` when the
    /// stream is cut after it.
    fn completed(&self, call: &Bound<'_, PyAny>) -> PyResult<bool> {
        let call = crate::compat::convert::model_from_host::<ToolCall>(
            call,
            "protocore.contracts.types.ToolCall",
        )?;
        Ok(self.watch.with(|w| w.completed(&call)))
    }

    /// `unread_text()`: the arguments streamed for calls that were held back
    /// and never shown.
    fn unread_text(&self) -> String {
        self.watch.with(|w| w.unread_text())
    }

    /// `cut_event(calls)`: record the cut: a warning in the log and a
    /// `tool_call_stream_cut` event.
    fn cut_event(&self, py: Python<'_>, calls: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let calls = calls
            .try_iter()?
            .map(|call| {
                crate::compat::convert::model_from_host::<ToolCall>(
                    &call?,
                    "protocore.contracts.types.ToolCall",
                )
            })
            .collect::<PyResult<Vec<_>>>()?;
        let event = self.watch.with(|w| w.cut_event(&calls));
        crate::bind::leaves::events::turn_event_to_py(py, event)
    }

    /// The warning of a stream that failed after the cut.
    fn _failed_after_cut(&self, error_type: &str) {
        self.watch.with(|w| w.failed_after_cut(error_type));
    }

    #[getter]
    fn cut(&self) -> bool {
        self.watch.with(|w| w.cut)
    }
}

/// `_charge_cut_stream_usage(engine, result, notice, *, prompt_tokens, unread,
/// kind)`: charge a stream cut before its usage was read.
#[pyfunction]
#[pyo3(signature = (engine, result, notice, *, prompt_tokens, unread, kind))]
fn _charge_cut_stream_usage(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    result: &Bound<'_, PyAny>,
    notice: &Bound<'_, PyAny>,
    prompt_tokens: i64,
    unread: &str,
    kind: &str,
) -> PyResult<()> {
    let native =
        engine_of(engine, "_charge_cut_stream_usage")?.engine("_charge_cut_stream_usage")?;
    let mut held = result
        .cast::<super::PyStreamAttemptResult>()
        .map_err(|_| PyTypeError::new_err("_charge_cut_stream_usage takes a _StreamAttemptResult"))?
        .get()
        .held();
    let usage = notice.getattr("usage")?;
    let recorded = StreamCutNotice {
        usage: if usage.is_none() {
            None
        } else {
            Some(<serde_json::Map<String, serde_json::Value> as FromHost>::from_host(&usage)?)
        },
        estimated: notice.getattr("estimated")?.is_truthy()?,
        finish_reason: notice.getattr("finish_reason")?.extract()?,
    };
    charge_cut_stream_usage(native, &mut held, &recorded, prompt_tokens, unread, kind).map_err(
        |error| match error {
            protocore::runtime::query_engine::TurnError::Port(port) => {
                crate::rt::host_error::port_error_into_py(py, &port)
            }
            other => PyValueError::new_err(other.to_string()),
        },
    )
}

/// `_with_stream_cut(payload, result)`: `payload` marked `stream_cut` when
/// the run stopped reading the message.
#[pyfunction]
fn _with_stream_cut<'py>(
    payload: Bound<'py, PyDict>,
    result: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let held = result
        .cast::<super::PyStreamAttemptResult>()
        .map_err(|_| PyTypeError::new_err("_with_stream_cut takes a _StreamAttemptResult"))?
        .get()
        .held();
    let (cut, reason) = held.with(|r| (r.stream_cut, r.stream_cut_reason.clone()));
    if cut {
        payload.set_item("stream_cut", true)?;
        if let Some(reason) = reason {
            payload.set_item("stream_cut_reason", reason)?;
        }
    }
    Ok(payload)
}

/// `_ReasoningOnlyWatch` (`query.py:6356`): stops reading a message that has
/// only reasoned, up to a share of its output cap.
#[pyclass(
    name = "_ReasoningOnlyWatch",
    module = "protocore.runtime.query",
    frozen
)]
struct PyReasoningOnlyWatch {
    watch: LevelLock<ReasoningOnlyWatch>,
}

fn engine_of<'a>(engine: &'a Bound<'_, PyAny>, name: &str) -> PyResult<&'a QueryEngineCore> {
    let core = engine
        .cast::<QueryEngineCore>()
        .map_err(|_| PyTypeError::new_err(format!("{name} expects the native QueryEngine")))?;
    Ok(core.get())
}

#[pymethods]
impl PyReasoningOnlyWatch {
    #[new]
    fn new(engine: &Bound<'_, PyAny>, limit: i64, max_tokens: i64) -> PyResult<Self> {
        let native = engine_of(engine, "_ReasoningOnlyWatch")?.engine("_ReasoningOnlyWatch")?;
        Ok(Self {
            watch: LevelLock::new(
                Level::Cell,
                ReasoningOnlyWatch::new(native, limit, max_tokens),
            ),
        })
    }

    /// `for_stream(engine, request)`: a watch for the message `request` asks
    /// for, or `None` when it is read to its end.
    #[classmethod]
    fn for_stream(
        _cls: &Bound<'_, pyo3::types::PyType>,
        engine: &Bound<'_, PyAny>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Option<Self>> {
        let native = engine_of(engine, "_ReasoningOnlyWatch.for_stream")?
            .engine("_ReasoningOnlyWatch.for_stream")?;
        let request = LLMRequest::from_host(request)?;
        Ok(
            ReasoningOnlyWatch::for_stream(native, &request).map(|watch| Self {
                watch: LevelLock::new(Level::Cell, watch),
            }),
        )
    }

    /// `stops_at(delta)`: read `delta`; `True` when the stream is to be
    /// stopped before it.
    fn stops_at(&self, delta: &Bound<'_, PyAny>) -> PyResult<bool> {
        let delta = ProviderDelta::from_host(delta)?;
        Ok(self.watch.with(|w| w.stops_at(&delta)))
    }

    /// `log_cut()`: the cut, with what it was made on.
    fn log_cut(&self) {
        self.watch.with(|w| w.log_cut());
    }

    #[getter]
    fn answering(&self) -> bool {
        self.watch.with(|w| w.answering)
    }

    #[getter]
    fn reached(&self) -> bool {
        self.watch.with(|w| w.reached)
    }

    #[getter]
    fn cut(&self) -> bool {
        self.watch.with(|w| w.cut)
    }

    #[getter]
    fn unread(&self) -> String {
        self.watch.with(|w| w.unread.clone())
    }

    #[getter]
    fn _limit(&self) -> i64 {
        self.watch.with(|w| w.limit)
    }
}

/// `_reasoning_cut_change(engine, round_)`: the control change a
/// reasoning-only cut in round `round_` makes, or `None`.
#[pyfunction]
fn _reasoning_cut_change(engine: &Bound<'_, PyAny>, round_: i64) -> PyResult<Option<&'static str>> {
    let native = engine_of(engine, "_reasoning_cut_change")?.engine("_reasoning_cut_change")?;
    Ok(reasoning_cut_change(native, round_))
}

/// `_reasoning_cut_retries(engine)`: whether a reasoning-only cut of the
/// message about to stream would be retried.
#[pyfunction]
fn _reasoning_cut_retries(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = engine_of(engine, "_reasoning_cut_retries")?.engine("_reasoning_cut_retries")?;
    Ok(reasoning_cut_retries(native))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, QUERY)?;
    ns.add_class::<PyReasoningOnlyWatch>()?;
    ns.add_class::<PyStreamCallWatch>()?;
    ns.add_function(wrap_pyfunction!(_stream_call_room, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_charge_cut_stream_usage, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_with_stream_cut, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_reasoning_cut_change, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_reasoning_cut_retries, &ns)?)?;
    ns.add("_REASONING_CUT_EFFORT_LOW", "reasoning_effort=low")?;
    ns.add("_REASONING_CUT_THINKING_OFF", "thinking=off")?;
    let source = std::ffi::CString::new(GLUE).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let module = PyModule::from_code(
        py,
        &source,
        c"<protocore._rs: stream cuts>",
        c"protocore._rs_stream_cuts",
    )?;
    module.delattr("__file__")?;
    let _ = GLUE_MODULE.set(py, module.clone().unbind());
    let functions = module.getattr("build")?.call0()?;
    let (close, adapt): (Bound<'_, PyAny>, Bound<'_, PyAny>) = functions.extract()?;
    namespace::publish(m, QUERY, "_close_provider_streams", close)?;
    namespace::publish(m, QUERY, "_as_provider_deltas", adapt)?;
    Ok(())
}
