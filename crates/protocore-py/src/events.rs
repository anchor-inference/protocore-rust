// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::{PyBaseException, PyException, PyStopIteration, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyModule, PyTuple};

use protocore::events::Subscriptions;

/// Read an event name off whatever the caller passed; the facade's members
/// are strings, so anything that reads as one is accepted.
fn event_name(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(text) = obj.getattr("value").and_then(|v| v.extract::<String>()) {
        return Ok(text);
    }
    obj.extract::<String>()
}

/// The module-scoped logger, at WARNING unless a host says otherwise.
fn logger<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
    let logging = py.import("logging")?;
    let logger = logging.call_method1("getLogger", ("protocore.events",))?;
    if logger.getattr("level")?.extract::<i32>()? == 0 {
        logger.call_method1("setLevel", (logging.getattr("WARNING")?,))?;
    }
    Ok(logger)
}

/// Report a handler that raised, and carry on with the rest of the fan-out.
///
/// One subscriber's failure is not the publisher's failure and is not the
/// other subscribers' failure, so it is logged with its traceback and the
/// fan-out continues.
fn isolate(py: Python<'_>, name: &str, handler: Option<&Py<PyAny>>, err: PyErr) {
    let report = || -> PyResult<()> {
        let described = match handler {
            None => "<unknown>".to_string(),
            Some(handler) => {
                let bound = handler.bind(py);
                match bound.getattr("__qualname__").and_then(|q| q.extract::<String>()) {
                    Ok(qualname) => qualname,
                    Err(_) => bound.repr()?.to_string(),
                }
            }
        };
        let kwargs = pyo3::types::PyDict::new(py);
        kwargs.set_item("exc_info", err.value(py))?;
        logger(py)?.call_method(
            "warning",
            (
                "event handler raised for %s (handler=%s); isolating",
                name,
                described,
            ),
            Some(&kwargs),
        )?;
        Ok(())
    };
    if let Err(reporting_failed) = report() {
        reporting_failed.restore(py);
        PyErr::fetch(py);
    }
}

fn is_awaitable(py: Python<'_>, value: &Py<PyAny>) -> PyResult<bool> {
    py.import("inspect")?
        .call_method1("isawaitable", (value,))?
        .extract()
}

/// Rebuild the exception a caller threw into the fan-out.
fn thrown(args: &Bound<'_, PyTuple>) -> PyErr {
    let build = || -> PyResult<PyErr> {
        let Ok(first) = args.get_item(0) else {
            return Ok(PyTypeError::new_err("throw() requires an argument"));
        };
        if first.is_instance_of::<PyBaseException>() {
            return Ok(PyErr::from_value(first));
        }
        let instance = match args.get_item(1) {
            Ok(value) if !value.is_none() => first.call1((value,))?,
            _ => first.call0()?,
        };
        Ok(PyErr::from_value(instance))
    };
    build().unwrap_or_else(|err| err)
}

/// How the driver was resumed: a value sent in, or an exception thrown in.
enum Resume {
    Send(Py<PyAny>),
    Throw(Py<PyTuple>),
}

struct FanoutState {
    name: String,
    payload: Py<PyAny>,
    bus: Py<PyEventBus>,
    handlers: Option<Vec<Py<PyAny>>>,
    index: usize,
    current: Option<Py<PyAny>>,
    finished: bool,
}

/// The awaitable `publish` hands back.
///
/// Fan-out is sequential and each handler is isolated, so awaiting this
/// resumes wherever the last handler suspended and carries on down the list.
#[pyclass(frozen, name = "_EventFanout", module = "protocore._native.events")]
struct EventFanout {
    state: Mutex<FanoutState>,
}

impl EventFanout {
    /// Snapshot the subscriber list the first time the fan-out runs, so a
    /// handler registered between building this and awaiting it is included
    /// exactly as it would have been by a publisher that took the list itself.
    fn ensure_snapshot(&self, py: Python<'_>, state: &mut FanoutState) {
        if state.handlers.is_some() {
            return;
        }
        let bus = state.bus.get();
        let subs = bus.subs.lock().expect("subscription table");
        state.handlers = Some(
            subs.handlers(&state.name)
                .iter()
                .map(|h| h.clone_ref(py))
                .collect(),
        );
    }

    fn drive(&self, py: Python<'_>, resume: Resume) -> PyResult<Option<Py<PyAny>>> {
        let mut state = self.state.lock().expect("fan-out state");
        if state.finished {
            return match resume {
                Resume::Throw(args) => Err(thrown(args.bind(py))),
                Resume::Send(_) => Ok(None),
            };
        }
        self.ensure_snapshot(py, &mut state);

        // Resume the handler we suspended inside, if there is one.
        if let Some(current) = state.current.as_ref().map(|c| c.clone_ref(py)) {
            let outcome = match &resume {
                Resume::Send(value) => current.call_method1(py, "send", (value.clone_ref(py),)),
                Resume::Throw(args) => {
                    current
                        .bind(py)
                        .call_method("throw", args.bind(py).clone(), None)
                        .map(Bound::unbind)
                }
            };
            match outcome {
                Ok(yielded) => return Ok(Some(yielded)),
                Err(err) => {
                    let handler = state
                        .handlers
                        .as_ref()
                        .and_then(|h| h.get(state.index))
                        .map(|h| h.clone_ref(py));
                    state.current = None;
                    state.index += 1;
                    if !err.is_instance_of::<PyStopIteration>(py) {
                        if !err.is_instance_of::<PyException>(py) {
                            state.finished = true;
                            return Err(err);
                        }
                        isolate(py, &state.name, handler.as_ref(), err);
                    }
                }
            }
        } else if let Resume::Throw(args) = &resume {
            state.finished = true;
            return Err(thrown(args.bind(py)));
        }

        loop {
            let handler = state
                .handlers
                .as_ref()
                .and_then(|h| h.get(state.index))
                .map(|h| h.clone_ref(py));
            let Some(handler) = handler else {
                state.finished = true;
                return Ok(None);
            };
            let result = match handler.call1(py, (state.payload.clone_ref(py),)) {
                Ok(result) => result,
                Err(err) => {
                    state.index += 1;
                    if !err.is_instance_of::<PyException>(py) {
                        state.finished = true;
                        return Err(err);
                    }
                    isolate(py, &state.name, Some(&handler), err);
                    continue;
                }
            };
            match is_awaitable(py, &result) {
                Ok(false) => {
                    state.index += 1;
                    continue;
                }
                Ok(true) => {}
                Err(err) => {
                    state.finished = true;
                    return Err(err);
                }
            }
            let iterator = match result.bind(py).call_method0("__await__") {
                Ok(iterator) => iterator.unbind(),
                Err(err) => {
                    state.index += 1;
                    if !err.is_instance_of::<PyException>(py) {
                        state.finished = true;
                        return Err(err);
                    }
                    isolate(py, &state.name, Some(&handler), err);
                    continue;
                }
            };
            match iterator.call_method1(py, "send", (py.None(),)) {
                Ok(yielded) => {
                    // The handler suspended, so this fan-out suspends with it
                    // and resumes into the same place on the next step.
                    state.current = Some(iterator);
                    return Ok(Some(yielded));
                }
                Err(err) => {
                    state.index += 1;
                    if !err.is_instance_of::<PyStopIteration>(py) {
                        if !err.is_instance_of::<PyException>(py) {
                            state.finished = true;
                            return Err(err);
                        }
                        isolate(py, &state.name, Some(&handler), err);
                    }
                    continue;
                }
            }
        }
    }
}

#[pymethods]
impl EventFanout {
    fn __await__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.drive(py, Resume::Send(py.None()))
    }

    fn send(&self, py: Python<'_>, value: Py<PyAny>) -> PyResult<Py<PyAny>> {
        match self.drive(py, Resume::Send(value))? {
            Some(yielded) => Ok(yielded),
            None => Err(PyStopIteration::new_err(py.None())),
        }
    }

    #[pyo3(signature = (*args))]
    fn throw(&self, py: Python<'_>, args: Py<PyTuple>) -> PyResult<Py<PyAny>> {
        match self.drive(py, Resume::Throw(args))? {
            Some(yielded) => Ok(yielded),
            None => Err(PyStopIteration::new_err(py.None())),
        }
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        let mut state = self.state.lock().expect("fan-out state");
        if let Some(current) = state.current.take()
            && current.bind(py).hasattr("close")?
        {
            let _ = current.call_method0(py, "close");
        }
        state.finished = true;
        Ok(())
    }
}

/// In-process typed pub/sub. Async-safe within one pod.
///
/// Cross-pod fan-out is not this class; that is `IEventStream`.
#[pyclass(frozen, subclass, name = "EventBus", module = "protocore.events")]
pub(crate) struct PyEventBus {
    subs: Mutex<Subscriptions<Py<PyAny>>>,
}

#[pymethods]
impl PyEventBus {
    #[new]
    fn new() -> Self {
        Self {
            subs: Mutex::new(Subscriptions::new()),
        }
    }

    /// Register a handler. Synchronous, so it is safe before the loop starts.
    fn subscribe(&self, name: Bound<'_, PyAny>, handler: Py<PyAny>) -> PyResult<()> {
        let name = event_name(&name)?;
        self.subs
            .lock()
            .expect("subscription table")
            .subscribe(&name, handler);
        Ok(())
    }

    /// Remove a handler. Reports whether one was removed.
    fn unsubscribe(
        &self,
        py: Python<'_>,
        name: Bound<'_, PyAny>,
        handler: Py<PyAny>,
    ) -> PyResult<bool> {
        let name = event_name(&name)?;
        let target = handler.bind(py);
        let mut comparison: PyResult<()> = Ok(());
        let removed = self
            .subs
            .lock()
            .expect("subscription table")
            .unsubscribe(&name, |registered| {
                if comparison.is_err() {
                    return false;
                }
                let registered = registered.bind(py);
                if registered.is(target) {
                    return true;
                }
                match registered.eq(target) {
                    Ok(equal) => equal,
                    Err(err) => {
                        comparison = Err(err);
                        false
                    }
                }
            });
        comparison?;
        Ok(removed)
    }

    /// Fan out to every registered handler; a handler's error is isolated.
    fn publish(
        slf: Py<Self>,
        py: Python<'_>,
        name: Bound<'_, PyAny>,
        payload: Py<PyAny>,
    ) -> PyResult<Py<EventFanout>> {
        let name = event_name(&name)?;
        Py::new(
            py,
            EventFanout {
                state: Mutex::new(FanoutState {
                    name,
                    payload,
                    bus: slf,
                    handlers: None,
                    index: 0,
                    current: None,
                    finished: false,
                }),
            },
        )
    }

    /// Return the number of subscribers for an event name.
    fn subscriber_count(&self, name: Bound<'_, PyAny>) -> PyResult<usize> {
        let name = event_name(&name)?;
        Ok(self
            .subs
            .lock()
            .expect("subscription table")
            .subscriber_count(&name))
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(parent, "events", "protocore._native.events")?;
    m.add_class::<PyEventBus>()?;
    m.add_class::<EventFanout>()?;
    Ok(())
}
