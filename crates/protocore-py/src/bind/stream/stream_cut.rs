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

use protocore::contracts::llm::{LLMRequest, ProviderDelta};
use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::query::recovery::reasoning_cut_change;
use protocore::runtime::query::stream::{ReasoningOnlyWatch, reasoning_cut_retries};

use crate::compat::convert::FromHost;
use crate::engine::core::QueryEngineCore;
use crate::surface::namespace;

const QUERY: &str = "protocore.runtime.query";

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
"#;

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
    let functions = module.getattr("build")?.call0()?;
    let (close, adapt): (Bound<'_, PyAny>, Bound<'_, PyAny>) = functions.extract()?;
    namespace::publish(m, QUERY, "_close_provider_streams", close)?;
    namespace::publish(m, QUERY, "_as_provider_deltas", adapt)?;
    Ok(())
}
