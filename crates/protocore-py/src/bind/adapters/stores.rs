// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InMemoryBlobStore`, `InMemoryEventStream` and `InMemoryHookManager`
//! over the crate's (`protocore::tests_support::adapters::stores`).
//!
//! The stores and their rules are the crate's; contract values cross as
//! the facade's model classes (`BlobMetadata`, `Event`, `HookSpec`,
//! `HookResult` - the types area's), read with `model_dump` and handed back
//! with `model_validate`, so a value read back equals the one stored but is
//! not the same object. The turn reaches the same stores through
//! [`native`](PyInMemoryBlobStore::native).

use std::collections::VecDeque;
use std::sync::Arc;

use protocore::contracts::hooks::{HookResult, HookSpec};
use protocore::contracts::types::{BlobMetadata, Event, HookEvent};
use protocore::tests_support::adapters::stores::{
    DEFAULT_LIST_PREFIX_LIMIT, InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
};
use pyo3::exceptions::{PyStopAsyncIteration, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple};
use serde_json::{Map, Value};

use super::asyncdef::{AsyncMethod, Kind};
use super::llm::{MODULE, generic_setattr, missing_attr, ready};
use crate::bind::leaves::coro::{Body, FutureWaker, Input, NativeCoroutine, Step, loop_future};
use crate::compat::native::OverrideWatch;
use crate::types::pydantic::{json_from_py, json_to_py, read_model, wrap_model};

const TYPES: &str = "protocore.contracts.types";
const HOOKS: &str = "protocore.contracts.hooks";
const BLOB: &str = "protocore.contracts.blob";

fn arg<'py>(arguments: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    arguments
        .get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing argument {name:?}")))
}

fn text(arguments: &Bound<'_, PyDict>, name: &str) -> PyResult<String> {
    arg(arguments, name)?.extract()
}

fn object(value: &Bound<'_, PyAny>) -> PyResult<Option<Map<String, Value>>> {
    if value.is_none() {
        return Ok(None);
    }
    match json_from_py(value)? {
        Value::Object(map) => Ok(Some(map)),
        other => Err(PyTypeError::new_err(format!(
            "expected a dict, got {}",
            protocore::json_utils::marker::text(&other)
        ))),
    }
}

fn not_found(py: Python<'_>, reference: &str) -> PyErr {
    match py
        .import(BLOB)
        .and_then(|m| m.getattr("BlobNotFoundError"))
        .and_then(|class| class.call1((reference,)))
    {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}

fn hook_event(value: &Bound<'_, PyAny>) -> PyResult<HookEvent> {
    let text = match value.getattr("value") {
        Ok(inner) => inner.extract::<String>()?,
        Err(_) => value.extract::<String>()?,
    };
    text.parse()
        .map_err(|message: String| pyo3::exceptions::PyValueError::new_err(message))
}

fn hook_event_to_py(py: Python<'_>, event: HookEvent) -> PyResult<Bound<'_, PyAny>> {
    py.import(TYPES)?
        .getattr("HookEvent")?
        .call1((event.as_str(),))
}

/// `InMemoryBlobStore` (`tests_support/adapters.py:430`).
#[pyclass(
    module = "protocore._rs._testing",
    name = "InMemoryBlobStore",
    subclass,
    dict,
    weakref
)]
pub(crate) struct PyInMemoryBlobStore {
    pub(crate) core: InMemoryBlobStore,
    /// Bumped by every attribute set or deleted on the instance (a method a
    /// test replaces): a port made of the object earlier sees it at its
    /// next call.
    pub(crate) watch: Arc<OverrideWatch>,
}

impl PyInMemoryBlobStore {
    /// The store as the turn's port.
    #[allow(dead_code)]
    pub(crate) fn native(&self) -> Arc<dyn protocore::ports::stores::BlobStore> {
        Arc::new(self.core.clone())
    }
}

fn blob_of(instance: &Bound<'_, PyAny>) -> PyResult<InMemoryBlobStore> {
    Ok(instance
        .cast::<PyInMemoryBlobStore>()?
        .borrow()
        .core
        .clone())
}

fn metadata_to_py(py: Python<'_>, md: &BlobMetadata) -> PyResult<Py<PyAny>> {
    wrap_model(py, TYPES, "BlobMetadata", md)
}

#[pymethods]
impl PyInMemoryBlobStore {
    /// `object.__setattr__`, then the watch: a method replaced on the
    /// instance (`hooks.invoke = fake`) after the engine took the object
    /// is what the engine's next call reaches, as in the reference.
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

    /// Called when the ordinary lookup found nothing: the lock of
    /// `InMemoryBlobStore.__init__` (`adapters.py:435`) is the native adapter's.
    fn __getattr__(&self, name: &str) -> PyResult<Py<PyAny>> {
        Err(missing_attr("InMemoryBlobStore", &["_lock"], name))
    }

    /// `_store` (`adapters.py:434`): the blobs by `(tenant_id, ref)` as
    /// `(bytes, BlobMetadata)`, read off the native store when asked. The
    /// view is read-only (`types.MappingProxyType`): a write into it would
    /// not reach the store, so it raises instead.
    #[getter]
    fn _store<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let blobs = PyDict::new(py);
        for ((tenant, reference), (content, md)) in self.core.entries_now() {
            blobs.set_item(
                PyTuple::new(py, [tenant, reference])?,
                PyTuple::new(
                    py,
                    [
                        PyBytes::new(py, &content).into_any().unbind(),
                        metadata_to_py(py, &md)?,
                    ],
                )?,
            )?;
        }
        py.import("types")?
            .getattr("MappingProxyType")?
            .call1((blobs,))
    }

    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        register_as_blob_store(py)?;
        Ok(Self {
            core: InMemoryBlobStore::new(),
            watch: Arc::new(OverrideWatch::default()),
        })
    }
}

static REGISTERED: pyo3::sync::PyOnceLock<()> = pyo3::sync::PyOnceLock::new();

/// `IBlobStore` is an `ABC` the reference's class subclasses: the native
/// class is registered as a virtual subclass, the first time one is made
/// (the contract module imports the extension, so not while it loads).
fn register_as_blob_store(py: Python<'_>) -> PyResult<()> {
    REGISTERED
        .get_or_try_init(py, || -> PyResult<()> {
            py.import(BLOB)?
                .getattr("IBlobStore")?
                .call_method1("register", (py.get_type::<PyInMemoryBlobStore>(),))?;
            Ok(())
        })
        .map(|_| ())
}

fn blob_put(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let store = blob_of(instance)?;
    let tenant = text(a, "tenant_id")?;
    let content: Vec<u8> = arg(a, "content")?.extract()?;
    let content_type = text(a, "content_type")?;
    let metadata = object(&arg(a, "metadata")?)?;
    ready(instance.py(), "InMemoryBlobStore.put", move |py| {
        let md = store.put_now(&tenant, content, &content_type, metadata);
        metadata_to_py(py, &md)
    })
}

fn blob_get(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let store = blob_of(instance)?;
    let (tenant, reference) = (text(a, "tenant_id")?, text(a, "ref")?);
    ready(
        instance.py(),
        "InMemoryBlobStore.get",
        move |py| match store.get_now(&tenant, &reference) {
            Ok(content) => Ok(PyBytes::new(py, &content).into_any().unbind()),
            Err(_) => Err(not_found(py, &reference)),
        },
    )
}

fn blob_head(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let store = blob_of(instance)?;
    let (tenant, reference) = (text(a, "tenant_id")?, text(a, "ref")?);
    ready(
        instance.py(),
        "InMemoryBlobStore.head",
        move |py| match store.head_now(&tenant, &reference) {
            Ok(md) => metadata_to_py(py, &md),
            Err(_) => Err(not_found(py, &reference)),
        },
    )
}

fn blob_exists(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let store = blob_of(instance)?;
    let (tenant, reference) = (text(a, "tenant_id")?, text(a, "ref")?);
    ready(instance.py(), "InMemoryBlobStore.exists", move |py| {
        Ok(
            pyo3::types::PyBool::new(py, store.exists_now(&tenant, &reference))
                .to_owned()
                .into_any()
                .unbind(),
        )
    })
}

fn blob_delete(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let store = blob_of(instance)?;
    let (tenant, reference) = (text(a, "tenant_id")?, text(a, "ref")?);
    ready(instance.py(), "InMemoryBlobStore.delete", move |py| {
        Ok(
            pyo3::types::PyBool::new(py, store.delete_now(&tenant, &reference))
                .to_owned()
                .into_any()
                .unbind(),
        )
    })
}

fn blob_list_prefix(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let store = blob_of(instance)?;
    let (tenant, prefix) = (text(a, "tenant_id")?, text(a, "prefix")?);
    let limit: i64 = arg(a, "limit")?.extract()?;
    ready(instance.py(), "InMemoryBlobStore.list_prefix", move |py| {
        let items = store
            .list_prefix_now(&tenant, &prefix, limit)
            .iter()
            .map(|md| metadata_to_py(py, md))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    })
}

/// The async generator of `get_stream`: the blob is read at the first
/// `__anext__`.
#[pyclass(module = "protocore._rs", name = "async_generator")]
struct ChunkStream {
    store: InMemoryBlobStore,
    key: Option<(String, String)>,
    chunks: VecDeque<Vec<u8>>,
}

#[pymethods]
impl ChunkStream {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ready(py, "InMemoryBlobStore.get_stream", move |py| {
            let mut me = slf.borrow_mut(py);
            if let Some((tenant, reference)) = me.key.take() {
                match me.store.get_now(&tenant, &reference) {
                    Ok(content) => me.chunks = InMemoryBlobStore::chunks(&content).into(),
                    Err(_) => return Err(not_found(py, &reference)),
                }
            }
            match me.chunks.pop_front() {
                Some(chunk) => Ok(PyBytes::new(py, &chunk).into_any().unbind()),
                None => Err(PyStopAsyncIteration::new_err(())),
            }
        })
    }

    fn aclose(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ready(py, "InMemoryBlobStore.get_stream.aclose", move |py| {
            let mut me = slf.borrow_mut(py);
            me.key = None;
            me.chunks.clear();
            Ok(py.None())
        })
    }
}

fn blob_get_stream(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let stream = ChunkStream {
        store: blob_of(instance)?,
        key: Some((text(a, "tenant_id")?, text(a, "ref")?)),
        chunks: VecDeque::new(),
    };
    Ok(Py::new(instance.py(), stream)?.into_any())
}

/// `InMemoryEventStream` (`:1977`).
#[pyclass(
    module = "protocore._rs._testing",
    name = "InMemoryEventStream",
    subclass,
    dict,
    weakref
)]
pub(crate) struct PyInMemoryEventStream {
    pub(crate) core: InMemoryEventStream,
    /// Bumped by every attribute set or deleted on the instance (a method a
    /// test replaces): a port made of the object earlier sees it at its
    /// next call.
    pub(crate) watch: Arc<OverrideWatch>,
}

fn events_of(instance: &Bound<'_, PyAny>) -> PyResult<InMemoryEventStream> {
    Ok(instance
        .cast::<PyInMemoryEventStream>()?
        .borrow()
        .core
        .clone())
}

fn event_to_py(py: Python<'_>, event: &Event) -> PyResult<Py<PyAny>> {
    let event = crate::rt::snapshot_py::event_in_set_order(py, std::borrow::Cow::Borrowed(event))?;
    wrap_model(py, TYPES, "Event", &*event)
}

#[pymethods]
impl PyInMemoryEventStream {
    /// `object.__setattr__`, then the watch: a method replaced on the
    /// instance (`hooks.invoke = fake`) after the engine took the object
    /// is what the engine's next call reaches, as in the reference.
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

    /// Called when the ordinary lookup found nothing: the wake-ups of
    /// `InMemoryEventStream.__init__` (`adapters.py:1972`) are the native adapter's.
    fn __getattr__(&self, name: &str) -> PyResult<Py<PyAny>> {
        Err(missing_attr("InMemoryEventStream", &["_new_event"], name))
    }

    /// `_streams` (`adapters.py:1971`): the events by `(tenant_id, run_id)`,
    /// read off the native stream when asked, keys in the order first
    /// emitted to. Read-only (`types.MappingProxyType` of fresh lists): a
    /// write into it would not reach the stream, so the mapping refuses it.
    #[getter]
    fn _streams<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let streams = PyDict::new(py);
        for ((tenant, run), events) in self.core.entries_now() {
            let items = events
                .iter()
                .map(|e| event_to_py(py, e))
                .collect::<PyResult<Vec<_>>>()?;
            streams.set_item(PyTuple::new(py, [tenant, run])?, PyList::new(py, items)?)?;
        }
        py.import("types")?
            .getattr("MappingProxyType")?
            .call1((streams,))
    }

    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self {
            core: InMemoryEventStream::new(),
            watch: Arc::new(OverrideWatch::default()),
        }
    }

    fn stream_for<'py>(
        &self,
        py: Python<'py>,
        tenant_id: &str,
        run_id: &str,
    ) -> PyResult<Bound<'py, PyList>> {
        let items = self
            .core
            .stream_for(tenant_id, run_id)
            .iter()
            .map(|e| event_to_py(py, e))
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, items)
    }
}

fn events_emit(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let stream = events_of(instance)?;
    let event: Event = read_model(&arg(a, "event")?, "Event")?;
    ready(instance.py(), "InMemoryEventStream.emit", move |py| {
        stream.emit_now(event);
        Ok(py.None())
    })
}

fn events_trim(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let stream = events_of(instance)?;
    let (run_id, tenant) = (text(a, "run_id")?, text(a, "tenant_id")?);
    let max_len: i64 = arg(a, "max_len")?.extract()?;
    ready(instance.py(), "InMemoryEventStream.trim", move |py| {
        stream.trim_now(&run_id, &tenant, max_len);
        Ok(py.None())
    })
}

/// The async generator of `subscribe`: the backlog, then the tail. A wait
/// for the tail is an `asyncio.Future` of the running loop, completed from
/// the loop when an event is emitted.
#[pyclass(module = "protocore._rs", name = "async_generator")]
struct EventSubscription {
    stream: InMemoryEventStream,
    run_id: String,
    tenant_id: String,
    from_event_id: Option<String>,
    started: bool,
    pending: VecDeque<Event>,
    cursor: usize,
    closed: bool,
}

#[pymethods]
impl EventSubscription {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let body = SubscriptionNext {
            subscription: slf,
            waiting: None,
        };
        Ok(NativeCoroutine::new(py, "InMemoryEventStream.subscribe", body)?.into_any())
    }

    fn aclose(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ready(py, "InMemoryEventStream.subscribe.aclose", move |py| {
            let mut me = slf.borrow_mut(py);
            me.closed = true;
            me.pending.clear();
            Ok(py.None())
        })
    }
}

/// One `__anext__` of a subscription.
struct SubscriptionNext {
    subscription: Py<EventSubscription>,
    /// The registration a suspended step waits on, kept until it resumes.
    waiting: Option<std::pin::Pin<Box<tokio::sync::futures::OwnedNotified>>>,
}

impl Body for SubscriptionNext {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        self.waiting = None;
        if let Input::Throw(error) = input {
            return Err(error);
        }
        let mut me = self.subscription.borrow_mut(py);
        if me.closed {
            return Err(PyStopAsyncIteration::new_err(()));
        }
        if !me.started {
            me.started = true;
            let (backlog, cursor, _) =
                me.stream
                    .open_subscription(&me.run_id, &me.tenant_id, me.from_event_id.as_deref());
            me.pending = backlog.into();
            me.cursor = cursor;
        }
        loop {
            if let Some(event) = me.pending.pop_front() {
                return Ok(Step::Return(event_to_py(py, &event)?));
            }
            // Register for the next emit before looking at the tail, so an
            // emit between the two is not lost.
            let mut notified = Box::pin(
                me.stream
                    .wake_up(&me.run_id, &me.tenant_id)
                    .notified_owned(),
            );
            notified.as_mut().enable();
            let (tail, cursor) = me.stream.tail(&me.run_id, &me.tenant_id, me.cursor);
            if !tail.is_empty() {
                me.cursor = cursor;
                me.pending = tail.into();
                continue;
            }
            // Wait: a loop future completed, through the loop, when the
            // store is emitted to.
            let (future, event_loop) = loop_future(py)?;
            let waker = FutureWaker::waker(py, &future, event_loop)?;
            let mut cx = std::task::Context::from_waker(&waker);
            if std::future::Future::poll(notified.as_mut(), &mut cx).is_ready() {
                continue;
            }
            self.waiting = Some(notified);
            return Ok(Step::Yield(future));
        }
    }

    fn close(&mut self, _py: Python<'_>) -> PyResult<()> {
        self.waiting = None;
        Ok(())
    }
}

fn events_subscribe(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let from = arg(a, "from_event_id")?;
    let subscription = EventSubscription {
        stream: events_of(instance)?,
        run_id: text(a, "run_id")?,
        tenant_id: text(a, "tenant_id")?,
        from_event_id: if from.is_none() {
            None
        } else {
            Some(from.extract()?)
        },
        started: false,
        pending: VecDeque::new(),
        cursor: 0,
        closed: false,
    };
    Ok(Py::new(instance.py(), subscription)?.into_any())
}

/// `InMemoryHookManager` (`:2039`).
#[pyclass(
    module = "protocore._rs._testing",
    name = "InMemoryHookManager",
    subclass,
    dict,
    weakref
)]
pub(crate) struct PyInMemoryHookManager {
    pub(crate) core: InMemoryHookManager,
    /// Bumped by every attribute set or deleted on the instance (a method a
    /// test replaces): a port made of the object earlier sees it at its
    /// next call.
    pub(crate) watch: Arc<OverrideWatch>,
    /// `self.invocations`: the reference's list attribute, one object for
    /// the life of the manager, so what a host appends (a replaced `invoke`
    /// recording its call) stays in it. `invoke` appends to it when it runs,
    /// under the GIL, as the reference's `invoke` does: a list taken before
    /// a turn holds the turn's invocations after it. The engine therefore
    /// calls this manager through its Python `invoke` (the host port), not
    /// the native adapter behind it.
    invocations: Py<PyList>,
}

crate::gc::gc_class!(PyInMemoryHookManager {
    traverse: [invocations]
});

fn hooks_of(instance: &Bound<'_, PyAny>) -> PyResult<InMemoryHookManager> {
    Ok(instance
        .cast::<PyInMemoryHookManager>()?
        .borrow()
        .core
        .clone())
}

#[pymethods]
impl PyInMemoryHookManager {
    /// `object.__setattr__`, then the watch: a method replaced on the
    /// instance (`hooks.invoke = fake`) after the engine took the object
    /// is what the engine's next call reaches, as in the reference.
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

    /// Called when the ordinary lookup found nothing: the private state of
    /// `InMemoryHookManager.__init__` (`adapters.py:2033-2034`) is the native adapter's.
    fn __getattr__(&self, name: &str) -> PyResult<Py<PyAny>> {
        Err(missing_attr(
            "InMemoryHookManager",
            &["_specs", "_scripted"],
            name,
        ))
    }

    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> Self {
        Self {
            core: InMemoryHookManager::new(),
            watch: Arc::new(OverrideWatch::default()),
            invocations: PyList::empty(py).unbind(),
        }
    }

    fn queue_action(&self, event: &Bound<'_, PyAny>, result: &Bound<'_, PyAny>) -> PyResult<()> {
        let result: HookResult = read_model(result, "HookResult")?;
        self.core.queue_action(hook_event(event)?, result);
        Ok(())
    }

    /// Every invocation: `(event, payload, tenant_id)`, the same list on
    /// every read.
    #[getter]
    fn invocations<'py>(&self, py: Python<'py>) -> Bound<'py, PyList> {
        self.invocations.bind(py).clone()
    }

    /// `hooks.invocations = [...]`: the list `invoke` appends to from now on.
    #[setter]
    fn set_invocations(&mut self, value: Bound<'_, PyList>) {
        self.invocations = value.unbind();
    }
}

fn hooks_invoke(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let hooks = hooks_of(instance)?;
    let event = hook_event(&arg(a, "event")?)?;
    let payload = object(&arg(a, "payload")?)?.unwrap_or_default();
    let tenant = text(a, "tenant_id")?;
    let manager = instance.cast::<PyInMemoryHookManager>()?.clone().unbind();
    ready(instance.py(), "InMemoryHookManager.invoke", move |py| {
        // `self.invocations.append((event, payload, tenant_id))`, then the
        // scripted result (`adapters.py:2050-2054`).
        let record = PyTuple::new(
            py,
            [
                hook_event_to_py(py, event)?,
                json_to_py(py, &Value::Object(payload.clone()))?.into_bound(py),
                tenant.clone().into_pyobject(py)?.into_any(),
            ],
        )?;
        manager
            .bind(py)
            .borrow()
            .invocations
            .bind(py)
            .append(record)?;
        let result = hooks.invoke_now(event, payload, &tenant);
        wrap_model(py, HOOKS, "HookResult", &result)
    })
}

fn hooks_register(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let hooks = hooks_of(instance)?;
    let spec: HookSpec = read_model(&arg(a, "spec")?, "HookSpec")?;
    ready(instance.py(), "InMemoryHookManager.register", move |py| {
        hooks.register_now(spec);
        Ok(py.None())
    })
}

fn hooks_unregister(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let hooks = hooks_of(instance)?;
    let (hook_id, tenant) = (text(a, "hook_id")?, text(a, "tenant_id")?);
    ready(instance.py(), "InMemoryHookManager.unregister", move |py| {
        hooks.unregister_now(&hook_id, &tenant);
        Ok(py.None())
    })
}

fn hooks_list(instance: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let hooks = hooks_of(instance)?;
    let tenant = text(a, "tenant_id")?;
    let event = arg(a, "event")?;
    let event = if event.is_none() {
        None
    } else {
        Some(hook_event(&event)?)
    };
    ready(instance.py(), "InMemoryHookManager.list", move |py| {
        let items = hooks
            .list_now(&tenant, event)
            .iter()
            .map(|spec| wrap_model(py, HOOKS, "HookSpec", spec))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let co = Kind::Coroutine;
    let blob = py.get_type::<PyInMemoryBlobStore>();
    AsyncMethod::install(
        &blob,
        "put",
        "self, tenant_id, content, *, content_type='application/octet-stream', metadata=None",
        co,
        blob_put,
    )?;
    AsyncMethod::install(&blob, "get", "self, tenant_id, ref", co, blob_get)?;
    AsyncMethod::install(
        &blob,
        "get_stream",
        "self, tenant_id, ref",
        Kind::AsyncGenerator,
        blob_get_stream,
    )?;
    AsyncMethod::install(&blob, "head", "self, tenant_id, ref", co, blob_head)?;
    AsyncMethod::install(&blob, "exists", "self, tenant_id, ref", co, blob_exists)?;
    AsyncMethod::install(&blob, "delete", "self, tenant_id, ref", co, blob_delete)?;
    AsyncMethod::install(
        &blob,
        "list_prefix",
        &format!("self, tenant_id, prefix, *, limit={DEFAULT_LIST_PREFIX_LIMIT}"),
        co,
        blob_list_prefix,
    )?;
    let events = py.get_type::<PyInMemoryEventStream>();
    AsyncMethod::install(&events, "emit", "self, event", co, events_emit)?;
    AsyncMethod::install(
        &events,
        "subscribe",
        "self, run_id, tenant_id, *, from_event_id=None",
        Kind::AsyncGenerator,
        events_subscribe,
    )?;
    AsyncMethod::install(
        &events,
        "trim",
        "self, run_id, tenant_id, *, max_len",
        co,
        events_trim,
    )?;
    let hooks = py.get_type::<PyInMemoryHookManager>();
    AsyncMethod::install(
        &hooks,
        "invoke",
        "self, event, payload, tenant_id",
        co,
        hooks_invoke,
    )?;
    AsyncMethod::install(&hooks, "register", "self, spec", co, hooks_register)?;
    AsyncMethod::install(
        &hooks,
        "unregister",
        "self, hook_id, tenant_id",
        co,
        hooks_unregister,
    )?;
    AsyncMethod::install(
        &hooks,
        "list",
        "self, tenant_id, *, event=None",
        co,
        hooks_list,
    )?;
    let publish = |name: &str, value: Bound<'_, PyAny>| {
        crate::surface::namespace::publish(m, MODULE, name, value)
    };
    publish("InMemoryBlobStore", blob.into_any())?;
    publish("InMemoryEventStream", events.into_any())?;
    publish("InMemoryHookManager", hooks.into_any())?;
    Ok(())
}
