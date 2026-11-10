// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A coroutine body written as steps, for the built-in tools whose
//! `invoke` awaits the host's objects.
//!
//! A tool's `async def invoke` runs Python code, waits on a store or a
//! policy of the host, and goes on with what they answered. A [`Script`] is
//! that shape: a first step that runs until the first wait, and for every
//! wait a continuation that gets the awaitable's value or the exception it
//! ended with. The awaitable is driven the way `await` drives it: its
//! `__await__` iterator is sent to, thrown into and closed, and what it
//! yields is handed to the task that awaits the coroutine.

use pyo3::exceptions::{PyStopIteration, PyTypeError};
use pyo3::prelude::*;

use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};

/// What a step decided.
pub(crate) enum Next {
    /// The coroutine returns this.
    Done(Py<PyAny>),
    /// Wait on this awaitable (or on the error making it raised), then run
    /// the continuation with the value or the exception.
    Await(PyResult<Py<PyAny>>, Cont),
}

/// What runs when a wait ends.
pub(crate) type Cont =
    Box<dyn for<'py> FnOnce(Python<'py>, PyResult<Py<PyAny>>) -> PyResult<Next> + Send + Sync>;

type Start = Box<dyn for<'py> FnOnce(Python<'py>) -> PyResult<Next> + Send + Sync>;

/// The iterator an awaitable's `__await__` gave.
struct Awaiting(Py<PyAny>);

enum Resumed {
    Yield(Py<PyAny>),
    Done(Py<PyAny>),
}

impl Awaiting {
    fn start(awaitable: &Bound<'_, PyAny>) -> PyResult<(Self, Resumed)> {
        let py = awaitable.py();
        if !awaitable.hasattr("__await__")? {
            return Err(PyTypeError::new_err(format!(
                "object {} can't be used in 'await' expression",
                awaitable.get_type().name()?
            )));
        }
        let this = Self(awaitable.call_method0("__await__")?.unbind());
        let first = this.resume(py, Input::Send(py.None().into_bound(py)))?;
        Ok((this, first))
    }

    fn resume(&self, py: Python<'_>, input: Input<'_>) -> PyResult<Resumed> {
        let it = self.0.bind(py);
        let step = match input {
            Input::Send(value) => it.call_method1("send", (value,)),
            Input::Throw(error) => it.call_method1("throw", (error.value(py),)),
        };
        match step {
            Ok(value) => Ok(Resumed::Yield(value.unbind())),
            Err(error) if error.is_instance_of::<PyStopIteration>(py) => {
                Ok(Resumed::Done(error.value(py).getattr("value")?.unbind()))
            }
            Err(error) => Err(error),
        }
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        let it = self.0.bind(py);
        if it.hasattr("close")? {
            it.call_method0("close")?;
        }
        Ok(())
    }
}

/// The body of a coroutine made of steps.
pub(crate) struct Script {
    start: Option<Start>,
    waiting: Option<(Awaiting, Cont)>,
}

impl Script {
    /// A coroutine named `qualname` whose first step is `start`; nothing
    /// runs until it is first sent to.
    pub(crate) fn coroutine(
        py: Python<'_>,
        qualname: &'static str,
        start: impl for<'py> FnOnce(Python<'py>) -> PyResult<Next> + Send + Sync + 'static,
    ) -> PyResult<Py<PyAny>> {
        let body = Self {
            start: Some(Box::new(start)),
            waiting: None,
        };
        Ok(NativeCoroutine::new(py, qualname, body)?.into_any())
    }

    fn run(&mut self, py: Python<'_>, mut next: Next) -> PyResult<Step> {
        loop {
            match next {
                Next::Done(value) => return Ok(Step::Return(value)),
                Next::Await(awaitable, cont) => {
                    let started =
                        awaitable.and_then(|awaitable| Awaiting::start(awaitable.bind(py)));
                    match started {
                        Ok((awaiting, Resumed::Yield(value))) => {
                            self.waiting = Some((awaiting, cont));
                            return Ok(Step::Yield(value));
                        }
                        Ok((_, Resumed::Done(value))) => next = cont(py, Ok(value))?,
                        Err(error) => next = cont(py, Err(error))?,
                    }
                }
            }
        }
    }
}

impl Body for Script {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        if let Some(start) = self.start.take() {
            if let Input::Throw(error) = input {
                return Err(error);
            }
            let next = start(py)?;
            return self.run(py, next);
        }
        let Some((awaiting, cont)) = self.waiting.take() else {
            return Err(pyo3::exceptions::PyRuntimeError::new_err(
                "coroutine has nothing to resume",
            ));
        };
        match awaiting.resume(py, input) {
            Ok(Resumed::Yield(value)) => {
                self.waiting = Some((awaiting, cont));
                Ok(Step::Yield(value))
            }
            Ok(Resumed::Done(value)) => {
                let next = cont(py, Ok(value))?;
                self.run(py, next)
            }
            Err(error) => {
                let next = cont(py, Err(error))?;
                self.run(py, next)
            }
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        self.start = None;
        match self.waiting.take() {
            Some((awaiting, _)) => awaiting.close(py),
            None => Ok(()),
        }
    }
}
