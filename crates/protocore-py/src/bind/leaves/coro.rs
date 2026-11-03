// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A native coroutine object for the leaf modules' `async def`s.
//!
//! The reference's `EventBus.publish`, `SubagentTreeBudget.acquire` and the
//! permit's three methods are coroutines a host awaits on its own event
//! loop. [`NativeCoroutine`] is that object for a native body: it has
//! `send`, `throw`, `close` and `__await__`, is registered as a
//! `collections.abc.Coroutine` (so `asyncio.create_task` and `gather`
//! accept it), runs nothing until it is first sent to (as a coroutine
//! does), and ends with `StopIteration(value)`.
//!
//! A body suspends by yielding an `asyncio.Future` marked
//! `_asyncio_future_blocking`, exactly what `Future.__await__` hands a task;
//! [`loop_future`] makes one and [`FutureWaker`] completes it from a native
//! wake on any thread, through the loop when the waking thread is not the
//! loop's. The binding's own runtime (the bridge) drives the native turn;
//! this is only for the leaf objects a host awaits directly.

use std::sync::Arc;
use std::task::Wake;

use pyo3::exceptions::{PyBaseException, PyRuntimeError, PyStopIteration};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyType;

/// What one step of a body did.
pub(crate) enum Step {
    /// Suspend, handing the task this object (an awaitable's yield).
    Yield(Py<PyAny>),
    /// Finish with this value.
    Return(Py<PyAny>),
}

/// What resumes a body.
pub(crate) enum Input<'py> {
    Send(Bound<'py, PyAny>),
    Throw(PyErr),
}

/// The native code of one coroutine.
pub(crate) trait Body: Send + Sync + 'static {
    /// Run until the next suspension or the end.
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step>;

    /// The coroutine is closed while suspended: leave whatever it waits on.
    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        let _ = py;
        Ok(())
    }
}

/// A coroutine whose body is native.
#[pyclass(name = "coroutine", module = "protocore._rs")]
pub(crate) struct NativeCoroutine {
    body: Option<Box<dyn Body>>,
    qualname: &'static str,
}

impl NativeCoroutine {
    pub(crate) fn new(
        py: Python<'_>,
        qualname: &'static str,
        body: impl Body,
    ) -> PyResult<Py<NativeCoroutine>> {
        Py::new(
            py,
            Self {
                body: Some(Box::new(body)),
                qualname,
            },
        )
    }

    fn resume(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Py<PyAny>> {
        let Some(body) = self.body.as_mut() else {
            return match input {
                Input::Throw(error) => Err(error),
                Input::Send(_) => Err(PyRuntimeError::new_err(
                    "cannot reuse already awaited coroutine",
                )),
            };
        };
        match body.step(py, input) {
            Ok(Step::Yield(value)) => Ok(value),
            Ok(Step::Return(value)) => {
                self.body = None;
                Err(PyStopIteration::new_err((value,)))
            }
            Err(error) => {
                self.body = None;
                Err(error)
            }
        }
    }
}

/// The exception a `throw(typ, val, tb)` call means.
fn thrown(
    py: Python<'_>,
    typ: &Bound<'_, PyAny>,
    val: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyErr> {
    if typ.is_instance_of::<PyBaseException>() {
        return Ok(PyErr::from_value(typ.clone()));
    }
    let Ok(class) = typ.cast::<PyType>() else {
        return Err(pyo3::exceptions::PyTypeError::new_err(
            "exceptions must be classes or instances deriving from BaseException, not ".to_string()
                + &typ.get_type().name()?.to_string(),
        ));
    };
    let value = match val {
        Some(v) if v.is_instance(class)? => v.clone(),
        Some(v) if !v.is_none() => class.call1((v,))?,
        _ => class.call0()?,
    };
    let _ = py;
    Ok(PyErr::from_value(value))
}

#[pymethods]
impl NativeCoroutine {
    fn __await__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.resume(py, Input::Send(py.None().into_bound(py)))
    }

    fn send(&mut self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.resume(py, Input::Send(value))
    }

    #[pyo3(signature = (typ, val=None, tb=None))]
    fn throw(
        &mut self,
        py: Python<'_>,
        typ: Bound<'_, PyAny>,
        val: Option<Bound<'_, PyAny>>,
        tb: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tb;
        let error = thrown(py, &typ, val.as_ref())?;
        self.resume(py, Input::Throw(error))
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        match self.body.take() {
            Some(mut body) => body.close(py),
            None => Ok(()),
        }
    }

    #[getter]
    fn __qualname__(&self) -> &'static str {
        self.qualname
    }

    fn __repr__(&self) -> String {
        format!("<coroutine object {}>", self.qualname)
    }
}

/// A body that does its work on the first send and finishes.
pub(crate) struct Ready<F>(Option<F>);

impl<F> Ready<F>
where
    F: FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + Sync + 'static,
{
    pub(crate) fn new(work: F) -> Self {
        Self(Some(work))
    }
}

impl<F> Body for Ready<F>
where
    F: FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + Sync + 'static,
{
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        if let Input::Throw(error) = input {
            return Err(error);
        }
        match self.0.take() {
            Some(work) => work(py).map(Step::Return),
            None => Err(PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
        }
    }
}

/// A fresh future of the running loop, marked for a task to wait on, and
/// the loop.
pub(crate) fn loop_future(py: Python<'_>) -> PyResult<(Py<PyAny>, Py<PyAny>)> {
    let event_loop = py.import("asyncio")?.call_method0("get_running_loop")?;
    let future = event_loop.call_method0("create_future")?;
    future.setattr("_asyncio_future_blocking", true)?;
    Ok((future.unbind(), event_loop.unbind()))
}

static RESOLVE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// Complete `future` with `None` unless it is done already (cancelled while
/// the wake was on its way).
#[pyfunction]
fn _resolve_future(future: &Bound<'_, PyAny>) -> PyResult<()> {
    if !future.call_method0("done")?.is_truthy()? {
        future.call_method1("set_result", (future.py().None(),))?;
    }
    Ok(())
}

/// Completes a loop future when a native wait is woken.
pub(crate) struct FutureWaker {
    pub(crate) future: Py<PyAny>,
    pub(crate) event_loop: Py<PyAny>,
}

impl Wake for FutureWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        crate::rt::gil::py_enter(|py| {
            let done = (|| -> PyResult<()> {
                let future = self.future.bind(py);
                let running = py.import("asyncio")?.call_method0("_get_running_loop")?;
                if running.is(self.event_loop.bind(py)) {
                    // On the loop's own thread a release completes the
                    // waiter's future at once, as asyncio's semaphore does.
                    return _resolve_future(future);
                }
                let resolve = RESOLVE.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
                    Ok(wrap_pyfunction!(_resolve_future, py)?.into_any().unbind())
                })?;
                self.event_loop
                    .bind(py)
                    .call_method1("call_soon_threadsafe", (resolve.bind(py), future))?;
                Ok(())
            })();
            // A loop that closed under a waiter has nobody left to wake.
            if let Err(error) = done {
                error.write_unraisable(py, None);
            }
        });
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let class = py.get_type::<NativeCoroutine>();
    py.import("collections.abc")?
        .getattr("Coroutine")?
        .call_method1("register", (class,))?;
    Ok(())
}
