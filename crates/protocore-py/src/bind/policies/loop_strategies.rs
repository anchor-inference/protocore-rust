// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.loop_strategies`: the plan tool's name, schema and
//! definition, the prompted-JSON instruction and the tolerant plan parser.
//!
//! The text, the schema and the parsing are the crate's
//! (`protocore::runtime::loop_strategies`); this side reads the Python
//! arguments and builds the Python objects the reference returns.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::llm::{LLMRequest, ProviderDelta};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, ToolDefinition};
use protocore::ports::PortError;
use protocore::ports::drive::{CallCx, PortStream};
use protocore::runtime::context::manager::ContextBundle;
use protocore::runtime::loop_strategies::{
    self as strategies, DeepStrategy, PlanRequestSpec, PlanUsage, StrategyEngine,
};
use pyo3::exceptions::{PyRecursionError, PyStopAsyncIteration, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use pythonize::{depythonize, pythonize};
use serde_json::{Map, Value};

use crate::bind::leaves::add_function;
use crate::compat::convert::model_to_host;
use crate::rt::host_error::{port_error_from_py, port_error_into_py};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.loop_strategies";

/// `list[str]` of the surface: any `list` of `str`.
fn names_of(surface_names: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    surface_names.extract()
}

/// The OpenAI-style forced `Plan` tool schema.
#[pyfunction]
fn plan_tool_schema<'py>(
    py: Python<'py>,
    surface_names: &Bound<'py, PyAny>,
    include_summary: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let schema = strategies::plan_tool_schema(&names_of(surface_names)?, include_summary);
    Ok(pythonize(py, &schema)?)
}

/// The plan schema as the core `ToolDefinition` an `LLMRequest` carries.
#[pyfunction]
#[pyo3(name = "_plan_tool_definition")]
fn plan_tool_definition(
    py: Python<'_>,
    surface_names: &Bound<'_, PyAny>,
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    let definition: ToolDefinition =
        strategies::plan_tool_definition(&names_of(surface_names)?, include_summary);
    model_to_host(py, "protocore.contracts.types.ToolDefinition", &definition)
}

/// The prompted-JSON plan instruction for the no-forced-tool fallback.
#[pyfunction]
#[pyo3(name = "_plan_fallback_instruction")]
fn plan_fallback_instruction(
    surface_names: &Bound<'_, PyAny>,
    include_summary: bool,
) -> PyResult<String> {
    Ok(strategies::plan_fallback_instruction(
        &names_of(surface_names)?,
        include_summary,
    ))
}

/// The exception a parser error of the crate was, as Python raises it.
fn raised(error: PortError) -> PyErr {
    let raised = error.raised();
    let message = raised.message().to_owned();
    if raised.is_instance("builtins.RecursionError") {
        PyRecursionError::new_err(message)
    } else {
        PyValueError::new_err(message)
    }
}

/// Tolerantly parse a prompted-JSON plan object from model text.
#[pyfunction]
#[pyo3(name = "_parse_plan_text")]
fn parse_plan_text<'py>(py: Python<'py>, text: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    match strategies::parse_plan_text(text).map_err(raised)? {
        None => Ok(None),
        Some(map) => {
            let object = pythonize(py, &map)?;
            Ok(Some(object.cast_into::<PyDict>()?.into_any()))
        }
    }
}

// --- the strategies -----------------------------------------------------------

const MESSAGE: &str = "protocore.contracts.types.Message";

/// The Python `QueryEngine` as a strategy sees it.
///
/// The reads and the history, the plan-reasoning stash and the usage
/// accounting are the engine's own attributes, read and written as the
/// reference does. The primitives that build and stream the plan request are
/// `runtime/query.py`'s; they are not part of this build, and asking for one
/// raises `UnbuiltError` naming it.
struct PyEngine<'py> {
    engine: Py<PyAny>,
    /// The thread of the call from Python the view serves.
    thread: std::thread::ThreadId,
    /// The view lives no longer than the GIL scope of that call.
    _call: std::marker::PhantomData<&'py ()>,
}

fn unbuilt(what: &str) -> PortError {
    crate::surface::unbuilt::port_error(format!(
        "{what} is not built yet: its native translation has not landed in this wheel"
    ))
}

/// Run `f` with the interpreter token of the call from Python this engine
/// view serves. A `PyEngine` is made only from a `Bound<'py>` inside a
/// method Python called (`DeepStrategy._record_plan_usage`,
/// `_reasoning_step_payload`, `_append_plan_turn`, `_plan_turn_reasoning`),
/// lives no longer than `'py` and is used on that call's thread, which
/// holds the GIL for all of `'py`: so the view never enters the
/// interpreter, on a worker of the runtime or anywhere else. Asked on
/// another thread - which nothing does - it refuses rather than take the
/// GIL.
#[allow(clippy::disallowed_methods)]
fn held<R>(thread: std::thread::ThreadId, f: impl for<'p> FnOnce(Python<'p>) -> R) -> R {
    assert!(
        std::thread::current().id() == thread,
        "a host engine's strategy view is used only on the thread of the call that made it"
    );
    // SAFETY: the view was made from a `Bound<'py>` on this thread and
    // lives within `'py` (`PyEngine::_call`), so this thread holds the GIL.
    let py = unsafe { Python::assume_attached() };
    f(py)
}

impl<'py> PyEngine<'py> {
    fn new(engine: &Bound<'py, PyAny>) -> Self {
        Self {
            engine: engine.clone().unbind(),
            thread: std::thread::current().id(),
            _call: std::marker::PhantomData,
        }
    }

    fn with_py<R>(&self, f: impl for<'p> FnOnce(Python<'p>) -> R) -> R {
        held(self.thread, f)
    }

    fn through_host<T>(&self, result: PyResult<T>) -> Result<T, PortError> {
        result.map_err(|err| self.with_py(|py| port_error_from_py(py, err)))
    }

    fn config<'p>(&self, py: Python<'p>) -> PyResult<Bound<'p, PyAny>> {
        self.engine.bind(py).getattr("config")
    }

    fn config_text(&self, name: &str) -> String {
        self.with_py(|py| {
            self.config(py)
                .and_then(|config| config.getattr(name)?.extract())
                .unwrap_or_default()
        })
    }
}

impl StrategyEngine for PyEngine<'_> {
    fn rc(&self) -> Arc<LoopConstants> {
        self.with_py(|py| {
            self.config(py)
                .and_then(|config| snapshot_of(&config.getattr("rc")?))
                .unwrap_or_default()
        })
    }

    fn run_id(&self) -> String {
        self.config_text("run_id")
    }

    fn tenant_id(&self) -> String {
        self.config_text("tenant_id")
    }

    fn turn_id(&self) -> Result<String, PortError> {
        self.with_py(|py| {
            self.through_host(
                self.engine
                    .bind(py)
                    .call_method0("turn_id")
                    .and_then(|id| id.extract()),
            )
        })
    }

    fn new_tool_call_id(&self) -> String {
        self.with_py(|py| {
            self.engine
                .bind(py)
                .call_method0("new_tool_call_id")
                .and_then(|id| id.extract())
                .unwrap_or_default()
        })
    }

    fn append_history(&self, message: Message) -> Result<(), PortError> {
        self.with_py(|py| {
            self.through_host((|| {
                let made = model_to_host(py, MESSAGE, &message)?;
                self.engine
                    .bind(py)
                    .getattr("history")?
                    .call_method1("append", (made,))?;
                Ok(())
            })())
        })
    }

    fn plan_messages(
        &self,
        _cx: &CallCx,
        _context: &ContextBundle,
    ) -> Result<Vec<Message>, PortError> {
        Err(unbuilt("the plan call's outbound messages"))
    }

    fn build_plan_request(&self, _spec: PlanRequestSpec) -> Result<LLMRequest, PortError> {
        Err(unbuilt("build_llm_request for the plan call"))
    }

    fn manifest_request<'a>(
        &'a self,
        _cx: &'a CallCx,
        _request: &'a LLMRequest,
        _call_purpose: &'static str,
    ) -> BoxFuture<'a, Result<(), PortError>> {
        Box::pin(async { Err(unbuilt("_manifest_request")) })
    }

    fn open_plan_stream<'a>(
        &'a self,
        _cx: &'a CallCx,
        _request: LLMRequest,
    ) -> BoxFuture<'a, Result<Box<dyn PortStream<ProviderDelta> + 'a>, PortError>> {
        Box::pin(async { Err(unbuilt("the plan call's stream")) })
    }

    fn charge_plan_usage(&self, usage: PlanUsage) -> Result<(), PortError> {
        self.with_py(|py| {
            self.through_host((|| {
                let engine = self.engine.bind(py);
                if let Ok(core) = engine.cast::<crate::engine::core::QueryEngineCore>() {
                    // The engine's own counters, which the turn reads.
                    core.get()
                        .engine("total_usage")?
                        .with_state_host(|s| {
                            s.total_usage.add(
                                usage.input_tokens,
                                usage.output_tokens,
                                usage.cache_read_tokens,
                                usage.cache_creation_tokens,
                            )
                        })
                        .map_err(|e| pyo3::exceptions::PyOverflowError::new_err(e.to_string()))?;
                } else {
                    let counts = PyDict::new(py);
                    counts.set_item("input_tokens", usage.input_tokens)?;
                    counts.set_item("output_tokens", usage.output_tokens)?;
                    counts.set_item("cache_read_tokens", usage.cache_read_tokens)?;
                    counts.set_item("cache_creation_tokens", usage.cache_creation_tokens)?;
                    engine
                        .getattr("total_usage")?
                        .call_method("add", (), Some(&counts))?;
                }
                let config = engine.getattr("config")?;
                let ledger = engine
                    .getattr("run_state")?
                    .call_method1("ensure_run_work_ledger", (config.getattr("rc")?,))?;
                let charge = PyDict::new(py);
                charge.set_item("input_tokens", usage.input_tokens)?;
                charge.set_item("output_tokens", usage.output_tokens)?;
                ledger.call_method("charge_tokens", (), Some(&charge))?;
                let observer = config.getattr("cache_observer")?;
                if !observer.is_none() {
                    let seen = PyDict::new(py);
                    seen.set_item("tenant_id", config.getattr("tenant_id")?)?;
                    seen.set_item("cache_read_tokens", usage.cache_read_tokens)?;
                    seen.set_item("prompt_tokens", usage.input_tokens)?;
                    seen.set_item("cache_breakpoint_count", 0)?;
                    observer.call_method("record_run_cache_hit_rate", (), Some(&seen))?;
                }
                Ok(())
            })())
        })
    }

    fn stash_plan_reasoning(&self, reasoning: String) {
        self.with_py(|py| {
            let _ = self
                .engine
                .bind(py)
                .setattr(strategies::DEEP_PLAN_REASONING_ATTR, reasoning);
        });
    }

    fn take_plan_reasoning(&self) -> Option<String> {
        self.with_py(|py| {
            let engine = self.engine.bind(py);
            let attr = strategies::DEEP_PLAN_REASONING_ATTR;
            let captured = engine.getattr(attr).ok();
            // Consume and clear, so a later turn cannot inherit it.
            if engine.hasattr(attr).unwrap_or(false) {
                let _ = engine.delattr(attr);
            }
            captured.and_then(|value| value.extract::<String>().ok())
        })
    }
}

fn plan_args_of(raw: &Bound<'_, PyAny>) -> PyResult<Map<String, Value>> {
    Ok(depythonize(raw)?)
}

fn raise(py: Python<'_>, error: PortError) -> PyErr {
    port_error_into_py(py, &error)
}

/// The context a host built (`engine.context_manager.build_context(...)`),
/// read into the crate's bundle field by field.
fn bundle_of(context: &Bound<'_, PyAny>) -> PyResult<ContextBundle> {
    let mut tools = Vec::new();
    for tool in context.getattr("tools")?.try_iter()? {
        tools.push(crate::compat::convert::model_from_host::<ToolDefinition>(
            &tool?,
            "protocore.contracts.types.ToolDefinition",
        )?);
    }
    let budgets = context.getattr("budgets")?;
    let budgets = budgets
        .cast::<crate::bind::rc::budgets::PyTokenBudgets>()?
        .get()
        .budgets()
        .clone();
    Ok(ContextBundle {
        system_prompt_sections: context.getattr("system_prompt_sections")?.extract()?,
        tools,
        messages: crate::bind::context_manager::common::messages_of(&context.getattr("messages")?)?,
        active_language: context.getattr("active_language")?.extract()?,
        budgets,
    })
}

/// `async for event in strategy.prepare_turn(...)`: a real async generator
/// over the native step's stream, closed when the generator is.
pub(super) fn plan_events(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _plan_events(turn):\n    try:\n        while True:\n            try:\n                event = await turn.next()\n            except StopAsyncIteration:\n                return\n            yield event\n    finally:\n        await turn.close()\n";
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, code, &file, c"protocore._rs._plan_events")?;
        Ok(module.getattr("_plan_events")?.unbind())
    })?;
    Ok(made.bind(py))
}

/// The plan step of a host's `DeepStrategy().prepare_turn(engine, context)`.
struct PlanStep {
    engine: protocore::runtime::query_engine::QueryEngine,
    context: ContextBundle,
}

impl crate::rt::drive::TurnBody for PlanStep {
    fn events(&self) -> crate::rt::drive::EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(
        self: Box<Self>,
        drive: crate::rt::drive::Drive,
    ) -> BoxFuture<'static, crate::rt::drive::DriveResult> {
        let PlanStep { engine, context } = *self;
        Box::pin(async move {
            use crate::rt::drive::TurnFailure;
            use protocore::runtime::turn_policies::{DriveSink, PolicyStop};
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = engine.call_cx(scope, drive.id());
            let mut sink = DriveSink::new(&cx);
            match protocore::runtime::query::strategy::deep_prepare_turn(
                &engine, &cx, &context, &mut sink,
            )
            .await
            {
                Ok(()) => Ok(None),
                Err(PolicyStop::Closed) => Err(TurnFailure::Closed),
                Err(PolicyStop::Port(err)) => Err(TurnFailure::Port(err)),
            }
        })
    }
}

/// The plan args the JSON fallback parsed, or `None`.
struct PlanArgs(Option<Map<String, Value>>);

impl crate::rt::drive::IntoPy for PlanArgs {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.0 {
            Some(args) => Ok(pythonize(py, &args)?.unbind()),
            None => Ok(py.None()),
        }
    }
}

/// A host's `await DeepStrategy()._fetch_plan_fallback(...)`.
struct PlanFallback {
    engine: protocore::runtime::query_engine::QueryEngine,
    messages: Vec<Message>,
    surface_names: Vec<String>,
    include_summary: bool,
    max_tokens: i64,
}

impl crate::rt::drive::TurnBody for PlanFallback {
    fn events(&self) -> crate::rt::drive::EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(
        self: Box<Self>,
        drive: crate::rt::drive::Drive,
    ) -> BoxFuture<'static, crate::rt::drive::DriveResult> {
        let this = *self;
        Box::pin(async move {
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = this.engine.call_cx(scope, drive.id());
            match protocore::runtime::query::strategy::deep_fetch_plan_fallback(
                &this.engine,
                &cx,
                this.messages,
                &this.surface_names,
                this.include_summary,
                this.max_tokens,
            )
            .await
            {
                Ok(args) => Ok(Some(
                    Box::new(PlanArgs(args)) as Box<dyn crate::rt::drive::IntoPy>
                )),
                Err(err) => Err(crate::rt::drive::TurnFailure::Port(err)),
            }
        })
    }
}

/// Direct mode: no pre-action step. Its events are an empty async iterator.
#[pyclass(name = "_NoPlanEvents", module = "protocore.runtime.loop_strategies")]
struct NoPlanEvents;

#[pymethods]
impl NoPlanEvents {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__(&self) -> PyResult<Option<Py<PyAny>>> {
        Err(PyStopAsyncIteration::new_err(()))
    }
}

/// Direct mode - no pre-action step.
#[pyclass(
    name = "DirectStrategy",
    module = "protocore.runtime.loop_strategies",
    subclass
)]
struct PyDirectStrategy;

#[pymethods]
impl PyDirectStrategy {
    #[new]
    fn new() -> Self {
        Self
    }

    fn prepare_turn(
        &self,
        py: Python<'_>,
        _engine: &Bound<'_, PyAny>,
        _context: &Bound<'_, PyAny>,
    ) -> PyResult<Py<NoPlanEvents>> {
        Py::new(py, NoPlanEvents)
    }
}

/// The methods of the plan step the reference's `prepare_turn` reaches
/// through `self` (`loop_strategies.py:255-276`, `:410-461`, `:569-609`,
/// `:764`). The crate's step runs its own; a subclass that replaces one would
/// be skipped without a word.
const PLAN_STEPS: [&str; 7] = [
    "_fetch_plan",
    "_fetch_plan_fallback",
    "_record_plan_usage",
    "_validated_plan_args",
    "_reasoning_step_payload",
    "_append_plan_turn",
    "_plan_turn_reasoning",
];

/// Refuse loudly when `strategy` (a subclass's instance, or the instance
/// itself) replaces a step of the plan the crate's `entry` would run in its
/// place. Read once, when the step opens.
fn refuse_replaced_plan_steps(
    strategy: &Bound<'_, PyAny>,
    entry: &str,
    steps: &[&str],
) -> PyResult<()> {
    let py = strategy.py();
    let native = py.get_type::<PyDeepStrategy>();
    let class = strategy.get_type();
    let mut owners: Vec<(Bound<'_, PyAny>, String)> = Vec::new();
    if let Some(own) = strategy.getattr_opt("__dict__")? {
        owners.push((own, "the instance".to_owned()));
    }
    if !class.is(&native) {
        for base in class.mro().iter() {
            if base.is(&native) {
                break;
            }
            let name = base.getattr("__qualname__")?.extract::<String>()?;
            owners.push((base.getattr("__dict__")?, name));
        }
    }
    for (namespace, owner) in owners {
        for &step in steps {
            if namespace.contains(step)? {
                crate::surface::unbuilt::note_unbuilt_hit();
                return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
                    "DeepStrategy.{entry} with {step} replaced (on {owner}) is not built yet: \
                     the native plan step runs its own {step} and would never call the \
                     replacement"
                )));
            }
        }
    }
    Ok(())
}

/// Deep (SGR) mode - one forced plan step, then the shared action loop.
#[pyclass(
    name = "DeepStrategy",
    module = "protocore.runtime.loop_strategies",
    subclass
)]
struct PyDeepStrategy;

#[pymethods]
impl PyDeepStrategy {
    #[new]
    fn new() -> Self {
        Self
    }

    /// Run the plan step: on the wheel's engine, the crate's step over the
    /// engine's own ports (`deep_prepare_turn`), as an async generator of
    /// its events. Another object's plan step goes through the loop's
    /// primitives (`runtime/query.py`), which only the native engine has.
    fn prepare_turn(
        slf: &Bound<'_, Self>,
        engine: &Bound<'_, PyAny>,
        context: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let py = engine.py();
        let Ok(core) = engine.cast::<crate::engine::core::QueryEngineCore>() else {
            return Err(raise(py, unbuilt("DeepStrategy.prepare_turn")));
        };
        refuse_replaced_plan_steps(slf.as_any(), "prepare_turn", &PLAN_STEPS)?;
        let native = core.get().engine("prepare_turn")?.clone();
        let context = bundle_of(context)?;
        let stream = Py::new(
            py,
            crate::rt::turn_stream::TurnStream::new(Box::new(PlanStep {
                engine: native,
                context,
            })),
        )?;
        Ok(plan_events(py)?.call1((stream,))?.unbind())
    }

    /// The pin's takes `(engine, context, surface_names)`; whatever a caller
    /// passes reaches the loud refusal, not a `TypeError` about arity.
    #[pyo3(signature = (*_args, **_kwargs))]
    fn _fetch_plan(
        &self,
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        Err(raise(py, unbuilt("DeepStrategy._fetch_plan")))
    }

    /// `await _fetch_plan_fallback(engine, full_messages, surface_names,
    /// include_summary, *, max_tokens)`: the crate's JSON fallback of the
    /// plan call on the wheel's engine; the plan args or `None`.
    #[pyo3(signature = (engine, full_messages, surface_names, include_summary, *, max_tokens))]
    fn _fetch_plan_fallback(
        slf: &Bound<'_, Self>,
        engine: &Bound<'_, PyAny>,
        full_messages: &Bound<'_, PyAny>,
        surface_names: &Bound<'_, PyAny>,
        include_summary: bool,
        max_tokens: i64,
    ) -> PyResult<Py<PyAny>> {
        let py = engine.py();
        let Ok(core) = engine.cast::<crate::engine::core::QueryEngineCore>() else {
            return Err(raise(py, unbuilt("DeepStrategy._fetch_plan_fallback")));
        };
        // The crate's fallback validates and accounts with its own steps.
        refuse_replaced_plan_steps(
            slf.as_any(),
            "_fetch_plan_fallback",
            &["_record_plan_usage", "_validated_plan_args"],
        )?;
        let native = core.get().engine("_fetch_plan_fallback")?.clone();
        let messages = crate::bind::context_manager::common::messages_of(full_messages)?
            .into_iter()
            .map(|m| (*m).clone())
            .collect();
        Ok(crate::rt::host_awaitable::host_awaitable(
            py,
            Box::new(PlanFallback {
                engine: native,
                messages,
                surface_names: names_of(surface_names)?,
                include_summary,
                max_tokens,
            }),
        )?
        .into_any())
    }

    /// Fold the plan call's usage envelope into `engine.total_usage`.
    #[staticmethod]
    fn _record_plan_usage(engine: &Bound<'_, PyAny>, usage: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = engine.py();
        let usage: Map<String, Value> = depythonize(usage)?;
        let host = PyEngine::new(engine);
        strategies::record_plan_usage(&host, &usage).map_err(|error| raise(py, error))
    }

    /// Validate and canonicalise parsed plan args against the plan schema.
    #[staticmethod]
    fn _validated_plan_args<'py>(
        py: Python<'py>,
        raw_args: &Bound<'py, PyAny>,
        surface_names: &Bound<'py, PyAny>,
        include_summary: bool,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let Ok(raw) = raw_args.cast::<PyDict>() else {
            return Ok(None);
        };
        // Only the four keys the schema names are read; the rest never
        // reaches the answer, whatever it holds.
        let mut read = Map::new();
        for key in ["plan", "next_tool", "task_complete", "reasoning_summary"] {
            if let Some(value) = raw.get_item(key)? {
                match depythonize::<Value>(&value) {
                    Ok(value) => {
                        read.insert(key.to_owned(), value);
                    }
                    // A value JSON cannot hold is none of the types the
                    // schema accepts for that key.
                    Err(_) if key == "reasoning_summary" => {
                        read.insert(key.to_owned(), Value::Bool(false));
                    }
                    Err(_) => return Ok(None),
                }
            }
        }
        let names: Vec<String> = surface_names.extract().or_else(|_| {
            surface_names
                .try_iter()?
                .map(|name| name?.extract::<String>())
                .collect()
        })?;
        match DeepStrategy::validated_plan_args(Some(&read), &names, include_summary) {
            None => Ok(None),
            Some(canonical) => Ok(Some(pythonize(py, &canonical)?)),
        }
    }

    fn _reasoning_step_payload<'py>(
        &self,
        py: Python<'py>,
        engine: &Bound<'py, PyAny>,
        plan_args: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let host = PyEngine::new(engine);
        let payload = DeepStrategy
            .reasoning_step_payload(&host, &plan_args_of(plan_args)?)
            .map_err(|error| raise(py, error))?;
        Ok(pythonize(py, &payload)?)
    }

    /// Append the plan as a paired tool_use and tool_result.
    fn _append_plan_turn(
        &self,
        py: Python<'_>,
        engine: &Bound<'_, PyAny>,
        plan_args: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let host = PyEngine::new(engine);
        DeepStrategy
            .append_plan_turn(&host, &plan_args_of(plan_args)?)
            .map_err(|error| raise(py, error))
    }

    /// The non-empty `reasoning_content` of the planning turn.
    #[staticmethod]
    fn _plan_turn_reasoning(
        engine: &Bound<'_, PyAny>,
        plan_args: &Bound<'_, PyAny>,
    ) -> PyResult<String> {
        let host = PyEngine::new(engine);
        Ok(DeepStrategy::plan_turn_reasoning(
            host.take_plan_reasoning(),
            &plan_args_of(plan_args)?,
        ))
    }
}

/// The loop strategy for `run_mode`: deep for "deep", direct for anything else.
#[pyfunction]
fn select_strategy(py: Python<'_>, run_mode: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let deep = run_mode
        .extract::<String>()
        .is_ok_and(|mode| mode == "deep");
    if deep {
        Ok(Py::new(py, PyDeepStrategy)?.into_any())
    } else {
        Ok(Py::new(py, PyDirectStrategy)?.into_any())
    }
}

/// True iff the adapter classified this error as fallback-worthy.
#[pyfunction]
#[pyo3(name = "_is_fallback_worthy")]
fn is_fallback_worthy(exc: &Bound<'_, PyAny>) -> PyResult<bool> {
    let classified = exc.getattr("classified").ok();
    match classified {
        None => Ok(false),
        Some(verdict) => match verdict.getattr("should_fallback") {
            Ok(flag) => flag.is_truthy(),
            Err(_) => Ok(false),
        },
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("PLAN_TOOL_NAME", strategies::PLAN_TOOL_NAME)?;
    ns.add(
        "PLAN_SUMMARY_MAX_LENGTH",
        strategies::PLAN_SUMMARY_MAX_LENGTH,
    )?;
    ns.add(
        "_DEEP_PLAN_REASONING_ATTR",
        strategies::DEEP_PLAN_REASONING_ATTR,
    )?;
    let formats: Vec<_> = strategies::plan_fallback_response_formats()
        .iter()
        .map(|format| pythonize(ns.py(), format))
        .collect::<Result<_, _>>()?;
    ns.add(
        "_PLAN_FALLBACK_RESPONSE_FORMATS",
        PyTuple::new(ns.py(), formats)?,
    )?;
    ns.add_class::<PyDirectStrategy>()?;
    ns.add_class::<PyDeepStrategy>()?;
    add_function(&ns, MODULE, wrap_pyfunction!(select_strategy, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(is_fallback_worthy, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(plan_tool_schema, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(plan_tool_definition, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(plan_fallback_instruction, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(parse_plan_text, &ns)?)?;
    Ok(())
}
