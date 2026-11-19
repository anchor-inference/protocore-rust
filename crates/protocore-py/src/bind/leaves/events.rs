// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.events` (the bus) and `protocore.runtime.events` (the turn
//! envelope and its test buffer).
//!
//! `EventBus` keeps its table in the crate's `EventBus` (a native lock taken
//! only to read or write the list) and fans out on the host's loop: `publish`
//! is a native coroutine that calls each handler of the snapshot taken when
//! it first runs, awaits what a handler returns when it is awaitable, and
//! isolates an `Exception` with the reference's warning on the module's
//! `_logger`; a `BaseException` (a cancellation) goes through. The table is
//! keyed by the name's text: `EventName` members and strings of their value
//! are the same key, as in the reference's dictionary.
//!
//! `TurnEvent` is the model base (`frozen_py_model!`) over the crate's
//! `TurnEvent`, with `type` read back as the facade's `EventType` member (by value) and
//! `payload` kept as the Python object given. `to_event` builds the durable
//! `protocore.contracts.types.Event` through the facade.

use std::collections::VecDeque;
use std::sync::Arc;

use protocore::events::{EventBus, TOOL_TRANSPORT_EVENT_FIELD};
use protocore::runtime::events::envelope::{TurnEvent, utcnow_ms};
use pyo3::exceptions::{PyStopIteration, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use super::coro::{Body, Input, NativeCoroutine, Step};
use super::{add_function, facade_attr};
use crate::frozen_py_model;

const EVENTS: &str = "protocore.events";
const ENVELOPE: &str = "protocore.runtime.events.envelope";
const MEMORY: &str = "protocore.runtime.events.memory";

/// The key a name is filed under.
fn key_of(name: &Bound<'_, PyAny>) -> PyResult<String> {
    // The reference files subscribers in a dict by the name.
    crate::types::interpreter::hash_as_dict_key(name)?;
    match name.cast::<PyString>() {
        Ok(text) => Ok(text.to_str()?.to_owned()),
        Err(_) => Err(PyTypeError::new_err(format!(
            "an event name is an EventName or its text, not {}",
            name.get_type().name()?
        ))),
    }
}

/// In-process typed pub/sub. Async-safe within one process.
#[pyclass(frozen, name = "EventBus", module = "protocore.events")]
pub(crate) struct PyEventBus {
    // Handlers behind an `Arc`, so the table is copied without touching a
    // reference count of the interpreter under the lock.
    bus: EventBus<Arc<Py<PyAny>>>,
}

/// The handlers the bus holds, for the collector (`crate::gc`).
#[pymethods]
impl PyEventBus {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::guarded(|| {
            let key = std::ptr::from_ref(&self.bus) as usize;
            crate::gc::traverse_locked(key, &visit, |visit| {
                self.bus
                    .try_each(|handler| crate::gc::Trace::trace(handler, visit))
            })
        })
    }
}

#[pymethods]
impl PyEventBus {
    #[new]
    fn new() -> Self {
        Self {
            bus: EventBus::new(),
        }
    }

    /// Register a handler. Synchronous; safe before the loop starts.
    fn subscribe(&self, name: &Bound<'_, PyAny>, handler: Py<PyAny>) -> PyResult<()> {
        self.bus.subscribe(&key_of(name)?, Arc::new(handler));
        Ok(())
    }

    /// Remove a handler (the first one equal to it). Return `True` if removed.
    fn unsubscribe(&self, name: &Bound<'_, PyAny>, handler: &Bound<'_, PyAny>) -> PyResult<bool> {
        let py = name.py();
        let key = key_of(name)?;
        for (id, registered) in self.bus.registrations(&key) {
            let registered = registered.bind(py);
            if registered.is(handler) || registered.eq(handler)? {
                return Ok(self.bus.remove(&key, id));
            }
        }
        Ok(false)
    }

    /// Fan out to all registered handlers; handler errors isolated.
    fn publish(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        payload: &Bound<'_, PyAny>,
    ) -> PyResult<Py<NativeCoroutine>> {
        NativeCoroutine::new(
            slf.py(),
            "EventBus.publish",
            Publish {
                bus: slf.clone().unbind(),
                name: name.clone().unbind(),
                payload: payload.clone().unbind(),
                handlers: None,
                current: None,
                inner: None,
            },
        )
    }

    /// Return number of subscribers for an event name.
    fn subscriber_count(&self, name: &Bound<'_, PyAny>) -> PyResult<usize> {
        Ok(self.bus.subscriber_count(&key_of(name)?))
    }
}

/// The body of `EventBus.publish`.
struct Publish {
    bus: Py<PyEventBus>,
    name: Py<PyAny>,
    payload: Py<PyAny>,
    /// The snapshot, taken on the first step.
    handlers: Option<VecDeque<Arc<Py<PyAny>>>>,
    current: Option<Py<PyAny>>,
    /// The iterator of the awaitable the current handler returned.
    inner: Option<Py<PyAny>>,
}

enum Driven {
    Yielded(Py<PyAny>),
    Finished,
    Raised(PyErr),
}

fn drive(py: Python<'_>, inner: &Bound<'_, PyAny>, input: Input<'_>) -> Driven {
    let result = match input {
        Input::Send(value) if value.is_none() && !inner.hasattr("send").unwrap_or(false) => {
            inner.call_method0("__next__")
        }
        Input::Send(value) => inner.call_method1("send", (value,)),
        Input::Throw(error) => match inner.getattr("throw") {
            Ok(throw) => throw.call1((error.into_value(py),)),
            Err(_) => Err(error),
        },
    };
    match result {
        Ok(value) => Driven::Yielded(value.unbind()),
        Err(error) if error.is_instance_of::<PyStopIteration>(py) => Driven::Finished,
        Err(error) => Driven::Raised(error),
    }
}

/// The iterator `await value` drives.
fn awaitable_iter<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = value.py();
    let types = py.import("types")?;
    if value.is_instance(&types.getattr("CoroutineType")?)?
        || value.is_instance(&types.getattr("GeneratorType")?)?
    {
        return Ok(value.clone());
    }
    value.call_method0("__await__")
}

impl Publish {
    fn isolate(&self, py: Python<'_>, error: PyErr) -> PyResult<()> {
        if !crate::surface::unbuilt::caught_by_except_exception(py, &error) {
            return Err(error);
        }
        let handler = self
            .current
            .as_ref()
            .map(|h| h.bind(py).clone())
            .unwrap_or_else(|| py.None().into_bound(py));
        let label = match handler.getattr("__qualname__") {
            Ok(name) => name,
            Err(_) => handler.repr()?.into_any(),
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("exc_info", error.into_value(py))?;
        facade_attr(py, EVENTS, "_logger")?.call_method(
            "warning",
            (
                "event handler raised for %s (handler=%s); isolating",
                self.name.bind(py).getattr("value")?,
                label,
            ),
            Some(&kwargs),
        )?;
        Ok(())
    }
}

crate::gc::trace_fields!(Publish {
    bus,
    name,
    payload,
    handlers,
    current,
    inner
});

impl Body for Publish {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::Trace::trace(self, visit)
    }

    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        let mut input = Some(input);
        loop {
            if let Some(inner) = self.inner.as_ref().map(|i| i.clone_ref(py)) {
                let given = input
                    .take()
                    .unwrap_or_else(|| Input::Send(py.None().into_bound(py)));
                match drive(py, inner.bind(py), given) {
                    Driven::Yielded(value) => return Ok(Step::Yield(value)),
                    Driven::Finished => self.inner = None,
                    Driven::Raised(error) => {
                        self.inner = None;
                        self.isolate(py, error)?;
                    }
                }
                continue;
            }
            if let Some(Input::Throw(error)) = input.take() {
                return Err(error);
            }
            if self.handlers.is_none() {
                let key = key_of(self.name.bind(py))?;
                self.handlers = Some(self.bus.get().bus.handlers(&key).into());
            }
            let Some(handler) = self.handlers.as_mut().and_then(VecDeque::pop_front) else {
                return Ok(Step::Return(py.None()));
            };
            self.current = Some(handler.clone_ref(py));
            let called = handler.bind(py).call1((self.payload.bind(py),));
            match called {
                Err(error) => self.isolate(py, error)?,
                Ok(result) => {
                    let awaitable = py
                        .import("inspect")?
                        .call_method1("isawaitable", (&result,))?
                        .is_truthy()?;
                    if awaitable {
                        match awaitable_iter(&result) {
                            Ok(iter) => self.inner = Some(iter.unbind()),
                            Err(error) => self.isolate(py, error)?,
                        }
                    }
                }
            }
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        if let Some(inner) = self.inner.take() {
            let inner = inner.bind(py);
            if inner.hasattr("close")? {
                inner.call_method0("close")?;
            }
        }
        Ok(())
    }
}

// ---- TurnEvent -------------------------------------------------------------

frozen_py_model!(
    PyTurnEvent,
    "TurnEvent",
    "protocore.runtime.events.envelope",
    TurnEvent,
    // `type` reads back through the catalog's annotation as `EventType(value)`
    // (member names are not the values here, so it is not an interned field).
    interned = [],
    host = ["payload"],
);

crate::model_class_meta!(PyTurnEvent, "TurnEvent");
crate::model_pydantic_schema!(PyTurnEvent);

/// A `TurnEvent` the crate made, as the facade's object holding it (no JSON
/// on the way): what the engine hands its consumer for each event.
pub(crate) fn turn_event_to_py(py: Python<'_>, event: TurnEvent) -> PyResult<Py<PyAny>> {
    Ok(PyTurnEvent::wrap(py, event)?.into_any())
}

#[pymethods]
impl PyTurnEvent {
    /// Convert to the durable `Event` record: the payload with the schema
    /// version and the server time set unless it has them, the type's value
    /// as the name.
    fn to_event<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let durable = PyDict::new(py);
        if let Some(payload) = self.host.get(py, "payload") {
            durable.call_method1("update", (payload,))?;
        }
        durable.call_method1("setdefault", ("schema_version", self.inner.schema_version))?;
        durable.call_method1("setdefault", ("server_ts_ms", self.inner.server_ts_ms))?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("id", &self.inner.id)?;
        kwargs.set_item("run_id", &self.inner.run_id)?;
        kwargs.set_item("name", self.inner.durable_name())?;
        kwargs.set_item("payload", durable)?;
        facade_attr(py, "protocore.contracts.types", "Event")?.call((), Some(&kwargs))
    }
}

#[pyfunction]
fn _utcnow_ms() -> i64 {
    utcnow_ms()
}

// ---- InMemoryTurnEventBuffer ----------------------------------------------

/// Capture every yielded `TurnEvent` for test assertions.
#[pyclass(
    name = "InMemoryTurnEventBuffer",
    module = "protocore.runtime.events.memory"
)]
pub(crate) struct PyInMemoryTurnEventBuffer {
    buffer: protocore::runtime::events::InMemoryTurnEventBuffer<Py<PyAny>>,
}

/// The events appended, which are the host's objects.
#[pymethods]
impl PyInMemoryTurnEventBuffer {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::guarded(|| crate::gc::Trace::trace(self.buffer.events(), &visit))
    }

    fn __clear__(&mut self) {
        drop(std::mem::take(&mut self.buffer));
    }
}

#[pymethods]
impl PyInMemoryTurnEventBuffer {
    #[new]
    fn new() -> Self {
        Self {
            buffer: Default::default(),
        }
    }

    fn append(&mut self, event: Py<PyAny>) {
        self.buffer.append(event);
    }

    #[getter]
    fn events<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.buffer.events().iter().map(|e| e.bind(py)))
    }

    /// The ordered `EventType` values, for ergonomic asserts.
    fn types<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let out = PyList::empty(py);
        for event in self.buffer.events() {
            out.append(event.bind(py).getattr("type")?.getattr("value")?)?;
        }
        Ok(out)
    }

    fn clear(&mut self) {
        self.buffer.clear();
    }
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (EVENTS,))?
                .unbind(),
        ),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let events = crate::surface::namespace::module(m, EVENTS)?;
    events.add("TOOL_TRANSPORT_EVENT_FIELD", TOOL_TRANSPORT_EVENT_FIELD)?;
    events.add_class::<PyEventBus>()?;
    super::publish_lazy(m, EVENTS, lazy)?;

    let envelope = crate::surface::namespace::module(m, ENVELOPE)?;
    envelope.add_class::<PyTurnEvent>()?;
    add_function(
        &envelope,
        ENVELOPE,
        wrap_pyfunction!(_utcnow_ms, &envelope)?,
    )?;

    let memory = crate::surface::namespace::module(m, MEMORY)?;
    memory.add_class::<PyInMemoryTurnEventBuffer>()?;
    Ok(())
}
