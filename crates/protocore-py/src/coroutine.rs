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
///
/// `yielded` carries a suspension that belongs to the caller's event loop.
/// `item` carries a value a native asynchronous generator produced, which stops
/// one step of `async for` instead of parking it.
#[derive(Default)]
pub(crate) struct Channel {
    resume: Option<Resume>,
    yielded: Option<Py<PyAny>>,
    item: Option<Py<PyAny>>,
}

pub(crate) type Shared = Arc<Mutex<Channel>>;

pub(crate) fn shared() -> Shared {
    Arc::new(Mutex::new(Channel::default()))
}

/// End one step with the value it produced.
///
/// The value is carried as a single argument on purpose. Handing the object
/// straight to the exception lets the interpreter read a value that happens to
/// be a tuple as the exception's own argument list, so a coroutine returning a
/// pair would hand its caller only the first half of it.
fn finished(value: Py<PyAny>) -> PyErr {
    PyStopIteration::new_err((value,))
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

/// Produce one item from a native asynchronous generator.
///
/// The item is parked in the shared slot and the future suspends once, so the
/// step of `async for` that is running ends with that item. The next step
/// resumes here and the generator body carries on — unless the caller threw
/// something in at that point, in which case it unwinds from here, which is
/// where a caller who threw at a yield expects it to unwind from.
pub(crate) fn emit(shared: &Shared, item: Py<PyAny>) -> Emit {
    Emit {
        shared: shared.clone(),
        item: Some(item),
    }
}

/// The future [`emit`] hands back.
pub(crate) struct Emit {
    shared: Shared,
    item: Option<Py<PyAny>>,
}

impl Future for Emit {
    type Output = PyResult<()>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Some(item) = this.item.take() {
            this.shared.lock().expect("item slot").item = Some(item);
            return Poll::Pending;
        }
        let resume = this.shared.lock().expect("resume slot").resume.take();
        match resume {
            Some(Resume::Throw(args)) => {
                Poll::Ready(Err(Python::attach(|py| thrown(args.bind(py)))))
            }
            _ => Poll::Ready(Ok(())),
        }
    }
}

type Driven = Pin<Box<dyn Future<Output = PyResult<Py<PyAny>>> + Send>>;

struct DriverState {
    future: Option<Driven>,
    shared: Shared,
}

/// The awaitable a native asynchronous entry point returns.
#[pyclass(
    frozen,
    name = "_NativeCoroutine",
    module = "protocore._native.coroutine"
)]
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

    /// The future is taken out of the cell for the duration of the poll, so
    /// nothing this step reaches back into can block on the lock that guards it.
    fn step(&self, py: Python<'_>, resume: Resume) -> PyResult<Option<Py<PyAny>>> {
        let (mut future, shared) = {
            let mut state = self.state.lock().expect("driver state");
            match state.future.take() {
                Some(future) => (future, state.shared.clone()),
                None => {
                    return match resume {
                        Resume::Throw(args) => Err(thrown(args.bind(py))),
                        Resume::Send(_) => Ok(None),
                    };
                }
            }
        };
        shared.lock().expect("resume slot").resume = Some(resume);
        let waker = Waker::noop().clone();
        let mut context = Context::from_waker(&waker);
        let polled = future.as_mut().poll(&mut context);
        match polled {
            Poll::Pending => {
                self.state.lock().expect("driver state").future = Some(future);
                let yielded = shared.lock().expect("yield slot").yielded.take();
                Ok(Some(yielded.unwrap_or_else(|| py.None())))
            }
            Poll::Ready(outcome) => match outcome {
                Ok(value) => Err(finished(value)),
                Err(err) => Err(err),
            },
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
            None => Err(finished(py.None())),
        }
    }

    #[pyo3(signature = (*args))]
    fn throw(&self, py: Python<'_>, args: Py<PyTuple>) -> PyResult<Py<PyAny>> {
        match self.step(py, Resume::Throw(args))? {
            Some(yielded) => Ok(yielded),
            None => Err(finished(py.None())),
        }
    }

    fn close(&self) {
        self.state.lock().expect("driver state").future = None;
    }
}

type Generating = Pin<Box<dyn Future<Output = PyResult<()>> + Send>>;

struct GeneratorState {
    future: Option<Generating>,
    shared: Shared,
}

/// The asynchronous iterator a native generating entry point returns.
///
/// `async for` asks it for one step at a time. Each step drives the same Rust
/// future until it either parks an item — which ends that step — or suspends
/// into something Python owns, which is handed straight to the caller's event
/// loop the way any other suspension is.
#[pyclass(
    frozen,
    name = "_NativeAsyncGenerator",
    module = "protocore._native.coroutine"
)]
pub(crate) struct NativeAsyncGenerator {
    state: Mutex<GeneratorState>,
}

impl NativeAsyncGenerator {
    /// Wrap a native future that emits items so a caller can `async for` it.
    pub(crate) fn spawn<F>(py: Python<'_>, shared: Shared, future: F) -> PyResult<Py<Self>>
    where
        F: Future<Output = PyResult<()>> + Send + 'static,
    {
        Py::new(
            py,
            Self {
                state: Mutex::new(GeneratorState {
                    future: Some(Box::pin(future)),
                    shared,
                }),
            },
        )
    }

    /// One step: an item ends it, a suspension is passed through, and the end
    /// of the generator raises `StopAsyncIteration`.
    ///
    /// The future is taken out of the cell for the duration of the poll, so
    /// nothing this step reaches back into can block on the lock that guards it.
    fn step(&self, py: Python<'_>, resume: Resume) -> PyResult<Py<PyAny>> {
        let (mut future, shared) = {
            let mut state = self.state.lock().expect("generator state");
            match state.future.take() {
                Some(future) => (future, state.shared.clone()),
                None => {
                    return Err(match resume {
                        Resume::Throw(args) => thrown(args.bind(py)),
                        Resume::Send(_) => PyStopAsyncIteration::new_err(()),
                    });
                }
            }
        };
        shared.lock().expect("resume slot").resume = Some(resume);
        let waker = Waker::noop().clone();
        let mut context = Context::from_waker(&waker);
        let polled = future.as_mut().poll(&mut context);
        match polled {
            Poll::Pending => {
                self.state.lock().expect("generator state").future = Some(future);
                let mut channel = shared.lock().expect("yield slot");
                if let Some(item) = channel.item.take() {
                    channel.yielded = None;
                    return Err(finished(item));
                }
                Ok(channel.yielded.take().unwrap_or_else(|| py.None()))
            }
            Poll::Ready(outcome) => match outcome {
                Ok(()) => Err(PyStopAsyncIteration::new_err(())),
                Err(err) => Err(err),
            },
        }
    }
}

#[pymethods]
impl NativeAsyncGenerator {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__(slf: PyRef<'_, Self>, py: Python<'_>) -> PyResult<Py<GeneratorStep>> {
        Py::new(
            py,
            GeneratorStep {
                generator: slf.into(),
            },
        )
    }

    /// Drop the generator without running the rest of it.
    fn aclose(&self, py: Python<'_>) -> PyResult<Py<Settled>> {
        self.state.lock().expect("generator state").future = None;
        Settled::value(py, py.None())
    }
}

/// One awaited step of a native asynchronous generator.
#[pyclass(
    frozen,
    name = "_NativeAsyncGeneratorStep",
    module = "protocore._native.coroutine"
)]
pub(crate) struct GeneratorStep {
    generator: Py<NativeAsyncGenerator>,
}

#[pymethods]
impl GeneratorStep {
    fn __await__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.generator.get().step(py, Resume::Send(py.None()))
    }

    fn send(&self, py: Python<'_>, value: Py<PyAny>) -> PyResult<Py<PyAny>> {
        self.generator.get().step(py, Resume::Send(value))
    }

    #[pyo3(signature = (*args))]
    fn throw(&self, py: Python<'_>, args: Py<PyTuple>) -> PyResult<Py<PyAny>> {
        self.generator.get().step(py, Resume::Throw(args))
    }

    fn close(&self) {}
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
            Some(Ok(value)) => finished(value),
            Some(Err(err)) => err,
            None => finished(py.None()),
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
#[pyclass(
    frozen,
    name = "_SettledStream",
    module = "protocore._native.coroutine"
)]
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
    m.add_class::<NativeAsyncGenerator>()?;
    m.add_class::<GeneratorStep>()?;
    m.add_class::<NativeCoroutine>()?;
    m.add_class::<Settled>()?;
    m.add_class::<SettledStream>()?;
    Ok(())
}
