// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `TurnNext`: the trampoline the consuming task awaits.
//!
//! An awaitable that is its own iterator, with the coroutine protocol
//! (`send`, `throw`, `close`) asyncio's `Task` drives: `await turn.next()`
//! delegates to it. Each step runs [`super::turn_stream::step`] - on the
//! loop's thread, in the consumer's task - and maps the outcome: a future to
//! suspend on is yielded, an event or a coroutine's value is
//! `StopIteration(value)`, the end of the stream is `StopAsyncIteration`
//! (for `next()`) or `StopIteration(None)` (for `close()`).

use pyo3::exceptions::{PyBaseException, PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyType;

use super::turn_stream::{
    Mode, Outcome, Resume, TurnStream, abandon, step, stop_async_iteration, stop_iteration,
};

#[pyclass(module = "protocore.native", name = "TurnNext")]
pub(crate) struct TurnNext {
    stream: Py<TurnStream>,
    mode: Mode,
    started: bool,
    finished: bool,
}

crate::gc::gc_class!(TurnNext { traverse: [stream] });

impl TurnNext {
    pub(crate) fn make(stream: &Bound<'_, TurnStream>, mode: Mode) -> PyResult<Py<TurnNext>> {
        Py::new(
            stream.py(),
            TurnNext {
                stream: stream.clone().unbind(),
                mode,
                started: false,
                finished: false,
            },
        )
    }

    fn resume(&mut self, py: Python<'_>, how: Resume) -> PyResult<Py<PyAny>> {
        if self.finished {
            return Err(PyRuntimeError::new_err(
                "cannot reuse an already awaited native step",
            ));
        }
        let first = !self.started;
        self.started = true;
        let stream = self.stream.bind(py).clone();
        let outcome = step(&stream, self.mode, first, how);
        // Records native threads wrote outside a turn reach `logging` here,
        // on the loop's thread, before what the step hands the task.
        crate::log_bridge::drain_off_loop(py);
        match outcome {
            Outcome::Yield(fut) => Ok(fut),
            Outcome::Item(value) => {
                self.finished = true;
                Err(stop_iteration(value))
            }
            Outcome::End => {
                self.finished = true;
                match self.mode {
                    Mode::Next => Err(stop_async_iteration()),
                    Mode::Close | Mode::Await => Err(stop_iteration(py.None())),
                }
            }
            Outcome::Raise(err) => {
                self.finished = true;
                Err(err)
            }
        }
    }
}

/// The exception `throw(typ, val=None, tb=None)` was asked to throw.
fn thrown(py: Python<'_>, typ: &Bound<'_, PyAny>, val: Option<&Bound<'_, PyAny>>) -> PyErr {
    if typ.is_instance_of::<PyBaseException>() {
        return PyErr::from_value(typ.clone());
    }
    let Ok(cls) = typ.cast::<PyType>() else {
        return PyTypeError::new_err("throw() takes an exception or an exception class");
    };
    let made = match val {
        Some(v) if v.is_instance(cls).unwrap_or(false) => Ok(v.clone()),
        Some(v) if !v.is_none() => cls.call1((v,)),
        _ => cls.call0(),
    };
    match made {
        Ok(value) => PyErr::from_value(value),
        Err(err) => {
            let _ = py;
            err
        }
    }
}

#[pymethods]
impl TurnNext {
    fn __await__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.resume(py, Resume::Send)
    }

    /// `send(value)`: the value a future we yielded resolved with; the
    /// trampoline reads its state, not the value, except where it forwards
    /// the resumption into the host's coroutine.
    fn send(&mut self, py: Python<'_>, _value: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.resume(py, Resume::Send)
    }

    #[pyo3(signature = (typ, val=None, _tb=None))]
    fn throw(
        &mut self,
        py: Python<'_>,
        typ: &Bound<'_, PyAny>,
        val: Option<&Bound<'_, PyAny>>,
        _tb: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let err = thrown(py, typ, val);
        if !self.started {
            // Thrown before the first step: nothing ran, the exception goes
            // straight out, as from a coroutine that never started.
            self.finished = true;
            return Err(err);
        }
        self.resume(py, Resume::Throw(err))
    }

    /// The awaiting coroutine was closed: stop the host coroutine this step
    /// was running.
    fn close(&mut self, py: Python<'_>) {
        if self.started && !self.finished {
            abandon(self.stream.bind(py));
        }
        self.finished = true;
    }
}
