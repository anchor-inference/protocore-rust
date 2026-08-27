// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Driving a native future from a Python `await`.
//!
//! The runtime's asynchronous entry points are Rust futures, and a Python
//! caller reaches them through `await`. `await` drives an iterator: it sends a
//! value in, takes whatever comes back out, and stops on `StopIteration`. So
//! the bridge here polls the Rust future on every step of that iterator and
//! passes each suspension straight through.
//!
//! When the Rust side needs to await something Python owns — a host's blob
//! store, a host's provider — [`await_py`] steps that object's own awaitable
//! one send at a time and parks whatever it yields in the shared slot. The
//! driver hands that value to the event loop, and the next resume goes back
//! into the same place. The event loop is the Python one throughout; nothing
//! here starts a second one, and nothing here blocks it.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use pyo3::exceptions::{PyBaseException, PyStopAsyncIteration, PyStopIteration, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyModule, PyTuple};

/// How a suspended driver was resumed: a value sent in, or an error thrown in.
pub(crate) enum Resume {
    Send(Py<PyAny>),
    Throw(Py<PyTuple>),
}

/// The one-slot channel between the driver and whatever it suspended inside.
#[derive(Default)]
pub(crate) struct Channel {
    resume: Option<Resume>,
    yielded: Option<Py<PyAny>>,
}

pub(crate) type Shared = Arc<Mutex<Channel>>;

pub(crate) fn shared() -> Shared {
    Arc::new(Mutex::new(Channel::default()))
}

/// Rebuild the exception a caller threw into the driver.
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

/// Await something Python owns from inside a native future.
pub(crate) fn await_py(shared: &Shared, awaitable: Py<PyAny>) -> AwaitPy {
    AwaitPy {
        shared: shared.clone(),
        awaitable: Some(awaitable),
        iterator: None,
    }
}

/// The future [`await_py`] hands back.
pub(crate) struct AwaitPy {
    shared: Shared,
    awaitable: Option<Py<PyAny>>,
    iterator: Option<Py<PyAny>>,
}

impl Future for AwaitPy {
    type Output = PyResult<Py<PyAny>>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        Python::attach(|py| {
            if this.iterator.is_none() {
                let awaitable = this
                    .awaitable
                    .take()
                    .expect("an awaited object is taken exactly once");
                match awaitable.bind(py).call_method0("__await__") {
                    Ok(iterator) => this.iterator = Some(iterator.unbind()),
                    Err(err) => return Poll::Ready(Err(err)),
                }
            }
            let iterator = this.iterator.as_ref().expect("iterator");
            let resume = this.shared.lock().expect("resume slot").resume.take();
            let stepped = match resume {
                Some(Resume::Throw(args)) => iterator
                    .bind(py)
                    .call_method("throw", args.bind(py).clone(), None)
                    .map(Bound::unbind),
                Some(Resume::Send(value)) => iterator.call_method1(py, "send", (value,)),
                None => iterator.call_method1(py, "send", (py.None(),)),
            };
            match stepped {
                Ok(yielded) => {
                    this.shared.lock().expect("yield slot").yielded = Some(yielded);
                    Poll::Pending
                }
                Err(err) if err.is_instance_of::<PyStopIteration>(py) => {
                    let value = err
                        .value(py)
                        .getattr("value")
                        .map(Bound::unbind)
                        .unwrap_or_else(|_| py.None());
                    Poll::Ready(Ok(value))
                }
                Err(err) => Poll::Ready(Err(err)),
            }
        })
    }
}

type Driven = Pin<Box<dyn Future<Output = PyResult<Py<PyAny>>> + Send>>;

struct DriverState {
    future: Option<Driven>,
    shared: Shared,
}

/// The awaitable a native asynchronous entry point returns.
#[pyclass(frozen, name = "_NativeCoroutine", module = "protocore._native.coroutine")]
pub(crate) struct NativeCoroutine {
    state: Mutex<DriverState>,
}

impl NativeCoroutine {
    /// Wrap a native future so a Python caller can `await` it.
    pub(crate) fn spawn<F>(py: Python<'_>, shared: Shared, future: F) -> PyResult<Py<Self>>
    where
        F: Future<Output = PyResult<Py<PyAny>>> + Send + 'static,
    {
        Py::new(
            py,
            Self {
                state: Mutex::new(DriverState {
                    future: Some(Box::pin(future)),
                    shared,
                }),
            },
        )
    }

    fn step(&self, py: Python<'_>, resume: Resume) -> PyResult<Option<Py<PyAny>>> {
        let mut state = self.state.lock().expect("driver state");
        if state.future.is_none() {
            return match resume {
                Resume::Throw(args) => Err(thrown(args.bind(py))),
                Resume::Send(_) => Ok(None),
            };
        }
        state.shared.lock().expect("resume slot").resume = Some(resume);
        let waker = Waker::noop().clone();
        let mut context = Context::from_waker(&waker);
        let polled = state
            .future
            .as_mut()
            .expect("a live future")
            .as_mut()
            .poll(&mut context);
        match polled {
            Poll::Pending => {
                let yielded = state.shared.lock().expect("yield slot").yielded.take();
                Ok(Some(yielded.unwrap_or_else(|| py.None())))
            }
            Poll::Ready(outcome) => {
                state.future = None;
                match outcome {
                    Ok(value) => Err(PyStopIteration::new_err(value)),
                    Err(err) => Err(err),
                }
            }
        }
    }
}

#[pymethods]
impl NativeCoroutine {
    fn __await__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.step(py, Resume::Send(py.None()))
    }

    fn send(&self, py: Python<'_>, value: Py<PyAny>) -> PyResult<Py<PyAny>> {
        match self.step(py, Resume::Send(value))? {
            Some(yielded) => Ok(yielded),
            None => Err(PyStopIteration::new_err(py.None())),
        }
    }

    #[pyo3(signature = (*args))]
    fn throw(&self, py: Python<'_>, args: Py<PyTuple>) -> PyResult<Py<PyAny>> {
        match self.step(py, Resume::Throw(args))? {
            Some(yielded) => Ok(yielded),
            None => Err(PyStopIteration::new_err(py.None())),
        }
    }

    fn close(&self) {
        self.state.lock().expect("driver state").future = None;
    }
}

/// An awaitable whose answer is already known.
///
/// The in-memory adapters compute their results without suspending, so the
/// awaitable they hand back finishes on its first step rather than parking the
/// event loop for no reason.
#[pyclass(frozen, name = "_Settled", module = "protocore._native.coroutine")]
pub(crate) struct Settled {
    outcome: Mutex<Option<PyResult<Py<PyAny>>>>,
}

impl Settled {
    pub(crate) fn value(py: Python<'_>, value: Py<PyAny>) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                outcome: Mutex::new(Some(Ok(value))),
            },
        )
    }

    pub(crate) fn error(py: Python<'_>, err: PyErr) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                outcome: Mutex::new(Some(Err(err))),
            },
        )
    }

    fn take(&self, py: Python<'_>) -> PyErr {
        match self.outcome.lock().expect("settled outcome").take() {
            Some(Ok(value)) => PyStopIteration::new_err(value),
            Some(Err(err)) => err,
            None => PyStopIteration::new_err(py.None()),
        }
    }
}

#[pymethods]
impl Settled {
    fn __await__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Err(self.take(py))
    }

    #[pyo3(signature = (_value=None))]
    fn send(&self, py: Python<'_>, _value: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
        Err(self.take(py))
    }

    #[pyo3(signature = (*args))]
    fn throw(&self, py: Python<'_>, args: Py<PyTuple>) -> PyResult<Py<PyAny>> {
        let _ = self.outcome.lock().expect("settled outcome").take();
        Err(thrown(args.bind(py)))
    }

    fn close(&self) {
        let _ = self.outcome.lock().expect("settled outcome").take();
    }
}

/// An asynchronous iterator over a sequence that is already in hand.
#[pyclass(frozen, name = "_SettledStream", module = "protocore._native.coroutine")]
pub(crate) struct SettledStream {
    items: Mutex<std::collections::VecDeque<Py<PyAny>>>,
}

impl SettledStream {
    pub(crate) fn new(py: Python<'_>, items: Vec<Py<PyAny>>) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                items: Mutex::new(items.into()),
            },
        )
    }
}

#[pymethods]
impl SettledStream {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__(&self, py: Python<'_>) -> PyResult<Py<Settled>> {
        match self.items.lock().expect("stream items").pop_front() {
            Some(item) => Settled::value(py, item),
            None => Settled::error(py, PyStopAsyncIteration::new_err(())),
        }
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(parent, "coroutine", "protocore._native.coroutine")?;
    m.add_class::<NativeCoroutine>()?;
    m.add_class::<Settled>()?;
    m.add_class::<SettledStream>()?;
    Ok(())
}
