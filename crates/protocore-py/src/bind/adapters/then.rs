// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A native coroutine written as a chain of steps, each of which may await
//! a host awaitable.
//!
//! An `async def` of the reference that awaits other awaitables between
//! plain steps becomes [`Next`] values: [`Next::Await`] names the awaitable
//! and the step that takes its outcome (its value, or what it raised -
//! so a step can `try`/`except` around an await), [`Next::Done`] ends the
//! coroutine. The awaitable is driven by delegating to its `__await__`, so
//! the host's task drives it, and a cancellation thrown into the coroutine
//! is thrown into the awaitable being waited on, as `await` does.

use pyo3::prelude::*;

use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};
use crate::bind::providers::support::{Delegated, delegate};

/// The step after an await: gets its outcome.
pub(crate) type Then =
    Box<dyn FnOnce(Python<'_>, PyResult<Py<PyAny>>) -> PyResult<Next> + Send + Sync>;

/// What a step does next.
pub(crate) enum Next {
    /// `await awaitable`, then the step.
    Await(Py<PyAny>, Then),
    /// `return value`.
    Done(Py<PyAny>),
}

impl Next {
    pub(crate) fn then(
        awaitable: Bound<'_, PyAny>,
        step: impl FnOnce(Python<'_>, PyResult<Py<PyAny>>) -> PyResult<Next> + Send + Sync + 'static,
    ) -> Next {
        Next::Await(awaitable.unbind(), Box::new(step))
    }

    pub(crate) fn done(value: Py<PyAny>) -> PyResult<Next> {
        Ok(Next::Done(value))
    }
}

enum State {
    Start(Box<dyn FnOnce(Python<'_>) -> PyResult<Next> + Send + Sync>),
    Waiting(Py<PyAny>, Then),
    Finished,
}

struct Chain {
    state: State,
}

impl Chain {
    /// Run plain steps until one awaits something not yet done.
    fn advance(&mut self, py: Python<'_>, mut next: PyResult<Next>) -> PyResult<Step> {
        loop {
            match next? {
                Next::Done(value) => {
                    self.state = State::Finished;
                    return Ok(Step::Return(value));
                }
                Next::Await(awaitable, then) => {
                    let iterator = match awaitable.bind(py).call_method0("__await__") {
                        Ok(iterator) => iterator.unbind(),
                        Err(error) => {
                            next = then(py, Err(error));
                            continue;
                        }
                    };
                    match delegate(py, &iterator, Input::Send(py.None().into_bound(py))) {
                        Ok(Delegated::Yield(value)) => {
                            self.state = State::Waiting(iterator, then);
                            return Ok(Step::Yield(value));
                        }
                        Ok(Delegated::Return(value)) => next = then(py, Ok(value)),
                        Err(error) => next = then(py, Err(error)),
                    }
                }
            }
        }
    }
}

impl Body for Chain {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match std::mem::replace(&mut self.state, State::Finished) {
            State::Start(first) => {
                if let Input::Throw(error) = input {
                    return Err(error);
                }
                let next = first(py);
                self.advance(py, next)
            }
            State::Waiting(iterator, then) => match delegate(py, &iterator, input) {
                Ok(Delegated::Yield(value)) => {
                    self.state = State::Waiting(iterator, then);
                    Ok(Step::Yield(value))
                }
                Ok(Delegated::Return(value)) => {
                    let next = then(py, Ok(value));
                    self.advance(py, next)
                }
                Err(error) => {
                    let next = then(py, Err(error));
                    self.advance(py, next)
                }
            },
            State::Finished => Err(pyo3::exceptions::PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        if let State::Waiting(iterator, _) = std::mem::replace(&mut self.state, State::Finished) {
            iterator.bind(py).call_method0("close")?;
        }
        Ok(())
    }
}

/// A coroutine that runs `first` on its first step and goes on as the
/// steps say.
pub(crate) fn coroutine(
    py: Python<'_>,
    qualname: &'static str,
    first: impl FnOnce(Python<'_>) -> PyResult<Next> + Send + Sync + 'static,
) -> PyResult<Py<PyAny>> {
    let body = Chain {
        state: State::Start(Box::new(first)),
    };
    Ok(NativeCoroutine::new(py, qualname, body)?.into_any())
}
