// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `await x` inside a native coroutine body: the awaitable's iterator,
//! driven by the task the body's coroutine runs in.

use pyo3::prelude::*;

use crate::bind::leaves::coro::Input;

/// An awaitable being awaited.
pub(super) struct Awaiting(Py<PyAny>);

/// What resuming an [`Awaiting`] did.
pub(super) enum Resumed {
    /// It suspended: hand this to the task.
    Yield(Py<PyAny>),
    /// It finished with this value.
    Done(Py<PyAny>),
}

impl Awaiting {
    /// Start awaiting `awaitable` and run it to its first suspension.
    pub(super) fn start(awaitable: &Bound<'_, PyAny>) -> PyResult<(Self, Resumed)> {
        let py = awaitable.py();
        let this = Self(awaitable.call_method0("__await__")?.unbind());
        let first = this.resume(py, Input::Send(py.None().into_bound(py)))?;
        Ok((this, first))
    }

    /// Resume it with the task's value or exception.
    pub(super) fn resume(&self, py: Python<'_>, input: Input<'_>) -> PyResult<Resumed> {
        let it = self.0.bind(py);
        let step = match input {
            Input::Send(value) => it.call_method1("send", (value,)),
            Input::Throw(error) => it.call_method1("throw", (error.value(py),)),
        };
        match step {
            Ok(value) => Ok(Resumed::Yield(value.unbind())),
            Err(error) if error.is_instance_of::<pyo3::exceptions::PyStopIteration>(py) => {
                Ok(Resumed::Done(error.value(py).getattr("value")?.unbind()))
            }
            Err(error) => Err(error),
        }
    }

    /// Close it (the coroutine waiting on it was closed).
    pub(super) fn close(&self, py: Python<'_>) -> PyResult<()> {
        let it = self.0.bind(py);
        if it.hasattr("close")? {
            it.call_method0("close")?;
        }
        Ok(())
    }
}
