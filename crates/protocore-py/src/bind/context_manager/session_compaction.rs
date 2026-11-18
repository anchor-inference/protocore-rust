// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.context.session_compaction`: compacting a session
//! between runs, and the summariser ladder of the in-run tiers.
//!
//! The service is the crate's (`runtime/context/session_compaction`). This
//! binding reads what the host passes on the loop's thread - the history,
//! the summarisers, the settings and prompts, the callbacks - runs the crate's
//! `compact_session` on the drive, and answers with the host's own message
//! objects where the pin does: `SessionCompaction.source`, `carried` and
//! `tail` are the objects of the history the caller passed.
//!
//! The callbacks (`render`, `decorate`, `progress`, `cancel`, `sleep`) are
//! calls into the host: the sync ones through `Drive::inline_blocking`, the
//! async ones through `Drive::inline`, so a cancellation of the drive
//! reaches the host's coroutine.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::llm::{LLMObservabilityContext, LLMRequest, LLMResponse};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::Message;
use protocore::ports::llm::{LlmProvider, Summariser};
use protocore::ports::{CallCx, PortError, PortFuture};
use protocore::runtime::context::session_compaction as core;
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyString, PyTuple};

use super::common::{
    HostHistory, OnRuntime, cx_of, message_of, message_to_py, messages_of, observability_of,
    ports_with,
};
use super::records::{
    MODULE, PyCompactionProgress, PySessionCompaction, PySummaryInput, format_error, prompts_of,
    settings_of,
};
use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::compat::detect;
use crate::rt::drive::{Drive, DriveResult, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::py_clock::PyLoopTimer;
use crate::surface::namespace;
use crate::types::pydantic::json_to_py;
use crate::types::runtime_constants::snapshot_of;

// ---- the pure functions ----------------------------------------------------------------

/// `_clip_middle(text, limit)`.
#[pyfunction]
fn _clip_middle(text: &str, limit: i64) -> String {
    core::clip_middle(text, limit)
}

/// `_summary_text(message)`.
#[pyfunction]
fn _summary_text(message: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::summary_text(&*message_of(message)?))
}

/// `_is_users_turn(message)`.
#[pyfunction]
fn _is_users_turn(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_users_turn(&*message_of(message)?))
}

/// `leading_summaries(history)`.
#[pyfunction]
fn leading_summaries(history: &Bound<'_, PyAny>) -> PyResult<usize> {
    Ok(core::leading_summaries(&messages_of(history)?))
}

/// `render_for_summary(history, *, settings=None)`.
#[pyfunction]
#[pyo3(signature = (history, *, settings=None))]
fn render_for_summary(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    settings: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PySummaryInput>> {
    let settings = match settings {
        Some(s) if s.is_truthy()? => settings_of(s)?,
        _ => core::SessionCompactionSettings::default(),
    };
    let rendered = core::render_for_summary(&messages_of(history)?, &settings);
    PySummaryInput::make(
        py,
        vec![
            PyString::new(py, &rendered.previous).into_any().unbind(),
            PyString::new(py, &rendered.transcript).into_any().unbind(),
        ],
    )
}

/// `split_transcript(text, limit_chars)`.
#[pyfunction]
fn split_transcript(text: &str, limit_chars: i64) -> Vec<String> {
    core::split_transcript(text, limit_chars)
}

/// `_pack(notes, limit)`.
#[pyfunction]
fn _pack(notes: Vec<String>, limit: i64) -> Vec<Vec<String>> {
    core::pack(&notes, limit)
}

/// `_joined(notes)`.
#[pyfunction]
fn _joined(notes: Vec<String>) -> String {
    core::joined(&notes)
}

/// `_with_base(previous, body)`.
#[pyfunction]
fn _with_base(previous: &str, body: &str) -> String {
    core::with_base(previous, body)
}

/// `validate_sections(summary, sections)`.
#[pyfunction]
fn validate_sections(summary: &str, sections: Vec<String>) -> String {
    core::validate_sections(summary, &sections)
}

/// `session_compaction_cut(history, *, keep_recent_messages=0, keep_recent_tokens=0, rc=None)`.
#[pyfunction]
#[pyo3(signature = (history, *, keep_recent_messages=0, keep_recent_tokens=0, rc=None))]
fn session_compaction_cut(
    history: &Bound<'_, PyAny>,
    keep_recent_messages: i64,
    keep_recent_tokens: i64,
    rc: Option<&Bound<'_, PyAny>>,
) -> PyResult<usize> {
    let rc = match rc {
        Some(rc) if !rc.is_none() => Some(snapshot_of(rc)?),
        _ => None,
    };
    Ok(core::session_compaction_cut(
        &messages_of(history)?,
        keep_recent_messages,
        keep_recent_tokens,
        rc.as_deref(),
    ))
}

/// `_operator_passages(history, keep)`.
#[pyfunction]
fn _operator_passages(history: &Bound<'_, PyAny>, keep: i64) -> PyResult<Vec<String>> {
    Ok(core::operator_passages(&messages_of(history)?, keep))
}

// ---- compact_session ----------------------------------------------------------------------

/// What `compact_session` reads of the host, on the loop's thread.
struct Read {
    history: Arc<HostHistory>,
    summarisers: Vec<Summariser>,
    prompts: Option<core::SummaryPrompts>,
    settings: Option<core::SessionCompactionSettings>,
    observability: Option<LLMObservabilityContext>,
    rc: Option<Arc<LoopConstants>>,
    instructions: String,
    language: String,
    reason: String,
    window: i64,
    keep_recent_messages: i64,
    keep_recent_tokens: i64,
    render: Option<Arc<Py<PyAny>>>,
    decorate: Option<Arc<Py<PyAny>>>,
    progress: Option<Arc<Py<PyAny>>>,
    cancel: Option<Arc<Py<PyAny>>>,
    sleep: Option<Arc<Py<PyAny>>>,
    ports: protocore::ports::Ports,
}

/// The call as the host made it.
struct CompactCall {
    history: Py<PyAny>,
    summarisers: Py<PyAny>,
    args: Py<PyDict>,
    read: Option<Read>,
}

fn opt<'py>(args: &Bound<'py, PyDict>, name: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    Ok(args.get_item(name)?.filter(|v| !v.is_none()))
}

fn held(args: &Bound<'_, PyDict>, name: &str) -> PyResult<Option<Arc<Py<PyAny>>>> {
    Ok(opt(args, name)?.map(|v| Arc::new(v.unbind())))
}

fn none_ports(py: Python<'_>) -> protocore::ports::Ports {
    let none = py.None().into_bound(py);
    ports_with(py, detect::llm_provider(&none), detect::blob_store(&none))
}

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err("a compaction emits no events"))
}

impl TurnBody for CompactCall {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let args = self.args.bind(py);
        let history = HostHistory::read(self.history.bind(py))?;
        let mut summarisers = Vec::new();
        for rung in self.summarisers.bind(py).try_iter()? {
            let rung = rung?;
            summarisers.push(Summariser {
                provider: detect::llm_provider(&rung.getattr("provider")?),
                model: rung.getattr("model")?.extract()?,
                label: rung.getattr("label")?.extract()?,
            });
        }
        if summarisers.is_empty() {
            return Err(PyValueError::new_err(
                "compact_session needs at least one summariser",
            ));
        }
        // `prompts or SummaryPrompts()`, `settings or SessionCompactionSettings()`.
        let truthy = |name: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
            match opt(args, name)? {
                Some(v) if v.is_truthy()? => Ok(Some(v)),
                _ => Ok(None),
            }
        };
        let text = |name: &str, default: &str| -> PyResult<String> {
            match args.get_item(name)? {
                Some(v) => v.extract(),
                None => Ok(default.to_string()),
            }
        };
        let int = |name: &str| -> PyResult<i64> {
            match args.get_item(name)? {
                Some(v) => v.extract(),
                None => Ok(0),
            }
        };
        self.read = Some(Read {
            history: Arc::new(history),
            summarisers,
            prompts: truthy("prompts")?.map(|p| prompts_of(&p)).transpose()?,
            settings: truthy("settings")?.map(|s| settings_of(&s)).transpose()?,
            observability: observability_of(opt(args, "observability")?.as_ref())?,
            rc: opt(args, "rc")?.map(|rc| snapshot_of(&rc)).transpose()?,
            instructions: text("instructions", "")?,
            language: text("language", "the language of the conversation")?,
            reason: text("reason", "session")?,
            window: int("window")?,
            keep_recent_messages: int("keep_recent_messages")?,
            keep_recent_tokens: int("keep_recent_tokens")?,
            render: held(args, "render")?,
            decorate: held(args, "decorate")?,
            progress: held(args, "progress")?,
            cancel: held(args, "cancel")?,
            sleep: held(args, "sleep")?,
            ports: none_ports(py),
        });
        Ok(())
    }

    fn events(&self) -> crate::rt::drive::EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let read = self.read.expect("admitted");
        Box::pin(async move {
            let host = read.history.clone();
            let timer: Arc<dyn protocore::exec::clock::Timer> =
                Arc::new(PyLoopTimer::new(drive.clone()));
            let mut call =
                core::CompactArgs::new(read.summarisers.clone(), timer, Arc::new(OnRuntime));
            call.keep_recent_messages = read.keep_recent_messages;
            call.keep_recent_tokens = read.keep_recent_tokens;
            call.instructions = read.instructions.clone();
            call.language = read.language.clone();
            call.window = read.window;
            call.prompts = read.prompts.clone();
            call.settings = read.settings.clone();
            call.observability = read.observability.clone();
            call.reason = read.reason.clone();
            call.rc = read.rc.clone();
            call.render = read
                .render
                .clone()
                .map(|callable| render_fn(&drive, &host, callable));
            call.decorate = read
                .decorate
                .clone()
                .map(|callable| decorate_fn(&drive, &host, callable));
            call.progress = read
                .progress
                .clone()
                .map(|callable| progress_fn(&drive, callable));
            call.cancel = read.cancel.clone().map(|event| {
                Arc::new(PyCancelFlag {
                    event,
                    drive: drive.clone(),
                }) as Arc<dyn core::CancelFlag>
            });
            call.sleep = read
                .sleep
                .clone()
                .map(|callable| sleep_fn(&drive, callable));
            let cx = cx_of(&drive, read.ports.clone(), "");
            match core::compact_session(&cx, &read.history.messages, call).await {
                Ok(done) => Ok(Some(Box::new(Done {
                    done,
                    history: read.history,
                }) as Box<dyn IntoPy>)),
                Err(error) => Err(failure_of(error)),
            }
        })
    }
}

/// `render(messages)`: the host's function over the prefix's own objects.
fn render_fn(
    drive: &Drive,
    history: &Arc<HostHistory>,
    callable: Arc<Py<PyAny>>,
) -> core::RenderFn {
    let drive = drive.clone();
    let history = history.clone();
    Arc::new(move |_cx: &CallCx, messages: &[Arc<Message>]| {
        let messages = messages.to_vec();
        let history = history.clone();
        let callable = callable.clone();
        drive.inline_blocking(
            move |py| {
                let objects = PyTuple::new(py, history.answer(py, &messages)?)?;
                Ok(callable.bind(py).call1((objects,))?.unbind())
            },
            |py, value| {
                let read = || -> PyResult<core::SummaryInput> {
                    Ok(core::SummaryInput {
                        previous: value.getattr("previous")?.extract()?,
                        transcript: value.getattr("transcript")?.extract()?,
                    })
                };
                read().map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    })
}

/// `decorate(text, messages)`.
fn decorate_fn(
    drive: &Drive,
    history: &Arc<HostHistory>,
    callable: Arc<Py<PyAny>>,
) -> core::DecorateFn {
    let drive = drive.clone();
    let history = history.clone();
    Arc::new(move |_cx: &CallCx, text: &str, messages: &[Arc<Message>]| {
        let messages = messages.to_vec();
        let history = history.clone();
        let callable = callable.clone();
        let text = text.to_string();
        drive.inline_blocking(
            move |py| {
                let objects = PyTuple::new(py, history.answer(py, &messages)?)?;
                Ok(callable.bind(py).call1((text, objects))?.unbind())
            },
            |py, value| {
                value
                    .extract::<String>()
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    })
}

/// `progress(update)`: an async host function.
fn progress_fn(drive: &Drive, callable: Arc<Py<PyAny>>) -> core::ProgressFn {
    let drive = drive.clone();
    Arc::new(move |_cx: &CallCx, update: core::CompactionProgress| {
        let callable = callable.clone();
        let call = drive.inline(
            move |py| {
                let update = PyCompactionProgress::make(
                    py,
                    vec![
                        PyString::new(py, &update.stage).into_any().unbind(),
                        update.parts_total.into_pyobject(py)?.into_any().unbind(),
                        update.parts_done.into_pyobject(py)?.into_any().unbind(),
                        PyString::new(py, &update.summariser).into_any().unbind(),
                    ],
                )?;
                Ok(callable.bind(py).call1((update,))?.unbind())
            },
            |_py, _value| Ok(()),
        );
        let boxed: PortFuture<'static, ()> = Box::pin(call);
        boxed
    })
}

/// `sleep(seconds)`: an async host function.
fn sleep_fn(drive: &Drive, callable: Arc<Py<PyAny>>) -> core::SleepFn {
    let drive = drive.clone();
    Arc::new(move |_cx: &CallCx, seconds: f64| {
        let callable = callable.clone();
        let call = drive.inline(
            move |py| Ok(callable.bind(py).call1((seconds,))?.unbind()),
            |_py, _value| Ok(()),
        );
        let boxed: PortFuture<'static, ()> = Box::pin(call);
        boxed
    })
}

/// `asyncio.Event`.
struct PyCancelFlag {
    event: Arc<Py<PyAny>>,
    drive: Drive,
}

impl core::CancelFlag for PyCancelFlag {
    fn is_set(&self, _cx: &CallCx) -> Result<bool, PortError> {
        let event = self.event.clone();
        self.drive.inline_blocking(
            move |py| Ok(event.bind(py).call_method0("is_set")?.unbind()),
            |py, value| {
                value
                    .is_truthy()
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    }

    fn wait<'a>(&'a self, _cx: &CallCx) -> PortFuture<'a, ()> {
        let event = self.event.clone();
        Box::pin(self.drive.inline(
            move |py| Ok(event.bind(py).call_method0("wait")?.unbind()),
            |_py, _value| Ok(()),
        ))
    }
}

/// What `compact_session` hands back, made Python objects on the loop's
/// thread.
struct Done {
    done: core::SessionCompaction,
    history: Arc<HostHistory>,
}

impl IntoPy for Done {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let Done { done, history } = *self;
        let tuple = |view: &[Arc<Message>]| -> PyResult<Py<PyAny>> {
            Ok(PyTuple::new(py, history.answer(py, view)?)?
                .into_any()
                .unbind())
        };
        let summary = message_to_py(py, &done.summary)?;
        let values = vec![
            summary,
            PyString::new(py, &done.summary_text).into_any().unbind(),
            tuple(&done.source)?,
            tuple(&done.carried)?,
            tuple(&done.tail)?,
            PyString::new(py, &done.summariser).into_any().unbind(),
            PyTuple::new(py, &done.failures)?.into_any().unbind(),
            done.parts.into_pyobject(py)?.into_any().unbind(),
            done.merge_rounds.into_pyobject(py)?.into_any().unbind(),
            PyString::new(py, &done.section_problem).into_any().unbind(),
            PyString::new(py, &done.reason).into_any().unbind(),
        ];
        Ok(PySessionCompaction::make(py, values)?.into_any())
    }
}

/// How a compaction that raised ends the drive: the exception of the pin.
fn failure_of(error: core::SessionCompactionError) -> TurnFailure {
    use core::SessionCompactionError as E;
    match error {
        E::Port(error) => TurnFailure::Port(error),
        E::NothingToCompact(message) => raising("NothingToCompact", message),
        E::Cancelled(message) => raising("SessionCompactionCancelled", message),
        E::Empty(message) => raising("SummaryEmptyError", message),
        E::Failed(failures) => TurnFailure::Raise(Box::new(move |py| {
            match facade_attr(py, MODULE, "SessionCompactionFailed")
                .and_then(|class| class.call1((failures,)))
            {
                Ok(error) => PyErr::from_value(error),
                Err(error) => error,
            }
        })),
        E::Value(message) => TurnFailure::Raise(Box::new(move |_| PyValueError::new_err(message))),
        E::Format(error) => TurnFailure::Raise(Box::new(move |_| format_error(&error))),
    }
}

fn raising(class: &'static str, message: String) -> TurnFailure {
    TurnFailure::Raise(Box::new(move |py| {
        match facade_attr(py, MODULE, class).and_then(|class| class.call1((message,))) {
            Ok(error) => PyErr::from_value(error),
            Err(error) => error,
        }
    }))
}

/// `compact_session(history, *, summarisers, ...)`.
#[pyfunction]
#[pyo3(signature = (*positional, **kwargs))]
fn compact_session(
    py: Python<'_>,
    positional: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    // Bound as the pin's signature binds it, before anything is read.
    crate::types::interpreter::check_call(
        py,
        "compact_session",
        "history, *, summarisers, keep_recent_messages=None, keep_recent_tokens=None, \
         instructions=None, language=None, window=None, prompts=None, settings=None, \
         render=None, decorate=None, observability=None, progress=None, cancel=None, \
         reason=None, rc=None, sleep=None",
        positional,
        kwargs,
    )?;
    let args = match kwargs {
        Some(kwargs) => kwargs.copy()?,
        None => PyDict::new(py),
    };
    let history = match positional.get_item(0) {
        Ok(history) => history.unbind(),
        Err(_) => {
            let history = args
                .get_item("history")?
                .ok_or_else(|| PyTypeError::new_err("compact_session() missing 'history'"))?;
            args.del_item("history")?;
            history.unbind()
        }
    };
    let known = [
        "summarisers",
        "keep_recent_messages",
        "keep_recent_tokens",
        "instructions",
        "language",
        "window",
        "prompts",
        "settings",
        "render",
        "decorate",
        "observability",
        "progress",
        "cancel",
        "reason",
        "rc",
        "sleep",
    ];
    for key in args.keys() {
        let key: String = key.extract()?;
        if !known.contains(&key.as_str()) {
            return Err(crate::types::interpreter::unexpected_keyword(
                py,
                "compact_session",
                std::iter::once("history").chain(known.iter().copied()),
                &key,
            ));
        }
    }
    let Some(summarisers) = args.get_item("summarisers")? else {
        return Err(PyTypeError::new_err(
            "compact_session() missing 1 required keyword-only argument: 'summarisers'",
        ));
    };
    let body = CompactCall {
        history,
        summarisers: summarisers.unbind(),
        args: args.unbind(),
        read: None,
    };
    Ok(host_awaitable(py, Box::new(body))?.into_any())
}

// ---- commit_session_compaction ---------------------------------------------------------------

struct CommitCall {
    engine: Py<PyAny>,
    compaction: Py<PyAny>,
}

impl TurnBody for CommitCall {
    fn events(&self) -> crate::rt::drive::EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let CommitCall { engine, compaction } = *self;
        Box::pin(async move {
            // The check and the call that starts the replacement are one step
            // of the loop; `replace_history` is then awaited in place.
            let call = drive.inline(
                move |py| {
                    let engine = engine.bind(py);
                    let compaction = compaction.bind(py);
                    if !engine.getattr("_current_turn_task")?.is_none() {
                        return Ok(py.None());
                    }
                    let history = engine.getattr("history")?;
                    if !compaction
                        .call_method1("applies_to", (&history,))?
                        .is_truthy()?
                    {
                        return Ok(py.None());
                    }
                    let replaced = compaction.call_method1("apply", (&history,))?;
                    let reason = format!(
                        "session_compaction:{}",
                        compaction.getattr("reason")?.str()?
                    );
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("reason", reason)?;
                    Ok(engine
                        .call_method("replace_history", (replaced,), Some(&kwargs))?
                        .unbind())
                },
                |_py, value| Ok(value.unbind()),
            );
            match call.await {
                Ok(event) => Ok(Some(Box::new(event) as Box<dyn IntoPy>)),
                Err(error) => Err(TurnFailure::Port(error)),
            }
        })
    }
}

/// `commit_session_compaction(engine, compaction)`.
#[pyfunction]
fn commit_session_compaction(
    py: Python<'_>,
    engine: Py<PyAny>,
    compaction: Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    Ok(host_awaitable(py, Box::new(CommitCall { engine, compaction }))?.into_any())
}

// ---- SummariserLadder ----------------------------------------------------------------------------

/// A provider that summarises with the first rung that answers, then with the
/// run's own provider.
#[pyclass(
    name = "SummariserLadder",
    module = "protocore.runtime.context.session_compaction"
)]
pub(crate) struct PySummariserLadder {
    #[pyo3(get, set)]
    rungs: Py<PyAny>,
    #[pyo3(get, set, name = "_fallback")]
    fallback: Py<PyAny>,
    #[pyo3(get, set)]
    per_call_timeout_seconds: Py<PyAny>,
}

crate::gc::gc_class!(PySummariserLadder {
    traverse: [rungs, fallback, per_call_timeout_seconds]
});

#[pymethods]
impl PySummariserLadder {
    #[new]
    #[pyo3(signature = (rungs, *, fallback, per_call_timeout_seconds=None))]
    fn new(
        py: Python<'_>,
        rungs: &Bound<'_, PyAny>,
        fallback: Py<PyAny>,
        per_call_timeout_seconds: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            rungs: py.get_type::<PyTuple>().call1((rungs,))?.unbind(),
            fallback,
            per_call_timeout_seconds: per_call_timeout_seconds.unwrap_or_else(|| py.None()),
        })
    }

    /// The deadline for the whole ladder when each call has `per_call_seconds`.
    fn deadline_for<'py>(
        &self,
        py: Python<'py>,
        per_call_seconds: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        per_call_seconds.mul(self.rungs.bind(py).len()? + 1)
    }

    /// One `complete_text` of the ladder.
    fn complete_text(&self, py: Python<'_>, request: Py<PyAny>) -> PyResult<Py<PyAny>> {
        let body = LadderCall {
            request,
            rungs: self.rungs.clone_ref(py),
            fallback: Arc::new(self.fallback.clone_ref(py)),
            per_call: self.per_call_timeout_seconds.clone_ref(py),
            read: None,
        };
        Ok(host_awaitable(py, Box::new(body))?.into_any())
    }

    fn stream_with_tools<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.fallback
            .bind(py)
            .call0()?
            .call_method1("stream_with_tools", (request,))
    }

    fn complete_structured<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        response_schema: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.fallback
            .bind(py)
            .call0()?
            .call_method1("complete_structured", (request, response_schema))
    }

    #[pyo3(signature = (text, model=None))]
    fn count_tokens<'py>(
        &self,
        py: Python<'py>,
        text: &Bound<'py, PyAny>,
        model: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let none = py.None().into_bound(py);
        self.fallback
            .bind(py)
            .call0()?
            .call_method1("count_tokens", (text, model.unwrap_or(&none)))
    }
}

struct LadderRead {
    request: LLMRequest,
    rungs: Vec<Summariser>,
    per_call: Option<f64>,
    ports: protocore::ports::Ports,
}

struct LadderCall {
    request: Py<PyAny>,
    rungs: Py<PyAny>,
    fallback: Arc<Py<PyAny>>,
    per_call: Py<PyAny>,
    read: Option<LadderRead>,
}

impl TurnBody for LadderCall {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let request: LLMRequest =
            serde_json::from_value(super::common::dump(self.request.bind(py))?)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
        let mut rungs = Vec::new();
        for rung in self.rungs.bind(py).try_iter()? {
            let rung = rung?;
            rungs.push(Summariser {
                provider: detect::llm_provider(&rung.getattr("provider")?),
                model: rung.getattr("model")?.extract()?,
                label: rung.getattr("label")?.extract()?,
            });
        }
        let per_call = self.per_call.bind(py);
        self.read = Some(LadderRead {
            request,
            rungs,
            per_call: if per_call.is_none() {
                None
            } else {
                Some(per_call.extract()?)
            },
            ports: none_ports(py),
        });
        Ok(())
    }

    fn events(&self) -> crate::rt::drive::EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let LadderCall { fallback, read, .. } = *self;
        let read = read.expect("admitted");
        Box::pin(async move {
            let host_fallback = fallback.clone();
            let fallback_drive = drive.clone();
            let fallback: core::Fallback = Arc::new(move |_cx: &CallCx| {
                let current = host_fallback.clone();
                fallback_drive.inline_blocking(
                    move |py| Ok(current.bind(py).call0()?.unbind()),
                    |_py, value| Ok(detect::llm_provider(&value)),
                )
            });
            let ladder = core::SummariserLadder::new(
                read.rungs.clone(),
                fallback,
                read.per_call,
                Arc::new(PyLoopTimer::new(drive.clone())),
            );
            let cx = cx_of(&drive, read.ports.clone(), "");
            match ladder.complete_text(&cx, read.request).await {
                Ok(response) => Ok(Some(Box::new(Response(response)) as Box<dyn IntoPy>)),
                Err(error) => Err(TurnFailure::Port(error)),
            }
        })
    }
}

/// An `LLMResponse` as the facade's model.
struct Response(LLMResponse);

impl IntoPy for Response {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let json = serde_json::to_value(&self.0)
            .map_err(|e| PyTypeError::new_err(format!("LLMResponse does not serialise: {e}")))?;
        Ok(facade_attr(py, "protocore.contracts.llm", "LLMResponse")?
            .call_method1("model_validate", (json_to_py(py, &json)?,))?
            .unbind())
    }
}

// ---- _weak_fallback ------------------------------------------------------------------------------

/// The engine's current provider, without the ladder keeping the engine alive.
#[pyclass(
    name = "current",
    module = "protocore.runtime.context.session_compaction"
)]
struct WeakFallback {
    engine: Py<PyAny>,
}

crate::gc::gc_class!(WeakFallback { traverse: [engine] });

#[pymethods]
impl WeakFallback {
    fn __call__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let live = self.engine.bind(py).call0()?;
        if live.is_none() {
            return Err(PyRuntimeError::new_err(
                "the engine that owned this summariser ladder is gone",
            ));
        }
        live.getattr("llm")
    }
}

/// `_weak_fallback(engine)`.
#[pyfunction]
fn _weak_fallback(py: Python<'_>, engine: &Bound<'_, PyAny>) -> PyResult<WeakFallback> {
    Ok(WeakFallback {
        engine: py
            .import("weakref")?
            .getattr("ref")?
            .call1((engine,))?
            .unbind(),
    })
}

// ---- _guard ------------------------------------------------------------------------------------

/// `await _guard(make, cancel)`: what `make()` starts, unless the event is
/// set first.
struct GuardCall {
    make: Py<PyAny>,
    cancel: Option<Arc<Py<PyAny>>>,
    ports: Option<protocore::ports::Ports>,
}

/// The value the host's call answered, handed back as it is.
struct HostValue(Py<PyAny>);

impl IntoPy for HostValue {
    fn into_py(self: Box<Self>, _py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.0)
    }
}

impl TurnBody for GuardCall {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        self.ports = Some(none_ports(py));
        Ok(())
    }

    fn events(&self) -> crate::rt::drive::EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let GuardCall {
            make,
            cancel,
            ports,
        } = *self;
        Box::pin(async move {
            let cx = cx_of(&drive, ports.expect("admitted"), "");
            let flag: Option<Arc<dyn core::CancelFlag>> = cancel.map(|event| {
                Arc::new(PyCancelFlag {
                    event,
                    drive: drive.clone(),
                }) as Arc<dyn core::CancelFlag>
            });
            let start = drive.clone();
            let value = core::guard_call(&cx, flag, move || {
                // A task of its own beside the event's waiter, as the pin's
                // `ensure_future` makes it.
                Box::pin(start.spawn_host(
                    move |py| Ok(make.bind(py).call0()?.unbind()),
                    |_py, value| Ok(value.unbind()),
                )) as PortFuture<'static, Py<PyAny>>
            })
            .await
            .map_err(failure_of)?;
            Ok(Some(Box::new(HostValue(value)) as Box<dyn IntoPy>))
        })
    }
}

#[pyfunction]
fn _guard(py: Python<'_>, make: Py<PyAny>, cancel: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    let cancel = cancel.filter(|c| !c.bind(py).is_none()).map(Arc::new);
    Ok(host_awaitable(
        py,
        Box::new(GuardCall {
            make,
            cancel,
            ports: None,
        }),
    )?
    .into_any())
}

// ---- _Run --------------------------------------------------------------------------------------

const RUN: &str = "_Run";

fn run_spec() -> &'static crate::types::dataclass::DataclassSpec {
    crate::types::dataclass::spec(MODULE, RUN).expect("the catalog declares _Run")
}

/// `_Run`: one compaction's fixed inputs, shared by every call it makes. A
/// mutable dataclass of the pin: the fields hold the objects assigned to
/// them; the methods are the crate's, over a run built from the fields when
/// the call starts, whose counters are written back to the fields when it
/// ends.
#[pyclass(
    subclass,
    dict,
    name = "_Run",
    module = "protocore.runtime.context.session_compaction"
)]
pub(crate) struct PyRun {
    values: Vec<Py<PyAny>>,
}

crate::gc::gc_class!(PyRun { traverse: [values] });

fn field_index(name: &str) -> Option<usize> {
    run_spec().fields.iter().position(|f| f.name == name)
}

/// What a method reads of the run's fields, on the loop's thread.
struct RunRead {
    settings: core::SessionCompactionSettings,
    prompts: core::SummaryPrompts,
    language: String,
    focus: String,
    observability: Option<LLMObservabilityContext>,
    progress: Option<Arc<Py<PyAny>>>,
    cancel: Option<Arc<Py<PyAny>>>,
    sleep: Arc<Py<PyAny>>,
    counters: core::RunCounters,
    ports: protocore::ports::Ports,
}

fn run_read(slf: &Bound<'_, PyRun>) -> PyResult<RunRead> {
    let py = slf.py();
    let get = |name: &str| slf.as_any().getattr(name);
    let held = |name: &str| -> PyResult<Option<Arc<Py<PyAny>>>> {
        let v = get(name)?;
        Ok((!v.is_none()).then(|| Arc::new(v.unbind())))
    };
    Ok(RunRead {
        settings: super::records::settings_of(&get("settings")?)?,
        prompts: super::records::prompts_of(&get("prompts")?)?,
        language: get("language")?.extract()?,
        focus: get("focus")?.extract()?,
        observability: observability_of(Some(&get("observability")?))?,
        progress: held("progress")?,
        cancel: held("cancel")?,
        sleep: Arc::new(get("sleep")?.unbind()),
        counters: (
            get("parts")?.extract()?,
            get("merge_rounds")?.extract()?,
            get("section_problem")?.extract()?,
            get("done")?.extract()?,
        ),
        ports: none_ports(py),
    })
}

fn host_run(read: &RunRead, drive: &Drive) -> core::HostRun {
    let (parts, merge_rounds, section_problem, done) = read.counters.clone();
    core::HostRun::new(core::RunParts {
        settings: read.settings.clone(),
        prompts: read.prompts.clone(),
        language: read.language.clone(),
        focus: read.focus.clone(),
        observability: read.observability.clone(),
        progress: read.progress.clone().map(|c| progress_fn(drive, c)),
        cancel: read.cancel.clone().map(|event| {
            Arc::new(PyCancelFlag {
                event,
                drive: drive.clone(),
            }) as Arc<dyn core::CancelFlag>
        }),
        sleep: sleep_fn(drive, read.sleep.clone()),
        timer: Arc::new(PyLoopTimer::new(drive.clone())),
        detach: Arc::new(OnRuntime),
        parts,
        merge_rounds,
        section_problem,
        done,
    })
}

/// Write the run's counters back to the object's fields.
fn write_back(py: Python<'_>, slf: &Py<PyRun>, counters: &core::RunCounters) -> PyResult<()> {
    let slf = slf.bind(py).as_any();
    let (parts, merge_rounds, section_problem, done) = counters;
    slf.setattr("parts", parts)?;
    slf.setattr("merge_rounds", merge_rounds)?;
    slf.setattr("section_problem", section_problem.as_str())?;
    slf.setattr("done", done)
}

/// The outcome of a method: the counters written back, then the value or the
/// error.
fn run_outcome<T: Send + 'static>(
    slf: Py<PyRun>,
    run: &core::HostRun,
    outcome: Result<T, core::SessionCompactionError>,
    to_py: impl FnOnce(Python<'_>, T) -> PyResult<Py<PyAny>> + Send + 'static,
) -> DriveResult {
    use crate::bind::context::compaction_private::Answer;
    let counters = run.counters();
    match outcome {
        Ok(value) => Ok(Some(Box::new(Answer(Box::new(move |py| {
            write_back(py, &slf, &counters)?;
            to_py(py, value)
        }))) as Box<dyn IntoPy>)),
        Err(error) => Err(match failure_of(error) {
            TurnFailure::Port(e) => {
                TurnFailure::Raise(Box::new(move |py| match write_back(py, &slf, &counters) {
                    Ok(()) => crate::rt::host_error::port_error_into_py(py, &e),
                    Err(error) => error,
                }))
            }
            TurnFailure::Raise(make) => {
                TurnFailure::Raise(Box::new(move |py| match write_back(py, &slf, &counters) {
                    Ok(()) => make(py),
                    Err(error) => error,
                }))
            }
            other => other,
        }),
    }
}

fn summariser_of(rung: &Bound<'_, PyAny>) -> PyResult<Summariser> {
    Ok(Summariser {
        provider: detect::llm_provider(&rung.getattr("provider")?),
        model: rung.getattr("model")?.extract()?,
        label: rung.getattr("label")?.extract()?,
    })
}

#[pymethods]
impl PyRun {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        Ok(Self {
            values: crate::types::dataclass::bind_init(py, run_spec(), args, kwargs)?,
        })
    }

    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        match field_index(name) {
            Some(index) => Ok(self.values[index].clone_ref(py)),
            None => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                "'_Run' object has no attribute '{name}'"
            ))),
        }
    }

    fn __setattr__(slf: &Bound<'_, Self>, name: &str, value: Bound<'_, PyAny>) -> PyResult<()> {
        match field_index(name) {
            Some(index) => {
                slf.borrow_mut().values[index] = value.unbind();
                Ok(())
            }
            // Any other name goes to the instance's dictionary, as on a
            // dataclass without slots.
            None => slf.as_any().getattr("__dict__")?.set_item(name, value),
        }
    }

    fn __delattr__(slf: &Bound<'_, Self>, name: &str) -> PyResult<()> {
        if field_index(name).is_some() {
            return Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                "cannot delete the field '{name}' of a _Run"
            )));
        }
        slf.as_any()
            .getattr("__dict__")?
            .del_item(name)
            .map_err(|_| {
                pyo3::exceptions::PyAttributeError::new_err(format!(
                    "'_Run' object has no attribute '{name}'"
                ))
            })
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        crate::types::dataclass::repr_of(py, run_spec(), &self.values)
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: pyo3::pyclass::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !matches!(
            op,
            pyo3::pyclass::CompareOp::Eq | pyo3::pyclass::CompareOp::Ne
        ) || !other.get_type().is(slf.get_type())
        {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let mine = crate::types::dataclass::compared(py, run_spec(), &slf.borrow().values)?;
        let theirs = crate::types::dataclass::compared(py, run_spec(), &other.borrow().values)?;
        let equal = mine.eq(theirs)?;
        Ok(
            pyo3::types::PyBool::new(py, equal == matches!(op, pyo3::pyclass::CompareOp::Eq))
                .to_owned()
                .into_any()
                .unbind(),
        )
    }

    #[classattr]
    #[allow(non_upper_case_globals)]
    const __hash__: Option<Py<PyAny>> = None;

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(
            py,
            run_spec()
                .fields
                .iter()
                .filter(|f| f.init && !f.kw_only)
                .map(|f| f.name)
                .collect::<Vec<_>>(),
        )?
        .unbind())
    }

    /// `text(template, **fields)`: `str()` of every field, the language and
    /// the sections beside them.
    #[pyo3(signature = (template, **fields))]
    fn text(
        slf: &Bound<'_, Self>,
        template: &str,
        fields: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let mut given: Vec<(String, String)> = Vec::new();
        if let Some(fields) = fields {
            for (key, value) in fields.iter() {
                given.push((key.extract()?, value.str()?.to_string()));
            }
        }
        let get = |name: &str| slf.as_any().getattr(name);
        let language: String = get("language")?.str()?.to_string();
        let mut values: Vec<(&str, core::FormatValue<'_>)> = given
            .iter()
            .map(|(k, v)| (k.as_str(), core::FormatValue::Str(v.as_str())))
            .collect();
        if !given.iter().any(|(k, _)| k == "language") {
            values.push(("language", core::FormatValue::Str(&language)));
        }
        let rules;
        if !given.iter().any(|(k, _)| k == "sections") {
            rules = get("prompts")?.call_method0("rules")?.extract::<String>()?;
            values.push(("sections", core::FormatValue::Str(&rules)));
        }
        core::format_missing(template, &values).map_err(|e| super::records::format_error(&e))
    }

    /// `await report(update)`.
    fn report(slf: &Bound<'_, Self>, update: Py<PyAny>) -> PyResult<Py<PyAny>> {
        use crate::bind::context::compaction_private::{Answer, awaitable};
        let py = slf.py();
        let progress = slf.as_any().getattr("progress")?;
        let progress = (!progress.is_none()).then(|| progress.unbind());
        awaitable(
            py,
            Box::new(move |_py| Ok((progress, update))),
            Box::new(|(progress, update), drive| {
                Box::pin(async move {
                    if let Some(progress) = progress {
                        drive
                            .inline(
                                move |py| Ok(progress.bind(py).call1((update,))?.unbind()),
                                |_py, _value| Ok(()),
                            )
                            .await
                            .map_err(TurnFailure::Port)?;
                    }
                    Ok(Some(
                        Box::new(Answer(Box::new(|py| Ok(py.None())))) as Box<dyn IntoPy>
                    ))
                })
            }),
        )
    }

    /// `await request(summariser, request)`.
    fn request(
        slf: &Bound<'_, Self>,
        summariser: Py<PyAny>,
        request: Py<PyAny>,
    ) -> PyResult<Py<PyAny>> {
        use crate::bind::context::compaction_private::awaitable;
        let py = slf.py();
        let me: Py<PyRun> = slf.clone().unbind();
        awaitable(
            py,
            Box::new(move |py| {
                let read = run_read(me.bind(py))?;
                let summariser = summariser_of(summariser.bind(py))?;
                let request: LLMRequest =
                    crate::bind::context::models::core_of(request.bind(py), "LLMRequest")?;
                Ok((me, read, summariser, request))
            }),
            Box::new(|(me, read, summariser, request), drive| {
                Box::pin(async move {
                    let run = host_run(&read, &drive);
                    let cx = cx_of(&drive, read.ports.clone(), "");
                    let outcome = run.request(&cx, &summariser, &request).await;
                    run_outcome(me, &run, outcome, |py, response: LLMResponse| {
                        crate::bind::context::models::py_model(
                            py,
                            "protocore.contracts.llm",
                            "LLMResponse",
                            &response,
                        )
                    })
                })
            }),
        )
    }

    /// `await call(summariser, prompt, body, *, words, strict)`.
    #[pyo3(signature = (summariser, prompt, body, *, words, strict))]
    fn call(
        slf: &Bound<'_, Self>,
        summariser: Py<PyAny>,
        prompt: String,
        body: String,
        words: i64,
        strict: bool,
    ) -> PyResult<Py<PyAny>> {
        use crate::bind::context::compaction_private::awaitable;
        let py = slf.py();
        let me: Py<PyRun> = slf.clone().unbind();
        awaitable(
            py,
            Box::new(move |py| {
                let read = run_read(me.bind(py))?;
                let summariser = summariser_of(summariser.bind(py))?;
                Ok((me, read, summariser))
            }),
            Box::new(move |(me, read, summariser), drive| {
                Box::pin(async move {
                    let run = host_run(&read, &drive);
                    let cx = cx_of(&drive, read.ports.clone(), "");
                    let outcome = run
                        .call(&cx, &summariser, &prompt, &body, words, strict)
                        .await;
                    run_outcome(me, &run, outcome, |py, text: String| {
                        Ok(PyString::new(py, &text).into_any().unbind())
                    })
                })
            }),
        )
    }

    /// `await summarise(summariser, rendered, words)`.
    fn summarise(
        slf: &Bound<'_, Self>,
        summariser: Py<PyAny>,
        rendered: Py<PyAny>,
        words: i64,
    ) -> PyResult<Py<PyAny>> {
        use crate::bind::context::compaction_private::awaitable;
        let py = slf.py();
        let me: Py<PyRun> = slf.clone().unbind();
        awaitable(
            py,
            Box::new(move |py| {
                let read = run_read(me.bind(py))?;
                let summariser = summariser_of(summariser.bind(py))?;
                let rendered = rendered.bind(py);
                let input = core::SummaryInput {
                    previous: rendered.getattr("previous")?.extract()?,
                    transcript: rendered.getattr("transcript")?.extract()?,
                };
                Ok((me, read, summariser, input))
            }),
            Box::new(move |(me, read, summariser, input), drive| {
                Box::pin(async move {
                    let run = host_run(&read, &drive);
                    let cx = cx_of(&drive, read.ports.clone(), "");
                    let outcome = run.summarise_input(&cx, &summariser, &input, words).await;
                    run_outcome(me, &run, outcome, |py, text: String| {
                        Ok(PyString::new(py, &text).into_any().unbind())
                    })
                })
            }),
        )
    }
}

// ---- the namespace ----------------------------------------------------------------------------------

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (MODULE,))?
                .unbind(),
        ),
        "_SCAFFOLDING" => {
            let origin = facade_attr(py, "protocore.contracts.types", "MessageOrigin")?;
            let members = ["nudge", "wind_down", "recovery"]
                .iter()
                .map(|m| origin.getattr(*m))
                .collect::<PyResult<Vec<_>>>()?;
            Some(PyFrozenSet::new(py, members)?.into_any().unbind())
        }
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    super::records::register(m)?;
    let ns = namespace::module(m, MODULE)?;
    ns.add_class::<PySummariserLadder>()?;
    ns.add(
        "SESSION_COMPACTION_METADATA_KEY",
        core::SESSION_COMPACTION_METADATA_KEY,
    )?;
    ns.add("CHARS_PER_TOKEN", core::CHARS_PER_TOKEN)?;
    ns.add(
        "DEFAULT_SECTIONS",
        PyTuple::new(py, core::DEFAULT_SECTIONS)?,
    )?;
    ns.add("_DEFAULT_SECTION_RULES", core::DEFAULT_SECTION_RULES)?;
    for function in [
        wrap_pyfunction!(_clip_middle, &ns)?,
        wrap_pyfunction!(_summary_text, &ns)?,
        wrap_pyfunction!(_is_users_turn, &ns)?,
        wrap_pyfunction!(leading_summaries, &ns)?,
        wrap_pyfunction!(render_for_summary, &ns)?,
        wrap_pyfunction!(split_transcript, &ns)?,
        wrap_pyfunction!(_pack, &ns)?,
        wrap_pyfunction!(_joined, &ns)?,
        wrap_pyfunction!(_with_base, &ns)?,
        wrap_pyfunction!(validate_sections, &ns)?,
        wrap_pyfunction!(session_compaction_cut, &ns)?,
        wrap_pyfunction!(_operator_passages, &ns)?,
        wrap_pyfunction!(compact_session, &ns)?,
        wrap_pyfunction!(commit_session_compaction, &ns)?,
        wrap_pyfunction!(_weak_fallback, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    add_function(&ns, MODULE, wrap_pyfunction!(_guard, &ns)?)?;
    ns.add_class::<PyRun>()?;
    publish_lazy(m, MODULE, lazy)
}
