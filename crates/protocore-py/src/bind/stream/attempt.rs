// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One streaming attempt as the pin's tests drive it by hand:
//! `_rebuild_context_for_recovery(engine)` (`query.py:6434`), a coroutine
//! whose value is the round's context; `_StreamAttemptResult()`
//! (`query.py:4882`), the accumulator; and `_drive_one_stream(engine,
//! context, result)` (`query.py:4952`), an async generator of the attempt's
//! events that fills the accumulator.
//!
//! The context is the crate's `RoundContext`, held opaque. The accumulator
//! holds the crate's `StreamAttemptResult` in one place: the drive changes it
//! on every delta, under its lock and never across an await, and the
//! attributes read and write the same value, so the host sees the result so
//! far between the attempt's events. A provider failure the crate
//! answers with `AttemptEnd::Raised` is raised from the generator, as the
//! reference's `_drive_one_stream` lets it out.

use std::sync::Arc;

use futures::future::BoxFuture;
use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyList;

use protocore::contracts::types::ToolCall;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::DriveScope;
use protocore::ports::drive::TurnScope;
use protocore::runtime::query::RoundContext;
use protocore::runtime::query::recovery::rebuild_context_for_recovery;
use protocore::runtime::query::stream::{AttemptEnd, StreamAttemptResult, drive_one_stream};
use protocore::runtime::query_engine::{QueryEngine, TurnError};

use crate::bind::leaves::events::turn_event_to_py;
use crate::compat::convert::{FromHost, model_from_host, model_to_host};
use crate::engine::core::QueryEngineCore;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::turn_next::TurnNext;
use crate::rt::turn_stream::TurnStream;
use crate::surface::namespace;
use crate::surface::unbuilt::UnbuiltError;

const QUERY: &str = "protocore.runtime.query";
const TOOL_CALL: &str = "protocore.contracts.types.ToolCall";

/// The async generator over the native stream, as the reference's
/// `_drive_one_stream` is one (an `async for` over it, `aclose()` on it).
const GENERATOR: &str = r#"
def build(open_stream):
    async def _drive_one_stream(
        engine, context, result, *, previous_tool_results_ready_at=None, call_cut=False
    ):
        turn = open_stream(engine, context, result, previous_tool_results_ready_at, call_cut)
        try:
            while True:
                try:
                    event = await turn.next()
                except StopAsyncIteration:
                    return
                yield event
        finally:
            await turn.close()

    _drive_one_stream.__module__ = "protocore.runtime.query"
    _drive_one_stream.__qualname__ = "_drive_one_stream"
    return _drive_one_stream


def build_terminal(open_terminal):
    async def _emit_llm_terminal(engine, exc, *, kind):
        turn = open_terminal(engine, exc, kind)
        try:
            while True:
                try:
                    event = await turn.next()
                except StopAsyncIteration:
                    return
                yield event
        finally:
            await turn.close()

    _emit_llm_terminal.__module__ = "protocore.runtime.query"
    _emit_llm_terminal.__qualname__ = "_emit_llm_terminal"
    return _emit_llm_terminal
"#;

/// A drive's error as the Python exception it raises.
fn failure(error: TurnError) -> TurnFailure {
    match error {
        TurnError::Cancelled => TurnFailure::Cancelled,
        TurnError::Closed => TurnFailure::Closed,
        TurnError::Port(e) => TurnFailure::Port(e),
        TurnError::Unbuilt { area, what } => TurnFailure::Raise(Box::new(move |_py| {
            crate::surface::unbuilt::note_unbuilt_hit();
            UnbuiltError::new_err(format!(
                "{what} is not built yet: its native translation (area {area}) has not \
                 landed in this wheel"
            ))
        })),
        other => {
            let text = other.to_string();
            TurnFailure::Raise(Box::new(move |_py| PyRuntimeError::new_err(text)))
        }
    }
}

fn native_engine(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<QueryEngine> {
    let core = engine.cast::<QueryEngineCore>().map_err(|_| {
        PyTypeError::new_err(format!(
            "{name} expects the native QueryEngine, got {}",
            engine
                .get_type()
                .qualname()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ))
    })?;
    Ok(core.get().engine(name)?.clone())
}

/// The engine's timer for a drive opened outside a turn: the loop's own
/// clock when it keeps virtual time, tokio's otherwise.
fn set_timer(engine: &QueryEngine, drive: &Drive, virtual_loop: bool) {
    if virtual_loop {
        engine.set_timer(Box::new(crate::rt::py_clock::PyLoopTimer::new(
            drive.clone(),
        )));
    } else {
        engine.set_timer(Box::new(protocore::exec::clock::TokioTimer::new()));
    }
}

// ---- the context ------------------------------------------------------------

/// The round's context (`ContextBundle`), the crate's value held opaque.
#[pyclass(name = "ContextBundle", module = "protocore.runtime.context", frozen)]
pub(crate) struct PyRoundContext {
    context: RoundContext,
}

impl PyRoundContext {
    /// The round's context, as a host object or a bundle of the host's:
    /// the one `_rebuild_context_for_recovery` made, else built from the
    /// bundle's fields.
    pub(crate) fn of(engine: &QueryEngine, context: &Bound<'_, PyAny>) -> PyResult<RoundContext> {
        match context.cast::<PyRoundContext>() {
            Ok(built) => Ok(built.get().context.clone()),
            Err(_) => bundle_context(engine, context),
        }
    }
}

#[pymethods]
impl PyRoundContext {
    /// `context.tools`: the definitions the request advertises.
    #[getter]
    fn tools(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items = self
            .context
            .tools
            .iter()
            .map(|tool| model_to_host(py, "protocore.contracts.types.ToolDefinition", tool))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }
}

struct ContextValue(RoundContext);

impl IntoPy for ContextValue {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(Py::new(py, PyRoundContext { context: self.0 })?.into_any())
    }
}

struct Rebuild {
    engine: QueryEngine,
    virtual_loop: bool,
}

impl TurnBody for Rebuild {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        self.virtual_loop = crate::engine::turn::keeps_virtual_time(py)?;
        Ok(())
    }

    fn events(&self) -> EventToPy {
        turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(async move {
            set_timer(&self.engine, &drive, self.virtual_loop);
            let scope: Arc<dyn DriveScope> = drive.clone();
            let mut cx = self.engine.call_cx(scope, drive.id());
            let id = cx.drive();
            let built = TurnScope::run(id, rebuild_context_for_recovery(&self.engine, &mut cx))
                .await
                .map_err(failure)?;
            Ok(Some(Box::new(ContextValue(built)) as Box<dyn IntoPy>))
        })
    }
}

/// `await _rebuild_context_for_recovery(engine)`.
#[pyfunction]
fn _rebuild_context_for_recovery(engine: &Bound<'_, PyAny>) -> PyResult<Py<TurnNext>> {
    let native = native_engine(engine, "_rebuild_context_for_recovery")?;
    host_awaitable(
        engine.py(),
        Box::new(Rebuild {
            engine: native,
            virtual_loop: false,
        }),
    )
}

// ---- the accumulator ----------------------------------------------------------

/// `_StreamAttemptResult()`: the crate's accumulator, in one place.
#[pyclass(
    name = "_StreamAttemptResult",
    module = "protocore.runtime.query",
    frozen
)]
pub(crate) struct PyStreamAttemptResult {
    held: Arc<LevelLock<StreamAttemptResult>>,
}

impl PyStreamAttemptResult {
    /// The accumulator the drive and the attributes share.
    pub(crate) fn held(&self) -> Arc<LevelLock<StreamAttemptResult>> {
        Arc::clone(&self.held)
    }

    fn read<T>(&self, f: impl FnOnce(&StreamAttemptResult) -> T) -> T {
        self.held.with(|r| f(r))
    }
    fn write(&self, f: impl FnOnce(&mut StreamAttemptResult)) {
        self.held.with(f);
    }
}

#[pymethods]
impl PyStreamAttemptResult {
    #[new]
    fn new() -> Self {
        Self {
            held: Arc::new(LevelLock::new(Level::Cell, StreamAttemptResult::default())),
        }
    }

    #[getter]
    fn finish_reason(&self) -> Option<String> {
        self.read(|r| r.finish_reason.clone())
    }

    #[setter]
    fn set_finish_reason(&self, value: Option<String>) {
        self.write(|r| r.finish_reason = value);
    }

    /// `result.tool_calls`: a list of the calls as the facade's models; a
    /// new list on every read, so a change goes through the setter.
    #[getter]
    fn tool_calls(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let calls = self.read(|r| r.tool_calls.clone());
        let items = calls
            .iter()
            .map(|call| model_to_host(py, TOOL_CALL, call))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }

    #[setter]
    fn set_tool_calls(&self, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let calls = value
            .try_iter()?
            .map(|item| model_from_host::<ToolCall>(&item?, TOOL_CALL))
            .collect::<PyResult<Vec<_>>>()?;
        self.write(|r| r.tool_calls = calls);
        Ok(())
    }

    #[getter]
    fn text_buffer(&self) -> String {
        self.read(|r| r.text_buffer.clone())
    }

    #[getter]
    fn reasoning_buffer(&self) -> String {
        self.read(|r| r.reasoning_buffer.clone())
    }

    #[getter]
    fn reasoning_items(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items = self.read(|r| r.reasoning_items.clone());
        let list = PyList::empty(py);
        for item in items {
            list.append(crate::types::pydantic::to_py(py, &item).map_err(|e| {
                PyRuntimeError::new_err(format!("a reasoning item is not JSON: {e}"))
            })?)?;
        }
        Ok(list.into_any().unbind())
    }

    #[getter]
    fn stream_cut(&self) -> bool {
        self.read(|r| r.stream_cut)
    }

    #[setter]
    fn set_stream_cut(&self, value: bool) {
        self.write(|r| r.stream_cut = value);
    }

    #[getter]
    fn stream_cut_reason(&self) -> Option<String> {
        self.read(|r| r.stream_cut_reason.clone())
    }

    #[setter]
    fn set_stream_cut_reason(&self, value: Option<String>) {
        self.write(|r| r.stream_cut_reason = value);
    }

    #[getter]
    fn narration_prefix_chars(&self) -> usize {
        self.read(|r| r.narration_prefix_chars)
    }

    #[setter]
    fn set_narration_prefix_chars(&self, value: usize) {
        self.write(|r| r.narration_prefix_chars = value);
    }

    /// `result.append_text(fragment)`: an empty fragment is nothing.
    fn append_text(&self, fragment: Option<&str>) {
        if let Some(fragment) = fragment.filter(|f| !f.is_empty()) {
            self.write(|r| r.text_buffer.push_str(fragment));
        }
    }

    /// `result.append_reasoning(fragment)`: an empty fragment is nothing.
    fn append_reasoning(&self, fragment: Option<&str>) {
        if let Some(fragment) = fragment.filter(|f| !f.is_empty()) {
            self.write(|r| r.reasoning_buffer.push_str(fragment));
        }
    }

    fn __repr__(&self) -> String {
        self.read(|r| {
            format!(
                "_StreamAttemptResult(finish_reason={:?}, tool_calls={}, text={} chars)",
                r.finish_reason,
                r.tool_calls.len(),
                r.text_buffer.chars().count()
            )
        })
    }
}

// ---- the attempt ----------------------------------------------------------

struct Attempt {
    engine: QueryEngine,
    context: RoundContext,
    result: Arc<LevelLock<StreamAttemptResult>>,
    previous_tool_results_ready_at: Option<f64>,
    call_cut: bool,
    virtual_loop: bool,
}

impl TurnBody for Attempt {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        self.virtual_loop = crate::engine::turn::keeps_virtual_time(py)?;
        Ok(())
    }

    fn events(&self) -> EventToPy {
        turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(async move {
            let this = *self;
            set_timer(&this.engine, &drive, this.virtual_loop);
            let scope: Arc<dyn DriveScope> = drive.clone();
            let mut cx = this.engine.call_cx(scope, drive.id());
            let id = cx.drive();
            // The drive writes into the host's own accumulator on every
            // delta, so the host reads the result so far between events.
            let mut result = this.result.clone();
            let ended = TurnScope::run(
                id,
                drive_one_stream(
                    &this.engine,
                    &mut cx,
                    &this.context,
                    &mut result,
                    this.previous_tool_results_ready_at,
                    this.call_cut,
                ),
            )
            .await;
            match ended {
                Ok(AttemptEnd::Finished) => Ok(None),
                Ok(AttemptEnd::Raised(error)) => Err(TurnFailure::Port(error)),
                Err(error) => Err(failure(error)),
            }
        })
    }
}

/// A `ContextBundle` the host built (`context_manager.build_context(...)`)
/// as the round's context: its messages, tools and system sections, the
/// messages estimated as the turn estimates its history.
fn bundle_context(engine: &QueryEngine, bundle: &Bound<'_, PyAny>) -> PyResult<RoundContext> {
    use protocore::contracts::types::{Message, ToolDefinition};
    use protocore::ports::history::HistorySnapshot;
    let history = bundle
        .getattr("messages")?
        .try_iter()?
        .map(|m| Message::from_host(&m?).map(Arc::new))
        .collect::<PyResult<Vec<_>>>()?;
    let tools = bundle
        .getattr("tools")?
        .try_iter()?
        .map(|t| ToolDefinition::from_host(&t?))
        .collect::<PyResult<Vec<_>>>()?;
    let system_sections = bundle
        .getattr("system_prompt_sections")?
        .try_iter()?
        .map(|s| s?.extract::<String>())
        .collect::<PyResult<Vec<_>>>()?;
    let active_language: String = bundle.getattr("active_language")?.extract()?;
    let max_context: i64 = bundle
        .getattr("budgets")?
        .getattr("max_context")?
        .extract()?;
    let snapshot: HistorySnapshot = history.iter().cloned().collect();
    let estimate = engine.estimate_history(&snapshot);
    Ok(RoundContext {
        history,
        estimate,
        tools: Arc::from(tools),
        max_context,
        system_sections,
        active_language,
        evicted: Vec::new(),
    })
}

/// The native stream `_drive_one_stream` iterates.
#[pyfunction]
fn _open_stream_attempt(
    engine: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
    result: &Bound<'_, PyAny>,
    previous_tool_results_ready_at: Option<f64>,
    call_cut: bool,
) -> PyResult<Py<TurnStream>> {
    let py = engine.py();
    let native = native_engine(engine, "_drive_one_stream")?;
    let context = PyRoundContext::of(&native, context)?;
    let result = result
        .cast::<PyStreamAttemptResult>()
        .map_err(|_| PyTypeError::new_err("_drive_one_stream takes a _StreamAttemptResult"))?
        .get()
        .held
        .clone();
    Py::new(
        py,
        TurnStream::new(Box::new(Attempt {
            engine: native,
            context,
            result,
            previous_tool_results_ready_at,
            call_cut,
            virtual_loop: false,
        })),
    )
}

// ---- the terminal of a provider failure ------------------------------------

struct Terminal {
    engine: QueryEngine,
    exc: protocore::ports::PortError,
    kind: String,
}

impl TurnBody for Terminal {
    fn events(&self) -> EventToPy {
        turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(async move {
            let this = *self;
            let scope: Arc<dyn DriveScope> = drive.clone();
            let cx = this.engine.call_cx(scope, drive.id());
            let mut sink = protocore::runtime::turn_policies::DriveSink::new(&cx);
            protocore::runtime::query::emit_llm_terminal(
                &this.engine,
                &this.exc,
                &this.kind,
                &mut sink,
            )
            .await
            .map_err(|stop| failure(TurnError::from(stop)))?;
            Ok(None)
        })
    }
}

/// The native stream `_emit_llm_terminal(engine, exc, kind=...)` iterates:
/// the run's FAILED terminal for `exc`, its kind decided from the
/// exception's own type.
#[pyfunction]
fn _open_llm_terminal(
    engine: &Bound<'_, PyAny>,
    exc: &Bound<'_, PyAny>,
    kind: String,
) -> PyResult<Py<TurnStream>> {
    let py = engine.py();
    let native = native_engine(engine, "_emit_llm_terminal")?;
    let exc = crate::rt::host_error::port_error_from_py(py, PyErr::from_value(exc.clone()));
    Py::new(
        py,
        TurnStream::new(Box::new(Terminal {
            engine: native,
            exc,
            kind,
        })),
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, QUERY)?;
    ns.add_class::<PyStreamAttemptResult>()?;
    ns.add_class::<PyRoundContext>()?;
    ns.add_function(wrap_pyfunction!(_rebuild_context_for_recovery, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_open_stream_attempt, &ns)?)?;
    let source = std::ffi::CString::new(GENERATOR)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    let module = PyModule::from_code(
        py,
        &source,
        c"<protocore._rs: stream attempt>",
        c"protocore._rs_stream_attempt",
    )?;
    module.delattr("__file__")?;
    let generator = module
        .getattr("build")?
        .call1((ns.getattr("_open_stream_attempt")?,))?;
    namespace::publish(m, QUERY, "_drive_one_stream", generator)?;
    ns.add_function(wrap_pyfunction!(_open_llm_terminal, &ns)?)?;
    let terminal = module
        .getattr("build_terminal")?
        .call1((ns.getattr("_open_llm_terminal")?,))?;
    namespace::publish(m, QUERY, "_emit_llm_terminal", terminal)?;
    Ok(())
}
