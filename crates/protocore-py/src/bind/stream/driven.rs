// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A native coroutine whose body awaits host awaitables one after another.
//!
//! The reference's `async def`s of this area that a host awaits directly
//! (`resilient_transport_call`, the retry budget's methods, the delta
//! bridge's `__anext__`) await other awaitables and decide between the
//! awaits. [`Machine`] is that body: it asks for an awaitable
//! ([`Next::Await`]) or finishes ([`Next::Return`]), and is resumed with the
//! awaitable's value or exception. [`Driven`] delegates to the awaitable the
//! way `await` (`yield from`) does: what it yields goes to the task, what
//! the task sends or throws goes to it, so the coroutine suspends exactly
//! where the reference's does and nowhere else - every step runs in the
//! awaiting task, on the loop's thread.

use pyo3::exceptions::{PyRuntimeError, PyStopIteration, PyTypeError};
use pyo3::prelude::*;

use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};

/// What a [`Machine`] asks for next.
pub(crate) enum Next {
    /// `await` this object.
    Await(Py<PyAny>),
    /// Finish with this value.
    Return(Py<PyAny>),
}

/// The decisions of one coroutine between its awaits.
pub(crate) trait Machine: Send + Sync + 'static {
    /// The coroutine's first step.
    fn start(&mut self, py: Python<'_>) -> PyResult<Next>;

    /// The awaited object finished with `result`.
    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next>;
}

/// The iterator `await obj` drives: `obj.__await__()`, or the `TypeError`
/// the interpreter raises for an object that is not awaitable.
fn await_iter<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    match obj.get_type().getattr("__await__") {
        Ok(method) => method.call1((obj,)),
        Err(_) => {
            let name = obj.get_type().name()?;
            // The interpreter's wording, which 3.14 changed.
            let message = if obj.py().version_info() >= (3, 14) {
                format!("'{name}' object can't be awaited")
            } else {
                format!("object {name} can't be used in 'await' expression")
            };
            Err(PyTypeError::new_err(message))
        }
    }
}

/// One step of the delegated iterator.
enum Delegated {
    Yielded(Py<PyAny>),
    Finished(PyResult<Py<PyAny>>),
}

fn delegate(py: Python<'_>, it: &Bound<'_, PyAny>, input: Input<'_>) -> PyResult<Delegated> {
    let step = match input {
        Input::Send(value) => {
            if value.is_none() || !it.hasattr("send")? {
                it.call_method0("__next__")
            } else {
                it.call_method1("send", (value,))
            }
        }
        Input::Throw(error) => {
            if it.hasattr("throw")? {
                it.call_method1("throw", (error.value(py),))
            } else {
                return Ok(Delegated::Finished(Err(error)));
            }
        }
    };
    Ok(match step {
        Ok(value) => Delegated::Yielded(value.unbind()),
        Err(error) if error.is_instance_of::<PyStopIteration>(py) => {
            Delegated::Finished(Ok(error.value(py).getattr("value")?.unbind()))
        }
        Err(error) => Delegated::Finished(Err(error)),
    })
}

/// A [`Body`] that runs a [`Machine`], delegating to what it awaits.
pub(crate) struct Driven<M: Machine> {
    machine: M,
    inner: Option<Py<PyAny>>,
    started: bool,
    done: bool,
}

impl<M: Machine> Driven<M> {
    pub(crate) fn new(machine: M) -> Self {
        Self {
            machine,
            inner: None,
            started: false,
            done: false,
        }
    }

    /// Follow the machine until it suspends on an awaitable or ends.
    fn run(&mut self, py: Python<'_>, mut next: PyResult<Next>) -> PyResult<Step> {
        loop {
            match next {
                Err(error) => {
                    self.done = true;
                    return Err(error);
                }
                Ok(Next::Return(value)) => {
                    self.done = true;
                    return Ok(Step::Return(value));
                }
                Ok(Next::Await(awaitable)) => {
                    let it = match await_iter(awaitable.bind(py)) {
                        Ok(it) => it,
                        Err(error) => {
                            next = self.machine.resume(py, Err(error));
                            continue;
                        }
                    };
                    match delegate(py, &it, Input::Send(py.None().into_bound(py))) {
                        Ok(Delegated::Yielded(value)) => {
                            self.inner = Some(it.unbind());
                            return Ok(Step::Yield(value));
                        }
                        Ok(Delegated::Finished(result)) => {
                            next = self.machine.resume(py, result);
                        }
                        Err(error) => {
                            next = self.machine.resume(py, Err(error));
                        }
                    }
                }
            }
        }
    }
}

impl<M: Machine> Body for Driven<M> {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        if self.done {
            return match input {
                Input::Throw(error) => Err(error),
                Input::Send(_) => Err(PyRuntimeError::new_err(
                    "cannot reuse already awaited coroutine",
                )),
            };
        }
        if !self.started {
            self.started = true;
            if let Input::Throw(error) = input {
                // Thrown before its first step: nothing of the body runs.
                self.done = true;
                return Err(error);
            }
            let next = self.machine.start(py);
            return self.run(py, next);
        }
        let Some(it) = self.inner.take() else {
            self.done = true;
            return Err(PyRuntimeError::new_err(
                "coroutine resumed while not suspended",
            ));
        };
        let it = it.into_bound(py);
        let next = match delegate(py, &it, input) {
            Ok(Delegated::Yielded(value)) => {
                self.inner = Some(it.unbind());
                return Ok(Step::Yield(value));
            }
            Ok(Delegated::Finished(result)) => self.machine.resume(py, result),
            Err(error) => self.machine.resume(py, Err(error)),
        };
        self.run(py, next)
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        self.done = true;
        if let Some(it) = self.inner.take() {
            let it = it.into_bound(py);
            if it.hasattr("close")? {
                it.call_method0("close")?;
            }
        }
        Ok(())
    }
}

/// The coroutine object of `machine`, named `qualname`.
pub(crate) fn coroutine<M: Machine>(
    py: Python<'_>,
    qualname: &'static str,
    machine: M,
) -> PyResult<Py<NativeCoroutine>> {
    NativeCoroutine::new(py, qualname, Driven::new(machine))
}
