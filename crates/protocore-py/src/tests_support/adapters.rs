// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;

use std::sync::Mutex;

use pyo3::exceptions::PyKeyError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyModule, PyTuple};
use serde_json::Value;

use protocore::contracts::agent_dispatch::IAgentDispatch;
use protocore::contracts::blob::IBlobStore;
use protocore::contracts::events::IEventStream;
use protocore::contracts::llm::{ILLMProvider, LLMRequest};
use protocore::contracts::run::IRunStore;
use protocore::contracts::search::ISearchIndex;
use protocore::contracts::session::ISessionStore;
use protocore::contracts::skills::{ISkillStore, SkillIndexEntry};
use protocore::contracts::todo::ITodoStorage;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::types::StopReason;
use protocore::contracts::types::{RunStatus, Todo};
use protocore::tests_support::adapters::{
    BLOB_STREAM_CHUNK_SIZE, InMemoryAgentDispatch, InMemoryBlobStore, InMemoryEventStream,
    InMemoryLLMProvider, InMemoryRunStore, InMemorySearchIndex, InMemorySessionStore,
    InMemorySkillStore, InMemoryTodoStorage,
};

use crate::compat::{load_value, py_to_value, read_model, register_submodule, wrap_model};
use crate::contracts::llm::{request_from_py, request_to_py, response_to_py, stream_event_to_py};
use crate::contracts::tool_registry::policy_from_py;
use crate::contracts::types::wrap_blob_metadata;
use crate::coroutine::{Settled, SettledStream};
use crate::runtime::tool_registry::{Catalogue, Snapshot, selected, string_sequence, tool_name};
use crate::tests_support::tables::{AdapterSequence, AdapterTable, Missing};
use protocore::runtime::tool_dispatch::slice_end;

/// The `(tenant, id)` pair every adapter table is keyed on.
fn table_key(key: &Bound<'_, PyAny>) -> PyResult<(String, String)> {
    key.extract()
}

/// The same pair, as the tuple a caller reads back.
fn table_key_py(py: Python<'_>, key: &(String, String)) -> PyResult<Py<PyAny>> {
    Ok(PyTuple::new(py, [key.0.as_str(), key.1.as_str()])?
        .into_any()
        .unbind())
}

/// A table whose entries are one model each.
///
/// The reference keeps these as plain dictionaries and a test seeds one
/// directly, so what is handed back reads and writes the adapter's own table
/// rather than a copy of it.
macro_rules! model_table {
    (
        $builder:ident, $owner:ty, $entries:ident, $put:ident, $drop:ident,
        $module:expr, $class:expr, $value:ty, $label:expr
    ) => {
        fn $builder(py: Python<'_>, owner: Py<$owner>) -> PyResult<Py<AdapterTable>> {
            let reading = owner.clone_ref(py);
            let writing = owner.clone_ref(py);
            let removing = owner;
            AdapterTable::new(
                py,
                $label,
                Box::new(move |py| {
                    let mut out = Vec::new();
                    for (key, value) in reading.bind(py).get().inner.$entries() {
                        out.push((
                            table_key_py(py, &key)?,
                            wrap_model(py, $module, $class, &value)?,
                        ));
                    }
                    Ok(out)
                }),
                Box::new(move |py, key, value| {
                    let parsed: $value = read_model(value, $class)?;
                    writing.bind(py).get().inner.$put(table_key(key)?, parsed);
                    let _ = py;
                    Ok(())
                }),
                Box::new(move |py, key| Ok(removing.bind(py).get().inner.$drop(&table_key(key)?))),
                None,
            )
        }
    };
}

/// A table whose entries are one list of models each.
///
/// The list handed back writes its whole entry when it changes, so appending
/// to what the table answered is seen by the adapter — which is how the
/// reference's own lists are used. `$defaulted` says whether a key with no
/// entry reads as an empty list, the way the reference's defaulting mapping
/// does, or is an error, the way its plain one does.
macro_rules! sequence_table {
    (
        $builder:ident, $owner:ty, $entries:ident, $put:ident, $drop:ident,
        $module:expr, $class:expr, $value:ty, $label:expr, $defaulted:expr
    ) => {
        fn $builder(py: Python<'_>, owner: Py<$owner>) -> PyResult<Py<AdapterTable>> {
            fn one(
                py: Python<'_>,
                owner: Py<$owner>,
                key: (String, String),
            ) -> PyResult<Py<PyAny>> {
                let reading = owner.clone_ref(py);
                let read_key = key.clone();
                let writing = owner;
                Ok(AdapterSequence::new(
                    py,
                    $label,
                    Box::new(move |py| {
                        let mut out = Vec::new();
                        for (held, values) in reading.bind(py).get().inner.$entries() {
                            if held != read_key {
                                continue;
                            }
                            for value in values {
                                out.push(wrap_model(py, $module, $class, &value)?);
                            }
                        }
                        Ok(out)
                    }),
                    Box::new(move |py, held| {
                        let mut parsed: Vec<$value> = Vec::new();
                        for value in held.iter() {
                            parsed.push(read_model(&value, $class)?);
                        }
                        writing.bind(py).get().inner.$put(key.clone(), parsed);
                        let _ = py;
                        Ok(())
                    }),
                )?
                .into_any())
            }

            let reading = owner.clone_ref(py);
            let writing = owner.clone_ref(py);
            let removing = owner.clone_ref(py);
            let defaulting = owner;
            let missing: Option<Missing> = if $defaulted {
                Some(Box::new(move |py, key| {
                    one(py, defaulting.clone_ref(py), table_key(key)?)
                }))
            } else {
                None
            };
            AdapterTable::new(
                py,
                $label,
                Box::new(move |py| {
                    let mut out = Vec::new();
                    for (key, _) in reading.bind(py).get().inner.$entries() {
                        out.push((
                            table_key_py(py, &key)?,
                            one(py, reading.clone_ref(py), key)?,
                        ));
                    }
                    Ok(out)
                }),
                Box::new(move |py, key, value| {
                    let mut parsed: Vec<$value> = Vec::new();
                    for entry in value.try_iter()? {
                        parsed.push(read_model(&entry?, $class)?);
                    }
                    writing.bind(py).get().inner.$put(table_key(key)?, parsed);
                    let _ = py;
                    Ok(())
                }),
                Box::new(move |py, key| Ok(removing.bind(py).get().inner.$drop(&table_key(key)?))),
                missing,
            )
        }
    };
}

fn stop_reason_from_py(obj: Option<Bound<'_, PyAny>>) -> PyResult<StopReason> {
    let Some(obj) = obj else {
        return Ok(StopReason::EndTurn);
    };
    if obj.is_none() {
        return Ok(StopReason::EndTurn);
    }
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    load_value(Value::String(text))
        .map_err(|e| crate::compat::pydantic_validation_error(obj.py(), "StopReason", &e))
}

/// A blob store that keeps everything in a map, for tests.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemoryBlobStore",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryBlobStore {
    inner: InMemoryBlobStore,
    /// The lock the reference holds around a write.
    ///
    /// Held so a caller that wants two of its own writes to look like one
    /// takes the same lock the store takes.
    lock: Py<PyAny>,
}

/// Run a future that is known not to suspend.
///
/// The in-memory adapters answer without any I/O, so their futures are ready on
/// the first poll and there is nothing for an executor to schedule.
fn settled<F: Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut future = Box::pin(future);
    let waker = Waker::noop().clone();
    let mut context = Context::from_waker(&waker);
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => value,
        Poll::Pending => unreachable!("an in-memory adapter never suspends"),
    }
}

#[pymethods]
impl PyInMemoryBlobStore {
    #[new]
    fn new(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            inner: InMemoryBlobStore::new(),
            lock: py.import("asyncio")?.call_method0("Lock")?.unbind(),
        })
    }

    /// The stored blobs themselves, each a body beside its metadata.
    #[getter]
    #[pyo3(name = "_store")]
    fn store(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        blob_store_table(slf.py(), slf.clone().unbind())
    }

    /// The lock a write is taken under.
    #[getter]
    #[pyo3(name = "_lock")]
    fn lock(&self, py: Python<'_>) -> Py<PyAny> {
        self.lock.clone_ref(py)
    }

    #[pyo3(signature = (tenant_id, content, *, content_type="application/octet-stream".to_string(), metadata=None))]
    fn put(
        &self,
        py: Python<'_>,
        tenant_id: String,
        content: Vec<u8>,
        content_type: String,
        metadata: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<Settled>> {
        let metadata: Option<IndexMap<String, Value>> = match metadata {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => match py_to_value(&obj)? {
                Value::Object(map) => Some(map.into_iter().collect()),
                _ => None,
            },
        };
        let stored = settled(self.inner.put(&tenant_id, content, &content_type, metadata))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, wrap_blob_metadata(py, stored)?)
    }

    fn get(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        match settled(self.inner.get(&tenant_id, &r#ref)) {
            Ok(content) => Settled::value(py, PyBytes::new(py, &content).into_any().unbind()),
            Err(err) => Settled::error(py, blob_not_found(py, &err.0)),
        }
    }

    fn get_stream(
        &self,
        py: Python<'_>,
        tenant_id: String,
        r#ref: String,
    ) -> PyResult<Py<SettledStream>> {
        match self.inner.get_chunks(&tenant_id, &r#ref) {
            Ok(chunks) => SettledStream::new(
                py,
                chunks
                    .into_iter()
                    .map(|chunk| PyBytes::new(py, &chunk).into_any().unbind())
                    .collect(),
            ),
            Err(err) => Err(blob_not_found(py, &err.0)),
        }
    }

    fn head(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        match settled(self.inner.head(&tenant_id, &r#ref)) {
            Ok(md) => Settled::value(py, wrap_blob_metadata(py, md)?),
            Err(err) => Settled::error(py, blob_not_found(py, &err.0)),
        }
    }

    fn exists(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        let found = settled(self.inner.exists(&tenant_id, &r#ref)).unwrap_or(false);
        Settled::value(py, found.into_pyobject(py)?.to_owned().into_any().unbind())
    }

    fn delete(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        let removed = settled(self.inner.delete(&tenant_id, &r#ref)).unwrap_or(false);
        Settled::value(
            py,
            removed.into_pyobject(py)?.to_owned().into_any().unbind(),
        )
    }

    #[pyo3(signature = (tenant_id, prefix, *, limit=1000))]
    fn list_prefix(
        &self,
        py: Python<'_>,
        tenant_id: String,
        prefix: String,
        limit: i64,
    ) -> PyResult<Py<Settled>> {
        let found = settled(self.inner.list_prefix(&tenant_id, &prefix, limit)).unwrap_or_default();
        let items: Vec<Py<PyAny>> = found
            .into_iter()
            .map(|md| wrap_blob_metadata(py, md))
            .collect::<PyResult<_>>()?;
        Settled::value(py, PyList::new(py, items)?.into_any().unbind())
    }

    /// The chunk size a streamed read yields.
    #[classattr]
    fn chunk_size() -> usize {
        BLOB_STREAM_CHUNK_SIZE
    }
}

fn blob_not_found(py: Python<'_>, r#ref: &str) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py
            .import("protocore.contracts.blob")?
            .getattr("BlobNotFoundError")?;
        Ok(PyErr::from_value(cls.call1((r#ref,))?))
    };
    built().unwrap_or_else(|_| PyKeyError::new_err(r#ref.to_string()))
}

/// Scripted provider responses, for tests.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemoryLLMProvider",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryLLMProvider {
    inner: InMemoryLLMProvider,
    /// The request objects the caller handed over, kept as they were.
    ///
    /// A test asserts on the request it built, by identity, so the log has to
    /// hold that object rather than a faithful copy of its fields. It is the
    /// list itself, so a test may clear it between the parts of one run.
    seen: Py<PyList>,
}

impl PyInMemoryLLMProvider {
    /// Keep the caller's own request object in the call log.
    fn record(&self, request: &Bound<'_, PyAny>) {
        let _ = self.seen.bind(request.py()).append(request);
    }
}

/// The queued responses, as the deque a test appends to.
///
/// The reference keeps this as a plain attribute holding a deque, and a test
/// reaches for it by name. Handing back a view rather than a copy is what
/// keeps that working: what is appended here is what the next call answers
/// with.
#[pyclass(
    frozen,
    subclass,
    name = "_QueuedResponses",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyQueuedResponses {
    provider: Py<PyInMemoryLLMProvider>,
}

#[pymethods]
impl PyQueuedResponses {
    /// Enqueue one response, behind whatever is already waiting.
    fn append(&self, py: Python<'_>, response: &Bound<'_, PyAny>) -> PyResult<()> {
        let held = self.provider.bind(py).get();
        let mut queued = held.inner.queued_responses();
        queued.push(read_model(response, "LLMResponse")?);
        held.inner.set_queued_responses(queued);
        Ok(())
    }

    /// Take the response the next call would have been answered with.
    fn popleft(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let held = self.provider.bind(py).get();
        let mut queued = held.inner.queued_responses();
        if queued.is_empty() {
            return Err(pyo3::exceptions::PyIndexError::new_err(
                "pop from an empty deque",
            ));
        }
        let taken = queued.remove(0);
        held.inner.set_queued_responses(queued);
        response_to_py(py, taken)
    }

    fn clear(&self, py: Python<'_>) {
        self.provider
            .bind(py)
            .get()
            .inner
            .set_queued_responses(Vec::new());
    }

    fn __len__(&self, py: Python<'_>) -> usize {
        self.provider.bind(py).get().inner.queued_responses().len()
    }

    fn __bool__(&self, py: Python<'_>) -> bool {
        self.__len__(py) > 0
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyList::empty(py);
        for response in self.provider.bind(py).get().inner.queued_responses() {
            out.append(response_to_py(py, response)?)?;
        }
        Ok(out.into_any().call_method0("__iter__")?.unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        format!("_QueuedResponses({})", self.__len__(py))
    }
}

/// The queue of scripted streams, as the thing a test appends to.
///
/// The reference keeps this as a plain attribute holding a deque, and a test
/// reaches for it by name and appends the stream it built. Handing back a
/// proxy rather than a copy is what keeps that working: an append here lands
/// in the provider that will emit it.
#[pyclass(
    frozen,
    subclass,
    name = "_ScriptedStreams",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyScriptedStreams {
    provider: Py<PyInMemoryLLMProvider>,
}

#[pymethods]
impl PyScriptedStreams {
    /// Enqueue one stream of events to emit verbatim on the next call.
    fn append(&self, py: Python<'_>, stream: Bound<'_, PyAny>) -> PyResult<()> {
        let mut events: Vec<protocore::contracts::llm::LLMStreamEvent> = Vec::new();
        for item in stream.try_iter()? {
            events.push(crate::compat::read_model(&item?, "LLMStreamEvent")?);
        }
        self.provider
            .bind(py)
            .get()
            .inner
            .push_scripted_stream(events);
        Ok(())
    }

    fn __len__(&self, py: Python<'_>) -> usize {
        self.provider.bind(py).get().inner.scripted_stream_count()
    }

    fn __bool__(&self, py: Python<'_>) -> bool {
        self.__len__(py) > 0
    }

    fn clear(&self, py: Python<'_>) {
        self.provider.bind(py).get().inner.clear_scripted_streams();
    }

    fn popleft(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let Some(events) = self.provider.bind(py).get().inner.pop_scripted_stream() else {
            return Err(pyo3::exceptions::PyIndexError::new_err(
                "pop from an empty deque",
            ));
        };
        let out = pyo3::types::PyList::empty(py);
        for event in events {
            out.append(stream_event_to_py(py, event)?)?;
        }
        Ok(out.into_any().unbind())
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = pyo3::types::PyList::empty(py);
        for events in self.provider.bind(py).get().inner.scripted_streams() {
            let stream = pyo3::types::PyList::empty(py);
            for event in events {
                stream.append(stream_event_to_py(py, event)?)?;
            }
            out.append(stream)?;
        }
        Ok(out.into_any().call_method0("__iter__")?.unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        format!("_ScriptedStreams({})", self.__len__(py))
    }
}

#[pymethods]
impl PyInMemoryLLMProvider {
    #[new]
    fn new(py: Python<'_>) -> Self {
        Self {
            inner: InMemoryLLMProvider::new(),
            seen: PyList::empty(py).unbind(),
        }
    }

    /// The queue of scripted responses a test appends to.
    #[getter]
    #[pyo3(name = "_queue")]
    fn queue(slf: Bound<'_, Self>) -> PyResult<Py<PyQueuedResponses>> {
        Py::new(
            slf.py(),
            PyQueuedResponses {
                provider: slf.clone().unbind(),
            },
        )
    }

    /// Every request received, as the list they were recorded into.
    #[getter]
    #[pyo3(name = "_calls")]
    fn recorded(&self, py: Python<'_>) -> Py<PyList> {
        self.seen.clone_ref(py)
    }

    /// The marker that says the endless default tool-use stream is armed.
    ///
    /// The reference keeps a one-event list here rather than the stream
    /// itself, because each call's stream carries its own identifier and is
    /// built when the call arrives; the list is read for whether it is empty
    /// and never for what is in it. Clearing it turns the default off.
    #[getter]
    #[pyo3(name = "_default_tool_call_stream")]
    fn default_tool_call_stream(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let Some(events) = self.inner.default_tool_call_stream() else {
            return Ok(py.None());
        };
        let out = PyList::empty(py);
        for event in events {
            out.append(stream_event_to_py(py, event)?)?;
        }
        Ok(out.into_any().unbind())
    }

    #[setter]
    #[pyo3(name = "_default_tool_call_stream")]
    fn set_default_tool_call_stream(&self, marker: &Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.arm_default_tool_call(marker.is_truthy()?);
        Ok(())
    }

    /// The queue of scripted streams a test appends to.
    #[getter(_scripted_streams)]
    fn scripted_streams_attr(slf: Bound<'_, Self>) -> PyResult<Py<PyScriptedStreams>> {
        Py::new(
            slf.py(),
            PyScriptedStreams {
                provider: slf.clone().unbind(),
            },
        )
    }

    /// A read-only view of every request received, for assertions.
    #[getter]
    fn calls(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(py, self.seen.bind(py).iter())?
            .into_any()
            .unbind())
    }

    /// Enqueue a scripted response.
    #[pyo3(signature = (*, text="".to_string(), stop_reason=None, input_tokens=0, output_tokens=0))]
    fn queue_response(
        &self,
        text: String,
        stop_reason: Option<Bound<'_, PyAny>>,
        input_tokens: i64,
        output_tokens: i64,
    ) -> PyResult<()> {
        let stop_reason = stop_reason_from_py(stop_reason)?;
        self.inner
            .queue_response(&text, stop_reason, input_tokens, output_tokens);
        Ok(())
    }

    /// Enqueue a scripted tool-use stream.
    #[pyo3(signature = (*, tool_call_id, tool_name, tool_input=None, text_prefix="".to_string(), usage_input_tokens=0))]
    fn queue_tool_call_response(
        &self,
        tool_call_id: String,
        tool_name: String,
        tool_input: Option<Bound<'_, PyAny>>,
        text_prefix: String,
        usage_input_tokens: i64,
    ) -> PyResult<()> {
        let tool_input = match tool_input {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(py_to_value(&obj)?),
        };
        self.inner.queue_tool_call_response(
            &tool_call_id,
            &tool_name,
            tool_input,
            &text_prefix,
            usage_input_tokens,
        );
        Ok(())
    }

    /// Configure a default tool-use stream returned without end.
    #[pyo3(signature = (*, tool_name, tool_input=None, tool_call_id_prefix="toolu_loop".to_string()))]
    fn set_default_tool_call(
        &self,
        tool_name: String,
        tool_input: Option<Bound<'_, PyAny>>,
        tool_call_id_prefix: String,
    ) -> PyResult<()> {
        let tool_input = match tool_input {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(py_to_value(&obj)?),
        };
        self.inner
            .set_default_tool_call(&tool_name, tool_input, &tool_call_id_prefix);
        Ok(())
    }

    fn stream_with_tools(
        &self,
        py: Python<'_>,
        request: Bound<'_, PyAny>,
    ) -> PyResult<Py<SettledStream>> {
        self.record(&request);
        let request: LLMRequest = request_from_py(&request)?;
        let events = self.inner.stream_with_tools(request);
        SettledStream::new(
            py,
            events
                .into_iter()
                .map(|event| stream_event_to_py(py, event))
                .collect::<PyResult<_>>()?,
        )
    }

    #[pyo3(signature = (request, response_schema=None))]
    fn complete_structured(
        &self,
        py: Python<'_>,
        request: Bound<'_, PyAny>,
        response_schema: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<Settled>> {
        let _ = response_schema;
        self.record(&request);
        let request: LLMRequest = request_from_py(&request)?;
        let response = settled(self.inner.complete_structured(request, Value::Null))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, response_to_py(py, response)?)
    }

    fn complete_text(&self, py: Python<'_>, request: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        self.record(&request);
        let request: LLMRequest = request_from_py(&request)?;
        let response = settled(self.inner.complete_text(request))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, response_to_py(py, response)?)
    }

    #[pyo3(signature = (text, model=None))]
    fn count_tokens(&self, text: &str, model: Option<&str>) -> i64 {
        self.inner.count_tokens(text, model)
    }
}

/// A hook manager that records every call and can be scripted per event.
///
/// A queued result is consumed by the next invocation of that event, so a test
/// scripts one verdict at a time; anything unscripted allows.
#[pyclass(
    frozen,
    dict,
    subclass,
    name = "InMemoryHookManager",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryHookManager {
    /// The registered specifications, as the mapping the reference keeps.
    specs: Py<PyDict>,
    /// The verdict scripted for the next invocation of each event, likewise.
    next_action: Py<PyDict>,
    invocations: Py<PyList>,
}

/// The wire value of a hook event, however the caller spelled it.
fn hook_event_value(event: &Bound<'_, PyAny>) -> PyResult<String> {
    match event.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(value) => Ok(value),
        Err(_) => event.extract::<String>(),
    }
}

/// The default verdict: allow, with nothing modified.
fn allow_result(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("action", protocore::contracts::hooks::HOOK_ACTION_ALLOW)?;
    Ok(py
        .import("protocore.contracts.hooks")?
        .getattr("HookResult")?
        .call((), Some(&kwargs))?
        .unbind())
}

#[pymethods]
impl PyInMemoryHookManager {
    #[new]
    fn new(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            specs: PyDict::new(py).unbind(),
            next_action: PyDict::new(py).unbind(),
            invocations: PyList::empty(py).unbind(),
        })
    }

    /// Every invocation so far, as `(event, payload, tenant_id)`.
    #[getter]
    fn invocations(&self, py: Python<'_>) -> Py<PyList> {
        self.invocations.clone_ref(py)
    }

    /// The registered specifications themselves, by identifier.
    #[getter]
    #[pyo3(name = "_specs")]
    fn registered(&self, py: Python<'_>) -> Py<PyDict> {
        self.specs.clone_ref(py)
    }

    /// The scripted verdicts themselves, by event.
    #[getter]
    #[pyo3(name = "_next_action")]
    fn scripted(&self, py: Python<'_>) -> Py<PyDict> {
        self.next_action.clone_ref(py)
    }

    /// Script the verdict the next invocation of `event` returns.
    fn queue_action(
        &self,
        py: Python<'_>,
        event: Bound<'_, PyAny>,
        result: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.next_action.bind(py).set_item(event, result)
    }

    fn invoke(
        &self,
        py: Python<'_>,
        event: Bound<'_, PyAny>,
        payload: Bound<'_, PyAny>,
        tenant_id: String,
    ) -> PyResult<Py<Settled>> {
        let record = PyTuple::new(
            py,
            [
                event.clone().unbind(),
                payload.unbind(),
                tenant_id.into_pyobject(py)?.into_any().unbind(),
            ],
        )?;
        self.invocations.bind(py).append(record)?;
        let scripted = self
            .next_action
            .bind(py)
            .call_method1("pop", (event, py.None()))?;
        let result = if scripted.is_none() {
            allow_result(py)?
        } else {
            scripted.unbind()
        };
        Settled::value(py, result)
    }

    fn register(&self, py: Python<'_>, spec: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        let id = spec.getattr("id")?;
        self.specs.bind(py).set_item(id, spec)?;
        Settled::value(py, py.None())
    }

    fn unregister(
        &self,
        py: Python<'_>,
        hook_id: String,
        tenant_id: String,
    ) -> PyResult<Py<Settled>> {
        let specs = self.specs.bind(py);
        let matches = match specs.get_item(&hook_id)? {
            Some(spec) => spec.getattr("tenant_id")?.extract::<String>()? == tenant_id,
            None => false,
        };
        if matches {
            specs.del_item(&hook_id)?;
        }
        Settled::value(py, py.None())
    }

    #[pyo3(signature = (tenant_id, *, event=None))]
    fn list(
        &self,
        py: Python<'_>,
        tenant_id: String,
        event: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<Settled>> {
        let wanted = match event {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(hook_event_value(&obj)?),
        };
        let mut items: Vec<Py<PyAny>> = Vec::new();
        for spec in self.specs.bind(py).values() {
            if spec.getattr("tenant_id")?.extract::<String>()? != tenant_id {
                continue;
            }
            if let Some(wanted) = wanted.as_ref() {
                if &hook_event_value(&spec.getattr("event")?)? != wanted {
                    continue;
                }
            }
            items.push(spec.unbind());
        }
        Settled::value(py, PyList::new(py, items)?.into_any().unbind())
    }
}

/// The in-memory registry a test wires up.
///
/// Its surface computation is deliberately the plain one: the policy-filtered
/// set in registration order, with no retrieval. A test that wants ranking uses
/// the real catalogue.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemoryToolRegistry",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryToolRegistry {
    tools: Catalogue,
}

impl PyInMemoryToolRegistry {
    fn visible(
        &self,
        py: Python<'_>,
        policy: &ToolVisibilityPolicy,
    ) -> PyResult<(Snapshot, Vec<usize>)> {
        let tools = self.tools.snapshot(py)?;
        let selection = (0..tools.len())
            .filter(|index| {
                let name = &tools[*index].0;
                if !policy.visible.is_empty() && !policy.visible.contains(name) {
                    return false;
                }
                !policy.blocked.contains(name)
            })
            .collect();
        Ok((tools, selection))
    }
}

#[pymethods]
impl PyInMemoryToolRegistry {
    #[new]
    fn new(py: Python<'_>) -> Self {
        Self {
            tools: Catalogue::plain(py),
        }
    }

    /// The catalogue itself, name to tool.
    ///
    /// The same mapping this double decides from, so a test that seeds it
    /// directly is seen by the very next lookup.
    #[getter]
    #[pyo3(name = "_tools")]
    fn tools_map(&self, py: Python<'_>) -> Py<PyDict> {
        self.tools.tools(py)
    }

    fn register(&self, py: Python<'_>, tool: Bound<'_, PyAny>) -> PyResult<()> {
        let name = tool_name(&tool)?;
        self.tools.insert(py, &name, tool)
    }

    fn unregister(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        self.tools.remove(py, name)
    }

    fn get(&self, py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
        self.tools.get(py, name)
    }

    fn list_all(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let tools = self.tools.snapshot(py)?;
        let mut selection: Vec<usize> = (0..tools.len()).collect();
        selection.sort_by(|a, b| tools[*a].0.cmp(&tools[*b].0));
        selected(py, &tools, selection)
    }

    fn list_for_tenant(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        policy: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let policy = policy_from_py(&policy)?;
        let (tools, selection) = self.visible(py, &policy)?;
        selected(py, &tools, selection)
    }

    fn filter_by_whitelist(&self, py: Python<'_>, names: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let names = string_sequence(Some(&names))?.unwrap_or_default();
        let tools = self.tools.snapshot(py)?;
        let mut selection: Vec<usize> = names
            .iter()
            .filter_map(|name| tools.iter().position(|(known, _)| known == name))
            .collect();
        selection.sort_by(|a, b| tools[*a].0.cmp(&tools[*b].0));
        selected(py, &tools, selection)
    }

    /// Substring rank over the description; ties break by name.
    #[pyo3(signature = (query, *, top_k, tenant_id="".to_string(), whitelist=None, policy=None))]
    fn search(
        &self,
        py: Python<'_>,
        query: &str,
        top_k: i64,
        tenant_id: String,
        whitelist: Option<Bound<'_, PyAny>>,
        policy: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let whitelist = string_sequence(whitelist.as_ref())?;
        let policy: Option<ToolVisibilityPolicy> = match policy {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(policy_from_py(&obj)?),
        };
        let tools = self.tools.snapshot(py)?;
        let mut pool: Vec<usize> = (0..tools.len()).collect();
        if let Some(whitelist) = whitelist.as_ref() {
            pool.retain(|index| whitelist.iter().any(|allowed| *allowed == tools[*index].0));
        }
        if let Some(policy) = policy.as_ref() {
            pool.retain(|index| {
                protocore::contracts::tool_registry::policy_admits(Some(policy), &tools[*index].0)
            });
        }
        let normalized = query.to_lowercase();
        let normalized = normalized.trim();
        if normalized.is_empty() {
            pool.sort_by(|a, b| tools[*a].0.cmp(&tools[*b].0));
            pool.truncate(slice_end(pool.len(), top_k));
            return selected(py, &tools, pool);
        }
        let mut scored: Vec<(i64, String, usize)> = Vec::with_capacity(pool.len());
        for index in pool {
            let (name, tool) = &tools[index];
            let description = tool
                .bind(py)
                .getattr("definition")?
                .getattr("description")?
                .extract::<String>()
                .unwrap_or_default();
            let hit = i64::from(description.to_lowercase().contains(normalized));
            scored.push((hit, name.clone(), index));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.truncate(slice_end(scored.len(), top_k));
        selected(py, &tools, scored.into_iter().map(|s| s.2).collect())
    }

    #[pyo3(signature = (tenant_id, policy, *, query="".to_string(), top_k=None))]
    fn compute_effective_surface(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        policy: Bound<'_, PyAny>,
        query: String,
        top_k: Option<i64>,
    ) -> PyResult<Py<PyAny>> {
        let _ = (tenant_id, query);
        let policy = policy_from_py(&policy)?;
        let (tools, selection) = self.visible(py, &policy)?;
        let mut definitions: Vec<Py<PyAny>> = Vec::with_capacity(selection.len());
        for index in selection {
            definitions.push(tools[index].1.bind(py).getattr("definition")?.unbind());
        }
        if let Some(top_k) = top_k {
            definitions.truncate(slice_end(definitions.len(), top_k));
        }
        Ok(PyList::new(py, definitions)?.into_any().unbind())
    }
}

// ---------------------------------------------------------------------------
// the stores a test wires around the engine
// ---------------------------------------------------------------------------

const TYPES: &str = "protocore.contracts.types";
const SEARCH: &str = "protocore.contracts.search";
const SKILLS: &str = "protocore.contracts.skills";

fn not_found(py: Python<'_>, module: &str, class_name: &str, detail: &str) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py.import(module)?.getattr(class_name)?;
        Ok(PyErr::from_value(cls.call1((detail,))?))
    };
    built().unwrap_or_else(|_| PyKeyError::new_err(detail.to_string()))
}

/// A substring and field-equality matcher, for tests.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemorySearchIndex",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemorySearchIndex {
    inner: InMemorySearchIndex,
}

#[pymethods]
impl PyInMemorySearchIndex {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemorySearchIndex::new(),
        }
    }

    /// The indexed documents themselves.
    #[getter]
    #[pyo3(name = "_docs")]
    fn docs(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        search_docs_table(slf.py(), slf.clone().unbind())
    }

    fn index(&self, py: Python<'_>, doc: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        settled(self.inner.index(read_model(&doc, "IndexDoc")?))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, py.None())
    }

    #[pyo3(signature = (query, tenant_id, *, filters=None, limit=20))]
    fn search(
        &self,
        py: Python<'_>,
        query: &str,
        tenant_id: &str,
        filters: Option<Bound<'_, PyAny>>,
        limit: i64,
    ) -> PyResult<Py<Settled>> {
        let predicates = match filters {
            Some(obj) if !obj.is_none() => Some(py_to_value(&obj)?),
            _ => None,
        };
        let hits = settled(self.inner.search(query, tenant_id, predicates, limit))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        let items: Vec<Py<PyAny>> = hits
            .iter()
            .map(|hit| wrap_model(py, SEARCH, "Hit", hit))
            .collect::<PyResult<_>>()?;
        Settled::value(py, PyList::new(py, items)?.into_any().unbind())
    }

    fn delete(&self, py: Python<'_>, doc_id: &str, tenant_id: &str) -> PyResult<Py<Settled>> {
        let removed = settled(self.inner.delete(doc_id, tenant_id)).unwrap_or(false);
        Settled::value(
            py,
            removed.into_pyobject(py)?.to_owned().into_any().unbind(),
        )
    }
}

/// A flat account-scoped skill catalogue with a multi-file overlay.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemorySkillStore",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemorySkillStore {
    inner: InMemorySkillStore,
}

fn skill_entries(py: Python<'_>, entries: &[SkillIndexEntry]) -> PyResult<Py<PyAny>> {
    let items: Vec<Py<PyAny>> = entries
        .iter()
        .map(|entry| wrap_model(py, SKILLS, "SkillIndexEntry", entry))
        .collect::<PyResult<_>>()?;
    Ok(PyList::new(py, items)?.into_any().unbind())
}

fn skill_not_found(py: Python<'_>, skill_id: &str) -> PyErr {
    not_found(
        py,
        "protocore.contracts.skills",
        "SkillNotFoundError",
        &format!("skill {skill_id} not found"),
    )
}

#[pymethods]
impl PyInMemorySkillStore {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemorySkillStore::new(),
        }
    }

    /// The skills themselves, each a manifest beside its body.
    #[getter]
    #[pyo3(name = "_store")]
    fn store(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        skill_store_table(slf.py(), slf.clone().unbind())
    }

    /// The bundle files, one table of paths per skill.
    #[getter]
    #[pyo3(name = "_files")]
    fn files(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        skill_files_table(slf.py(), slf.clone().unbind())
    }

    /// Which skills are switched on. A skill with no flag is on.
    #[getter]
    #[pyo3(name = "_enabled")]
    fn enabled(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        skill_enabled_table(slf.py(), slf.clone().unbind())
    }

    fn list(&self, py: Python<'_>, tenant_id: &str) -> PyResult<Py<Settled>> {
        let entries = settled(self.inner.list(tenant_id)).unwrap_or_default();
        Settled::value(py, skill_entries(py, &entries)?)
    }

    fn load(&self, py: Python<'_>, tenant_id: &str, skill_id: &str) -> PyResult<Py<Settled>> {
        match settled(self.inner.load(tenant_id, skill_id)) {
            Ok(bundle) => Settled::value(py, wrap_model(py, SKILLS, "SkillBundle", &bundle)?),
            Err(_) => Settled::error(py, PyKeyError::new_err(skill_id.to_string())),
        }
    }

    fn upsert(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        manifest: Bound<'_, PyAny>,
        body: String,
    ) -> PyResult<Py<Settled>> {
        settled(
            self.inner
                .upsert(tenant_id, read_model(&manifest, "SkillManifest")?, body),
        )
        .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, py.None())
    }

    fn create(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        payload: Bound<'_, PyAny>,
    ) -> PyResult<Py<Settled>> {
        let entry = settled(
            self.inner
                .create(tenant_id, read_model(&payload, "SkillUpsertInput")?),
        )
        .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, wrap_model(py, SKILLS, "SkillIndexEntry", &entry)?)
    }

    fn update(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        skill_id: &str,
        payload: Bound<'_, PyAny>,
    ) -> PyResult<Py<Settled>> {
        match settled(self.inner.update(
            tenant_id,
            skill_id,
            read_model(&payload, "SkillUpsertInput")?,
        )) {
            Ok(entry) => Settled::value(py, wrap_model(py, SKILLS, "SkillIndexEntry", &entry)?),
            Err(_) => Settled::error(py, skill_not_found(py, skill_id)),
        }
    }

    fn delete(&self, py: Python<'_>, tenant_id: &str, skill_id: &str) -> PyResult<Py<Settled>> {
        let _ = settled(self.inner.delete(tenant_id, skill_id));
        Settled::value(py, py.None())
    }

    #[pyo3(signature = (tenant_id, skill_id, *, enabled))]
    fn set_enabled(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        skill_id: &str,
        enabled: bool,
    ) -> PyResult<Py<Settled>> {
        let _ = settled(self.inner.set_enabled(tenant_id, skill_id, enabled));
        Settled::value(py, py.None())
    }

    /// The index entries for the named skills of one scope.
    ///
    /// Matched on the bare name the caller asked for, so a whitelist resolves
    /// however the skill is identified underneath. `enabled_only` is the whole
    /// difference between the two callers: whitelist resolution admits a
    /// switched-off skill, and prompt surfacing does not.
    #[pyo3(name = "_subset_entries", signature = (tenant_id, names, *, enabled_only))]
    fn subset_entries(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        names: Vec<String>,
        enabled_only: bool,
    ) -> PyResult<Py<PyAny>> {
        skill_entries(
            py,
            &self.inner.subset_entries(tenant_id, &names, enabled_only),
        )
    }

    fn list_subset(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        names: Vec<String>,
    ) -> PyResult<Py<Settled>> {
        let entries = settled(self.inner.list_subset(tenant_id, &names)).unwrap_or_default();
        Settled::value(py, skill_entries(py, &entries)?)
    }

    fn list_enabled_subset(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        names: Vec<String>,
    ) -> PyResult<Py<Settled>> {
        let entries =
            settled(self.inner.list_enabled_subset(tenant_id, &names)).unwrap_or_default();
        Settled::value(py, skill_entries(py, &entries)?)
    }

    /// Add one file to the bundle overlay.
    fn put_file(&self, tenant_id: &str, skill_id: &str, path: &str, body: Vec<u8>) {
        self.inner.put_file(tenant_id, skill_id, path, body);
    }

    fn list_files(&self, py: Python<'_>, tenant_id: &str, skill_id: &str) -> PyResult<Py<Settled>> {
        let refs = settled(self.inner.list_files(tenant_id, skill_id)).unwrap_or_default();
        let items: Vec<Py<PyAny>> = refs
            .iter()
            .map(|entry| wrap_model(py, SKILLS, "SkillFileRef", entry))
            .collect::<PyResult<_>>()?;
        Settled::value(py, PyList::new(py, items)?.into_any().unbind())
    }

    fn load_file(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        skill_id: &str,
        path: &str,
    ) -> PyResult<Py<Settled>> {
        match settled(self.inner.load_file(tenant_id, skill_id, path)).unwrap_or(None) {
            Some(body) => Settled::value(py, PyBytes::new(py, &body).into_any().unbind()),
            None => Settled::value(py, py.None()),
        }
    }
}

/// A subagent registry with a scripted dispatch result.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemoryAgentDispatch",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryAgentDispatch {
    inner: InMemoryAgentDispatch,
}

#[pymethods]
impl PyInMemoryAgentDispatch {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemoryAgentDispatch::new(),
        }
    }

    /// The registered definitions themselves.
    #[getter]
    #[pyo3(name = "_defs")]
    fn defs(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        agent_defs_table(slf.py(), slf.clone().unbind())
    }

    /// The result the next dispatch hands back, when one is scripted.
    #[getter]
    #[pyo3(name = "_next_result")]
    fn next_result(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.inner.next_result() {
            Some(result) => wrap_model(py, TYPES, "SubagentResult", &result),
            None => Ok(py.None()),
        }
    }

    #[setter]
    #[pyo3(name = "_next_result")]
    fn set_next_result(&self, result: &Bound<'_, PyAny>) -> PyResult<()> {
        let scripted = if result.is_none() {
            None
        } else {
            Some(read_model(result, "SubagentResult")?)
        };
        self.inner.set_next_result(scripted);
        Ok(())
    }

    fn register(&self, definition: Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.register(read_model(&definition, "SubagentDef")?);
        Ok(())
    }

    /// Script the next dispatch return value.
    fn queue_result(&self, result: Bound<'_, PyAny>) -> PyResult<()> {
        self.inner
            .queue_result(read_model(&result, "SubagentResult")?);
        Ok(())
    }

    fn list_subagents(&self, py: Python<'_>, tenant_id: &str) -> PyResult<Py<Settled>> {
        let defs = settled(self.inner.list_subagents(tenant_id)).unwrap_or_default();
        let items: Vec<Py<PyAny>> = defs
            .iter()
            .map(|definition| wrap_model(py, TYPES, "SubagentDef", definition))
            .collect::<PyResult<_>>()?;
        Settled::value(py, PyList::new(py, items)?.into_any().unbind())
    }

    fn get(&self, py: Python<'_>, tenant_id: &str, subagent_id: &str) -> PyResult<Py<Settled>> {
        match settled(self.inner.get(tenant_id, subagent_id)) {
            Ok(definition) => {
                Settled::value(py, wrap_model(py, TYPES, "SubagentDef", &definition)?)
            }
            Err(err) => Settled::error(
                py,
                not_found(
                    py,
                    "protocore.contracts.agent_dispatch",
                    "SubagentNotFoundError",
                    &err.0,
                ),
            ),
        }
    }

    fn dispatch(&self, py: Python<'_>, task: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        let result = settled(self.inner.dispatch(read_model(&task, "SubagentTask")?))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, wrap_model(py, TYPES, "SubagentResult", &result)?)
    }
}

/// Sessions and their per-session message log.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemorySessionStore",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemorySessionStore {
    inner: InMemorySessionStore,
}

fn session_not_found(py: Python<'_>, session_id: &str) -> PyErr {
    not_found(
        py,
        "protocore.contracts.session",
        "SessionNotFoundError",
        session_id,
    )
}

#[pymethods]
impl PyInMemorySessionStore {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemorySessionStore::new(),
        }
    }

    /// The sessions themselves.
    #[getter]
    #[pyo3(name = "_sessions")]
    fn sessions(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        sessions_table(slf.py(), slf.clone().unbind())
    }

    /// The transcript of each session; a session with none reads as empty.
    #[getter]
    #[pyo3(name = "_messages")]
    fn messages(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        session_messages_table(slf.py(), slf.clone().unbind())
    }

    fn create(&self, py: Python<'_>, session: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        settled(self.inner.create(read_model(&session, "Session")?))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, py.None())
    }

    fn get(&self, py: Python<'_>, session_id: &str, tenant_id: &str) -> PyResult<Py<Settled>> {
        match settled(self.inner.get(session_id, tenant_id)) {
            Ok(session) => Settled::value(py, wrap_model(py, TYPES, "Session", &session)?),
            Err(err) => Settled::error(py, session_not_found(py, &err.0)),
        }
    }

    fn append_message(
        &self,
        py: Python<'_>,
        session_id: &str,
        tenant_id: &str,
        message: Bound<'_, PyAny>,
    ) -> PyResult<Py<Settled>> {
        let message = crate::contracts::types::message_from_py(&message)?;
        match settled(self.inner.append_message(session_id, tenant_id, message)) {
            Ok(()) => Settled::value(py, py.None()),
            Err(_) => Settled::error(py, session_not_found(py, session_id)),
        }
    }

    #[pyo3(signature = (session_id, tenant_id, *, since=None, limit=200))]
    fn list_messages(
        &self,
        py: Python<'_>,
        session_id: &str,
        tenant_id: &str,
        since: Option<Bound<'_, PyAny>>,
        limit: i64,
    ) -> PyResult<Py<Settled>> {
        let cutoff = match since {
            Some(obj) if !obj.is_none() => {
                Some(crate::compat::extract_datetime(py, "Message", &obj)?)
            }
            _ => None,
        };
        match settled(
            self.inner
                .list_messages(session_id, tenant_id, cutoff, limit),
        ) {
            Ok(messages) => {
                let items: Vec<Py<PyAny>> = messages
                    .into_iter()
                    .map(|m| crate::contracts::types::message_to_py(py, m))
                    .collect::<PyResult<_>>()?;
                Settled::value(py, PyList::new(py, items)?.into_any().unbind())
            }
            Err(_) => Settled::error(py, session_not_found(py, session_id)),
        }
    }
}

/// Runs, keyed by scope and id.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemoryRunStore",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryRunStore {
    inner: InMemoryRunStore,
}

fn run_not_found(py: Python<'_>, run_id: &str) -> PyErr {
    not_found(py, "protocore.contracts.run", "RunNotFoundError", run_id)
}

#[pymethods]
impl PyInMemoryRunStore {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemoryRunStore::new(),
        }
    }

    /// The runs themselves.
    #[getter]
    #[pyo3(name = "_runs")]
    fn runs(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        runs_table(slf.py(), slf.clone().unbind())
    }

    fn create(&self, py: Python<'_>, run: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        settled(self.inner.create(read_model(&run, "Run")?))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, py.None())
    }

    fn get(&self, py: Python<'_>, run_id: &str, tenant_id: &str) -> PyResult<Py<Settled>> {
        match settled(self.inner.get(run_id, tenant_id)) {
            Ok(run) => Settled::value(py, wrap_model(py, TYPES, "Run", &run)?),
            Err(err) => Settled::error(py, run_not_found(py, &err.0)),
        }
    }

    fn update_status(
        &self,
        py: Python<'_>,
        run_id: &str,
        tenant_id: &str,
        status: Bound<'_, PyAny>,
    ) -> PyResult<Py<Settled>> {
        let status: RunStatus = read_model(&status, "RunStatus")?;
        match settled(self.inner.update_status(run_id, tenant_id, status)) {
            Ok(()) => Settled::value(py, py.None()),
            Err(_) => Settled::error(py, run_not_found(py, run_id)),
        }
    }

    #[pyo3(signature = (tenant_id, *, filters=None, limit=100))]
    fn list(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        filters: Option<Bound<'_, PyAny>>,
        limit: i64,
    ) -> PyResult<Py<Settled>> {
        // The predicates read attributes off the record, so they are applied
        // over the wrapped rows rather than over the stored value.
        let runs = self.inner.all_for(tenant_id, i64::MAX);
        let items = PyList::empty(py);
        for run in runs {
            let wrapped = wrap_model(py, TYPES, "Run", &run)?;
            if let Some(predicates) = &filters {
                if let Ok(mapping) = predicates.cast::<PyDict>() {
                    let mut keep = true;
                    for (key, wanted) in mapping.iter() {
                        let name: String = key.extract()?;
                        let held = wrapped.bind(py).getattr(name.as_str()).ok();
                        let matched = match held {
                            Some(value) => value.eq(&wanted)?,
                            None => wanted.is_none(),
                        };
                        if !matched {
                            keep = false;
                            break;
                        }
                    }
                    if !keep {
                        continue;
                    }
                }
            }
            if items.len() as i64 >= limit.max(0) {
                break;
            }
            items.append(wrapped)?;
        }
        Settled::value(py, items.into_any().unbind())
    }

    fn flush_terminal(
        &self,
        py: Python<'_>,
        run_id: &str,
        tenant_id: &str,
        detail_blob_ref: &str,
    ) -> PyResult<Py<Settled>> {
        match settled(
            self.inner
                .flush_terminal(run_id, tenant_id, detail_blob_ref),
        ) {
            Ok(()) => Settled::value(py, py.None()),
            Err(_) => Settled::error(py, run_not_found(py, run_id)),
        }
    }
}

/// A per-run event log with a replayable backlog.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemoryEventStream",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryEventStream {
    inner: InMemoryEventStream,
    /// The waiters a live tail is woken through, one per subscribed run.
    ///
    /// A subscription puts its own in, and an emission sets the one for the
    /// run it belongs to; a run nobody is following has none.
    waiters: Py<PyDict>,
}

#[pymethods]
impl PyInMemoryEventStream {
    #[new]
    fn new(py: Python<'_>) -> Self {
        Self {
            inner: InMemoryEventStream::new(),
            waiters: PyDict::new(py).unbind(),
        }
    }

    /// The backlog of each run; a run with none reads as empty.
    #[getter]
    #[pyo3(name = "_streams")]
    fn streams(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        event_streams_table(slf.py(), slf.clone().unbind())
    }

    /// The waiters a live tail is woken through.
    #[getter]
    #[pyo3(name = "_new_event")]
    fn new_event(&self, py: Python<'_>) -> Py<PyDict> {
        self.waiters.clone_ref(py)
    }

    fn emit(&self, py: Python<'_>, event: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        let read: protocore::contracts::types::Event = read_model(&event, "Event")?;
        let key = (InMemoryEventStream::tenant_of(&read), read.run_id.clone());
        settled(self.inner.emit(read))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        // Wake whoever is following this run. A run nobody follows has no
        // waiter, and nothing is created for it here.
        if let Some(waiter) = self.waiters.bind(py).get_item(table_key_py(py, &key)?)? {
            waiter.call_method0("set")?;
        }
        Settled::value(py, py.None())
    }

    #[pyo3(signature = (run_id, tenant_id, *, from_event_id=None))]
    fn subscribe(
        &self,
        py: Python<'_>,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<String>,
    ) -> PyResult<Py<SettledStream>> {
        let key = table_key_py(py, &(tenant_id.to_string(), run_id.to_string()))?;
        let waiters = self.waiters.bind(py);
        if waiters.get_item(&key)?.is_none() {
            waiters.set_item(key, py.import("asyncio")?.call_method0("Event")?)?;
        }
        let events = settled(
            self.inner
                .subscribe(run_id, tenant_id, from_event_id.as_deref()),
        )
        .unwrap_or_default();
        let items: Vec<Py<PyAny>> = events
            .iter()
            .map(|event| wrap_model(py, TYPES, "Event", event))
            .collect::<PyResult<_>>()?;
        SettledStream::new(py, items)
    }

    #[pyo3(signature = (run_id, tenant_id, *, max_len))]
    fn trim(
        &self,
        py: Python<'_>,
        run_id: &str,
        tenant_id: &str,
        max_len: i64,
    ) -> PyResult<Py<Settled>> {
        let _ = settled(self.inner.trim(run_id, tenant_id, max_len));
        Settled::value(py, py.None())
    }

    /// Read the backlog directly, without a subscription.
    fn stream_for(&self, py: Python<'_>, tenant_id: &str, run_id: &str) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .stream_for(tenant_id, run_id)
            .iter()
            .map(|event| wrap_model(py, TYPES, "Event", event))
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }
}

/// A per-session todo list.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "InMemoryTodoStorage",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryTodoStorage {
    inner: InMemoryTodoStorage,
}

#[pymethods]
impl PyInMemoryTodoStorage {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemoryTodoStorage::new(),
        }
    }

    /// The todo list of each session.
    #[getter]
    #[pyo3(name = "_store")]
    fn store(slf: Bound<'_, Self>) -> PyResult<Py<AdapterTable>> {
        todo_store_table(slf.py(), slf.clone().unbind())
    }

    fn read(&self, py: Python<'_>, session_id: &str, tenant_id: &str) -> PyResult<Py<Settled>> {
        let todos = settled(self.inner.read(session_id, tenant_id)).unwrap_or_default();
        let items: Vec<Py<PyAny>> = todos
            .iter()
            .map(|todo| wrap_model(py, TYPES, "Todo", todo))
            .collect::<PyResult<_>>()?;
        Settled::value(py, PyList::new(py, items)?.into_any().unbind())
    }

    fn write(
        &self,
        py: Python<'_>,
        session_id: &str,
        tenant_id: &str,
        todos: Bound<'_, PyAny>,
    ) -> PyResult<Py<Settled>> {
        let mut read: Vec<Todo> = Vec::new();
        for item in todos.try_iter()? {
            read.push(read_model(&item?, "Todo")?);
        }
        let _ = settled(self.inner.write(session_id, tenant_id, read));
        Settled::value(py, py.None())
    }
}

model_table!(
    search_docs_table,
    PyInMemorySearchIndex,
    docs_entries,
    docs_put,
    docs_drop,
    SEARCH,
    "IndexDoc",
    protocore::contracts::search::IndexDoc,
    "_docs"
);
model_table!(
    agent_defs_table,
    PyInMemoryAgentDispatch,
    defs_entries,
    defs_put,
    defs_drop,
    TYPES,
    "SubagentDef",
    protocore::contracts::types::SubagentDef,
    "_defs"
);
model_table!(
    sessions_table,
    PyInMemorySessionStore,
    sessions_entries,
    sessions_put,
    sessions_drop,
    TYPES,
    "Session",
    protocore::contracts::types::Session,
    "_sessions"
);
model_table!(
    runs_table,
    PyInMemoryRunStore,
    runs_entries,
    runs_put,
    runs_drop,
    TYPES,
    "Run",
    protocore::contracts::types::Run,
    "_runs"
);

sequence_table!(
    session_messages_table,
    PyInMemorySessionStore,
    messages_entries,
    messages_put,
    messages_drop,
    TYPES,
    "Message",
    protocore::contracts::types::Message,
    "_messages",
    true
);
sequence_table!(
    event_streams_table,
    PyInMemoryEventStream,
    streams_entries,
    streams_put,
    streams_drop,
    TYPES,
    "Event",
    protocore::contracts::types::Event,
    "_streams",
    true
);
sequence_table!(
    todo_store_table,
    PyInMemoryTodoStorage,
    store_entries,
    store_put,
    store_drop,
    TYPES,
    "Todo",
    protocore::contracts::types::Todo,
    "_store",
    false
);

/// The blob table: each entry is the stored body beside its metadata.
fn blob_store_table(py: Python<'_>, owner: Py<PyInMemoryBlobStore>) -> PyResult<Py<AdapterTable>> {
    let reading = owner.clone_ref(py);
    let writing = owner.clone_ref(py);
    let removing = owner;
    AdapterTable::new(
        py,
        "_store",
        Box::new(move |py| {
            let mut out = Vec::new();
            for (key, (body, metadata)) in reading.bind(py).get().inner.store_entries() {
                let pair = PyTuple::new(
                    py,
                    [
                        PyBytes::new(py, &body).into_any().unbind(),
                        wrap_blob_metadata(py, metadata)?,
                    ],
                )?;
                out.push((table_key_py(py, &key)?, pair.into_any().unbind()));
            }
            Ok(out)
        }),
        Box::new(move |py, key, value| {
            let body: Vec<u8> = value.get_item(0)?.extract()?;
            let metadata = read_model(&value.get_item(1)?, "BlobMetadata")?;
            writing
                .bind(py)
                .get()
                .inner
                .store_put(table_key(key)?, (body, metadata));
            Ok(())
        }),
        Box::new(move |py, key| Ok(removing.bind(py).get().inner.store_drop(&table_key(key)?))),
        None,
    )
}

/// The skill table: each entry is a manifest beside its body markdown.
fn skill_store_table(
    py: Python<'_>,
    owner: Py<PyInMemorySkillStore>,
) -> PyResult<Py<AdapterTable>> {
    let reading = owner.clone_ref(py);
    let writing = owner.clone_ref(py);
    let removing = owner;
    AdapterTable::new(
        py,
        "_store",
        Box::new(move |py| {
            let mut out = Vec::new();
            for (key, (manifest, body)) in reading.bind(py).get().inner.store_entries() {
                let pair = PyTuple::new(
                    py,
                    [
                        wrap_model(py, TYPES, "SkillManifest", &manifest)?,
                        body.into_pyobject(py)?.into_any().unbind(),
                    ],
                )?;
                out.push((table_key_py(py, &key)?, pair.into_any().unbind()));
            }
            Ok(out)
        }),
        Box::new(move |py, key, value| {
            let manifest = read_model(&value.get_item(0)?, "SkillManifest")?;
            let body: String = value.get_item(1)?.extract()?;
            writing
                .bind(py)
                .get()
                .inner
                .store_put(table_key(key)?, (manifest, body));
            Ok(())
        }),
        Box::new(move |py, key| Ok(removing.bind(py).get().inner.store_drop(&table_key(key)?))),
        None,
    )
}

/// The files one skill bundle holds, or nothing when it holds none.
fn bundle_of(
    py: Python<'_>,
    owner: &Py<PyInMemorySkillStore>,
    key: &(String, String),
) -> IndexMap<String, Vec<u8>> {
    owner
        .bind(py)
        .get()
        .inner
        .files_entries()
        .into_iter()
        .find(|(at, _)| at == key)
        .map(|(_, files)| files)
        .unwrap_or_default()
}

/// The bundle files of one skill, keyed by the path inside the bundle.
fn skill_files_of(
    py: Python<'_>,
    owner: Py<PyInMemorySkillStore>,
    key: (String, String),
) -> PyResult<Py<PyAny>> {
    let reading = owner.clone_ref(py);
    let read_key = key.clone();
    let writing = owner.clone_ref(py);
    let write_key = key.clone();
    let removing = owner;
    Ok(AdapterTable::new(
        py,
        "_files",
        Box::new(move |py| {
            let mut out = Vec::new();
            for (path, body) in bundle_of(py, &reading, &read_key) {
                out.push((
                    path.into_pyobject(py)?.into_any().unbind(),
                    PyBytes::new(py, &body).into_any().unbind(),
                ));
            }
            Ok(out)
        }),
        Box::new(move |py, path, body| {
            let mut files = bundle_of(py, &writing, &write_key);
            files.insert(path.extract()?, body.extract()?);
            writing
                .bind(py)
                .get()
                .inner
                .files_put(write_key.clone(), files);
            Ok(())
        }),
        Box::new(move |py, path| {
            let mut files = bundle_of(py, &removing, &key);
            let removed = files.shift_remove(&path.extract::<String>()?).is_some();
            if removed {
                removing.bind(py).get().inner.files_put(key.clone(), files);
            }
            Ok(removed)
        }),
        None,
    )?
    .into_any())
}

/// The skill bundles, each one its own table of files.
fn skill_files_table(
    py: Python<'_>,
    owner: Py<PyInMemorySkillStore>,
) -> PyResult<Py<AdapterTable>> {
    let reading = owner.clone_ref(py);
    let writing = owner.clone_ref(py);
    let removing = owner;
    AdapterTable::new(
        py,
        "_files",
        Box::new(move |py| {
            let mut out = Vec::new();
            for (key, _) in reading.bind(py).get().inner.files_entries() {
                out.push((
                    table_key_py(py, &key)?,
                    skill_files_of(py, reading.clone_ref(py), key)?,
                ));
            }
            Ok(out)
        }),
        Box::new(move |py, key, value| {
            let mut files: IndexMap<String, Vec<u8>> = IndexMap::new();
            for pair in value.call_method0("items")?.try_iter()? {
                let pair = pair?;
                files.insert(pair.get_item(0)?.extract()?, pair.get_item(1)?.extract()?);
            }
            writing
                .bind(py)
                .get()
                .inner
                .files_put(table_key(key)?, files);
            Ok(())
        }),
        Box::new(move |py, key| Ok(removing.bind(py).get().inner.files_drop(&table_key(key)?))),
        None,
    )
}

/// Which skills are switched on, one flag each.
fn skill_enabled_table(
    py: Python<'_>,
    owner: Py<PyInMemorySkillStore>,
) -> PyResult<Py<AdapterTable>> {
    let reading = owner.clone_ref(py);
    let writing = owner.clone_ref(py);
    let removing = owner;
    AdapterTable::new(
        py,
        "_enabled",
        Box::new(move |py| {
            let mut out = Vec::new();
            for (key, flag) in reading.bind(py).get().inner.enabled_entries() {
                out.push((
                    table_key_py(py, &key)?,
                    flag.into_pyobject(py)?.to_owned().into_any().unbind(),
                ));
            }
            Ok(out)
        }),
        Box::new(move |py, key, value| {
            writing
                .bind(py)
                .get()
                .inner
                .enabled_put(table_key(key)?, value.is_truthy()?);
            Ok(())
        }),
        Box::new(move |py, key| Ok(removing.bind(py).get().inner.enabled_drop(&table_key(key)?))),
        None,
    )
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "adapters",
        "protocore._native.tests_support.adapters",
    )?;
    crate::tests_support::tables::register(&m)?;
    m.add_class::<PyInMemoryAgentDispatch>()?;
    m.add_class::<PyInMemoryBlobStore>()?;
    m.add_class::<PyInMemoryEventStream>()?;
    m.add_class::<PyInMemoryHookManager>()?;
    m.add_class::<PyInMemoryLLMProvider>()?;
    m.add_class::<PyScriptedStreams>()?;
    m.add_class::<PyQueuedResponses>()?;
    m.add_class::<PyInMemoryRunStore>()?;
    m.add_class::<PyInMemorySearchIndex>()?;
    m.add_class::<PyInMemorySessionStore>()?;
    m.add_class::<PyInMemorySkillStore>()?;
    m.add_class::<PyInMemoryTodoStorage>()?;
    m.add_class::<PyInMemoryToolRegistry>()?;
    Ok(())
}
