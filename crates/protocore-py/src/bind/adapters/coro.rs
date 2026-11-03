// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The coroutine an adapter's `async def` returns when its native body never
//! waits: it does the work on the first send and finishes, as an `async def`
//! without an `await` does. It runs nothing before it is first sent to, has
//! `send`, `throw`, `close` and `__await__`, and is registered as a
//! `collections.abc.Coroutine`, so `asyncio.create_task`, `gather` and
//! `asyncio.run` take it.

use pyo3::exceptions::{PyRuntimeError, PyStopIteration, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::PyType;

type Work = Box<dyn FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + Sync>;

/// A coroutine whose native body finishes on its first step.
#[pyclass(module = "protocore._rs", name = "coroutine")]
pub(crate) struct ReadyCoroutine {
    work: Option<Work>,
    done: bool,
    qualname: &'static str,
}

impl ReadyCoroutine {
    pub(crate) fn start(
        py: Python<'_>,
        qualname: &'static str,
        work: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + Sync + 'static,
    ) -> PyResult<Py<PyAny>> {
        Ok(Py::new(
            py,
            Self {
                work: Some(Box::new(work)),
                done: false,
                qualname,
            },
        )?
        .into_any())
    }

    fn step(&mut self, py: Python<'_>, thrown: Option<PyErr>) -> PyResult<Py<PyAny>> {
        if self.done {
            return Err(thrown.unwrap_or_else(|| {
                PyRuntimeError::new_err("cannot reuse already awaited coroutine")
            }));
        }
        self.done = true;
        let work = self.work.take();
        if let Some(error) = thrown {
            return Err(error);
        }
        match work {
            Some(work) => Err(PyStopIteration::new_err((work(py)?,))),
            None => Err(PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
        }
    }
}

#[pymethods]
impl ReadyCoroutine {
    fn __await__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.step(py, None)
    }

    fn send(&mut self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if !self.done && self.work.is_some() && !value.is_none() {
            return Err(PyTypeError::new_err(
                "can't send non-None value to a just-started coroutine",
            ));
        }
        self.step(py, None)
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
        let error = if let Ok(class) = typ.cast::<PyType>() {
            match val {
                Some(v) if v.is_instance(class)? => PyErr::from_value(v),
                Some(v) if !v.is_none() => PyErr::from_value(class.call1((v,))?),
                _ => PyErr::from_value(class.call0()?),
            }
        } else {
            PyErr::from_value(typ)
        };
        self.step(py, Some(error))
    }

    fn close(&mut self) {
        self.done = true;
        self.work = None;
    }

    #[getter]
    fn __qualname__(&self) -> &'static str {
        self.qualname
    }

    fn __repr__(&self) -> String {
        format!("<coroutine object {}>", self.qualname)
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    py.import("collections.abc")?
        .getattr("Coroutine")?
        .call_method1("register", (py.get_type::<ReadyCoroutine>(),))?;
    Ok(())
}
