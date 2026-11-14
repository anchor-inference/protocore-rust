// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.tests_support.adapters.InMemoryLLMProvider` over the crate's
//! provider (`protocore::tests_support::adapters::InMemoryLLMProvider`).
//!
//! The queues and the decisions are the crate's; this file only moves values
//! across. A response or an event crosses as the contract's own model: read
//! off whatever object the host passed (its `model_dump`), handed back as
//! the facade's class (`model_validate`) - the facade's model classes are
//! the types area's. A request a host passes is recorded as the object it
//! is, so `calls` gives back what was sent. The turn reaches the same
//! provider natively through [`PyInMemoryLLMProvider::native`].

use std::collections::VecDeque;
use std::sync::Arc;

use protocore::contracts::llm::{LLMResponse, LLMStreamEvent};
use protocore::contracts::types::StopReason;
use protocore::ports::HostValue;
use protocore::ports::llm::LlmProvider;
use protocore::tests_support::adapters::llm::DEFAULT_TOOL_CALL_ID_PREFIX;
use protocore::tests_support::adapters::{DefaultToolCall, InMemoryLLMProvider, RecordedCall};
use pyo3::exceptions::{PyStopAsyncIteration, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple, PyType};
use serde_json::{Map, Value};

use super::asyncdef::{AsyncMethod, Kind};
use crate::bind::leaves::coro::{NativeCoroutine, Ready};
use crate::compat::native::OverrideWatch;
use crate::types::pydantic::{json_from_py, pydantic_validation_error, read_model, wrap_model};

pub(crate) const MODULE: &str = "protocore.tests_support.adapters";
const LLM_MODULE: &str = "protocore.contracts.llm";

/// A stream event as the facade's `LLMStreamEvent`.
fn event_to_py(py: Python<'_>, event: &LLMStreamEvent) -> PyResult<Py<PyAny>> {
    wrap_model(py, LLM_MODULE, "LLMStreamEvent", event)
}

/// A response as the facade's `LLMResponse`.
fn response_to_py(py: Python<'_>, response: &LLMResponse) -> PyResult<Py<PyAny>> {
    wrap_model(py, LLM_MODULE, "LLMResponse", response)
}

/// A sequence of stream events read off the host's objects.
fn events_from_py(events: &Bound<'_, PyAny>) -> PyResult<Vec<LLMStreamEvent>> {
    events
        .try_iter()?
        .map(|item| read_model(&item?, "LLMStreamEvent"))
        .collect()
}

/// `tool_input or {}` as a JSON object.
fn arguments(value: Option<&Bound<'_, PyAny>>) -> PyResult<Map<String, Value>> {
    let Some(value) = value else {
        return Ok(Map::new());
    };
    if !value.is_truthy()? {
        return Ok(Map::new());
    }
    match json_from_py(value)? {
        Value::Object(map) => Ok(map),
        other => Err(PyTypeError::new_err(format!(
            "tool arguments must be a dict, got {other}"
        ))),
    }
}

/// A `StopReason` member or its value.
fn stop_reason(py: Python<'_>, value: Option<&Bound<'_, PyAny>>) -> PyResult<StopReason> {
    let Some(value) = value else {
        return Ok(StopReason::EndTurn);
    };
    let text = value.str()?.to_string();
    text.parse()
        .map_err(|message: String| pydantic_validation_error(py, "LLMResponse", &message))
}

/// A coroutine that does `work` on its first step and finishes.
pub(crate) fn ready(
    py: Python<'_>,
    qualname: &'static str,
    work: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + Sync + 'static,
) -> PyResult<Py<PyAny>> {
    Ok(NativeCoroutine::new(py, qualname, Ready::new(work))?.into_any())
}

/// The recorded call of a request the host passed.
fn host_call(request: &Bound<'_, PyAny>) -> RecordedCall {
    RecordedCall::Host(HostValue::new(request.clone().unbind()))
}

/// `InMemoryLLMProvider` (`tests_support/adapters.py:130`).
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryLLMProvider",
    subclass,
    dict,
    weakref
)]
pub(crate) struct PyInMemoryLLMProvider {
    pub(crate) core: InMemoryLLMProvider,
    /// Bumped by every attribute set or deleted on the instance (a method a
    /// test replaces): a port made of the object earlier sees it at its
    /// next call.
    pub(crate) watch: Arc<OverrideWatch>,
    /// `self._calls` (`adapters.py:147`): one list for the life of the
    /// provider, so a subclass's `stream_with_tools` that appends to it is
    /// read back by `calls`. The requests the native provider recorded are
    /// appended to it, in order, whenever it is read.
    calls_list: Py<PyList>,
    /// How many of the native calls the list already holds.
    mirrored: std::sync::atomic::AtomicUsize,
}

/// The private attributes the reference's in-memory adapter of `class`
/// sets in its `__init__` (`tests_support/adapters.py`), which the native
/// adapter keeps as its own state instead: reading one is `UnbuiltError`
/// naming it (a test that reaches into the reference's internals, or a
/// subclass that appends to them, cannot be served), any other missing
/// name is the ordinary `AttributeError`.
pub(crate) fn missing_attr(class: &str, private: &[&str], name: &str) -> PyErr {
    if private.contains(&name) {
        crate::surface::unbuilt::UnbuiltError::new_err(format!(
            "protocore.tests_support.adapters.{class}.{name} is not built yet: the native \
             adapter keeps this state of the reference natively and has no Python object for it"
        ))
    } else {
        pyo3::exceptions::PyAttributeError::new_err(format!(
            "'{class}' object has no attribute '{name}'"
        ))
    }
}

/// `InMemoryLLMProvider.__init__` (`adapters.py:142-147`) and
/// `set_default_tool_call` (`:328-332`).
const LLM_PRIVATE: &[&str] = &[
    "_queue",
    "_default_tool_call_stream",
    "_default_tool_name",
    "_default_tool_input",
    "_default_tool_call_id_prefix",
];

/// `object.__setattr__` / `object.__delattr__` (`value` `None`).
pub(crate) fn generic_setattr(
    obj: &Bound<'_, PyAny>,
    name: &Bound<'_, PyAny>,
    value: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let value = value.map_or(std::ptr::null_mut(), Bound::as_ptr);
    // SAFETY: both pointers are live objects (or NULL for a deletion) held
    // by the caller for the duration of the call, with the GIL held.
    let rc = unsafe { pyo3::ffi::PyObject_GenericSetAttr(obj.as_ptr(), name.as_ptr(), value) };
    if rc == 0 {
        Ok(())
    } else {
        Err(PyErr::fetch(obj.py()))
    }
}

impl PyInMemoryLLMProvider {
    /// The provider as the turn's port: the same queues the Python object
    /// reads.
    #[allow(dead_code)]
    pub(crate) fn native(&self) -> Arc<dyn LlmProvider> {
        Arc::new(self.core.clone())
    }
}

#[pymethods]
impl PyInMemoryLLMProvider {
    /// A subclass's `__init__` takes its own arguments and calls
    /// `super().__init__()`; the class itself takes none.
    #[new]
    #[classmethod]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        cls: &Bound<'_, PyType>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = args.len() + kwargs.map_or(0, |k| k.len());
        if given > 0 && cls.is(cls.py().get_type::<Self>()) {
            return Err(PyTypeError::new_err(format!(
                "InMemoryLLMProvider() takes no arguments ({given} given)"
            )));
        }
        Ok(Self {
            core: InMemoryLLMProvider::new(),
            watch: Arc::new(OverrideWatch::default()),
            calls_list: PyList::empty(cls.py()).unbind(),
            mirrored: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn __setattr__(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        generic_setattr(slf.as_any(), name, Some(value))?;
        slf.borrow().watch.touched();
        Ok(())
    }

    fn __delattr__(slf: &Bound<'_, Self>, name: &Bound<'_, PyAny>) -> PyResult<()> {
        generic_setattr(slf.as_any(), name, None)?;
        slf.borrow().watch.touched();
        Ok(())
    }

    /// Called when the ordinary lookup found nothing.
    fn __getattr__(&self, name: &str) -> PyResult<Py<PyAny>> {
        Err(missing_attr("InMemoryLLMProvider", LLM_PRIVATE, name))
    }

    /// `self._calls`: the list itself, with the native calls since the
    /// last read appended.
    #[getter]
    fn _calls<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        use std::sync::atomic::Ordering;
        let list = self.calls_list.bind(py).clone();
        let native = self.core.calls();
        let from = self.mirrored.load(Ordering::Acquire).min(native.len());
        for call in native.into_iter().skip(from) {
            let object = match call {
                RecordedCall::Host(value) => match value.downcast_ref::<Py<PyAny>>() {
                    Some(object) => object.clone_ref(py),
                    None => return Err(PyTypeError::new_err("a recorded call of another host")),
                },
                RecordedCall::Native(request) => {
                    crate::compat::convert::llm_request_to_host(py, request.clone(), &|_, _| {
                        Ok(None)
                    })?
                }
            };
            list.append(object)?;
            self.mirrored.fetch_add(1, Ordering::AcqRel);
        }
        Ok(list)
    }

    /// `self._calls = [...]`: the list from now on; the native calls so far
    /// count as read.
    #[setter(_calls)]
    fn set_calls(&mut self, value: Bound<'_, PyList>) {
        use std::sync::atomic::Ordering;
        self.mirrored
            .store(self.core.calls().len(), Ordering::Release);
        self.calls_list = value.unbind();
    }

    /// Read-only view of all calls received (for assertions):
    /// `tuple(self._calls)`.
    #[getter]
    fn calls<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self._calls(py)?.iter())
    }

    #[pyo3(signature = (*, text = String::new(), stop_reason = None, input_tokens = 0, output_tokens = 0))]
    fn queue_response(
        &self,
        py: Python<'_>,
        text: String,
        stop_reason: Option<Bound<'_, PyAny>>,
        input_tokens: i64,
        output_tokens: i64,
    ) -> PyResult<()> {
        let reason = self::stop_reason(py, stop_reason.as_ref())?;
        self.core
            .queue_response(&text, reason, input_tokens, output_tokens);
        Ok(())
    }

    #[pyo3(signature = (*, tool_call_id, tool_name, tool_input = None, text_prefix = String::new(), usage_input_tokens = 0))]
    fn queue_tool_call_response(
        &self,
        tool_call_id: String,
        tool_name: String,
        tool_input: Option<Bound<'_, PyAny>>,
        text_prefix: String,
        usage_input_tokens: i64,
    ) -> PyResult<()> {
        let args = arguments(tool_input.as_ref())?;
        self.core.queue_tool_call_response(
            &tool_call_id,
            &tool_name,
            Some(&args),
            &text_prefix,
            usage_input_tokens,
        );
        Ok(())
    }

    fn queue_scripted_stream(&self, events: &Bound<'_, PyAny>) -> PyResult<()> {
        self.core.queue_scripted_stream(events_from_py(events)?);
        Ok(())
    }

    #[pyo3(signature = (*, tool_calls, text_prefix = String::new()))]
    fn queue_multi_tool_call_response(
        &self,
        tool_calls: &Bound<'_, PyAny>,
        text_prefix: String,
    ) -> PyResult<()> {
        let mut calls = Vec::new();
        for item in tool_calls.try_iter()? {
            let (id, name, args): (String, String, Bound<'_, PyAny>) = item?.extract()?;
            let args = match json_from_py(&args)? {
                Value::Object(map) => map,
                other => {
                    return Err(PyTypeError::new_err(format!(
                        "tool arguments must be a dict, got {other}"
                    )));
                }
            };
            calls.push((id, name, args));
        }
        self.core
            .queue_multi_tool_call_response(&calls, &text_prefix);
        Ok(())
    }

    #[pyo3(signature = (*, tool_name, tool_input = None, tool_call_id_prefix = DEFAULT_TOOL_CALL_ID_PREFIX.to_owned()))]
    fn set_default_tool_call(
        &self,
        tool_name: String,
        tool_input: Option<Bound<'_, PyAny>>,
        tool_call_id_prefix: String,
    ) -> PyResult<()> {
        self.core.set_default_tool_call(DefaultToolCall {
            tool_name,
            tool_input: arguments(tool_input.as_ref())?,
            tool_call_id_prefix,
        });
        Ok(())
    }

    /// The scripted streams waiting, as a live queue the reference's tests
    /// append to.
    #[getter]
    fn _scripted_streams(&self) -> ScriptedStreams {
        ScriptedStreams {
            core: self.core.clone(),
        }
    }

    #[pyo3(signature = (text, model = None))]
    fn count_tokens(&self, text: &str, model: Option<Bound<'_, PyAny>>) -> i64 {
        let _ = model;
        InMemoryLLMProvider::count_tokens(text)
    }
}

fn provider_of(instance: &Bound<'_, PyAny>) -> PyResult<InMemoryLLMProvider> {
    Ok(instance
        .cast::<PyInMemoryLLMProvider>()?
        .borrow()
        .core
        .clone())
}

fn argument<'py>(arguments: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    arguments
        .get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing argument {name:?}")))
}

/// `async def stream_with_tools(self, request)`: an async generator.
fn stream_with_tools(
    instance: &Bound<'_, PyAny>,
    arguments: &Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    let request = argument(arguments, "request")?;
    let stream = EventStream {
        core: provider_of(instance)?,
        request: Some(request.unbind()),
        events: VecDeque::new(),
        finished: false,
    };
    Ok(Py::new(instance.py(), stream)?.into_any())
}

/// `async def complete_structured(self, request, response_schema)` and
/// `async def complete_text(self, request)`.
fn complete(instance: &Bound<'_, PyAny>, arguments: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let core = provider_of(instance)?;
    let request = argument(arguments, "request")?.unbind();
    let py = instance.py();
    let work = Ready::new(move |py: Python<'_>| {
        let response = core.complete(host_call(request.bind(py)));
        response_to_py(py, &response)
    });
    Ok(NativeCoroutine::new(py, "InMemoryLLMProvider.complete", work)?.into_any())
}

/// The async generator `stream_with_tools` returns.
#[pyclass(module = "protocore._rs", name = "async_generator")]
struct EventStream {
    core: InMemoryLLMProvider,
    request: Option<Py<PyAny>>,
    events: VecDeque<LLMStreamEvent>,
    finished: bool,
}

impl EventStream {
    fn step(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        if self.finished {
            return Ok(None);
        }
        if let Some(request) = self.request.take() {
            self.events = self.core.open_stream(host_call(request.bind(py))).into();
        }
        match self.events.pop_front() {
            Some(event) => event_to_py(py, &event).map(Some),
            None => {
                self.finished = true;
                Ok(None)
            }
        }
    }
}

#[pymethods]
impl EventStream {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ready(
            py,
            "InMemoryLLMProvider.stream_with_tools",
            move |py: Python<'_>| match slf.borrow_mut(py).step(py)? {
                Some(event) => Ok(event),
                None => Err(PyStopAsyncIteration::new_err(())),
            },
        )
    }

    fn aclose(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ready(
            py,
            "InMemoryLLMProvider.stream_with_tools.aclose",
            move |py: Python<'_>| {
                let mut stream = slf.borrow_mut(py);
                stream.finished = true;
                stream.request = None;
                stream.events.clear();
                Ok(py.None())
            },
        )
    }
}

/// `_scripted_streams`: the provider's queue of scripted streams, live.
#[pyclass(module = "protocore._rs", name = "ScriptedStreams")]
struct ScriptedStreams {
    core: InMemoryLLMProvider,
}

fn stream_to_py<'py>(py: Python<'py>, events: &[LLMStreamEvent]) -> PyResult<Bound<'py, PyList>> {
    let items = events
        .iter()
        .map(|event| event_to_py(py, event))
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, items)
}

#[pymethods]
impl ScriptedStreams {
    fn append(&self, events: &Bound<'_, PyAny>) -> PyResult<()> {
        let events = events_from_py(events)?;
        self.core
            .with_scripted_streams(|queue| queue.push_back(events));
        Ok(())
    }

    fn appendleft(&self, events: &Bound<'_, PyAny>) -> PyResult<()> {
        let events = events_from_py(events)?;
        self.core
            .with_scripted_streams(|queue| queue.push_front(events));
        Ok(())
    }

    fn extend(&self, streams: &Bound<'_, PyAny>) -> PyResult<()> {
        let streams = streams
            .try_iter()?
            .map(|item| events_from_py(&item?))
            .collect::<PyResult<Vec<_>>>()?;
        self.core
            .with_scripted_streams(|queue| queue.extend(streams));
        Ok(())
    }

    fn popleft<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        match self.core.with_scripted_streams(VecDeque::pop_front) {
            Some(events) => stream_to_py(py, &events),
            None => Err(pyo3::exceptions::PyIndexError::new_err(
                "pop from an empty deque",
            )),
        }
    }

    fn clear(&self) {
        self.core.with_scripted_streams(VecDeque::clear);
    }

    fn __len__(&self) -> usize {
        self.core.with_scripted_streams(|queue| queue.len())
    }

    fn __bool__(&self) -> bool {
        self.__len__() > 0
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let streams = self
            .core
            .scripted_streams()
            .iter()
            .map(|events| stream_to_py(py, events))
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, streams)?.try_iter().map(Bound::into_any)
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let class = py.get_type::<PyInMemoryLLMProvider>();
    AsyncMethod::install(
        &class,
        "stream_with_tools",
        "self, request",
        Kind::AsyncGenerator,
        stream_with_tools,
    )?;
    AsyncMethod::install(
        &class,
        "complete_structured",
        "self, request, response_schema",
        Kind::Coroutine,
        complete,
    )?;
    AsyncMethod::install(
        &class,
        "complete_text",
        "self, request",
        Kind::Coroutine,
        complete,
    )?;
    crate::surface::namespace::publish(m, MODULE, "InMemoryLLMProvider", class)?;
    Ok(())
}
