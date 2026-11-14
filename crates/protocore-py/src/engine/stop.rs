// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine._stop_requested`: a native flag with the API of the
//! `asyncio.Event` the pin keeps there.
//!
//! The flag is the crate engine's `StopFlag` (an atomic the turn reads
//! without the GIL, and a `Notify` it waits on); Python waits through
//! futures of the waiting task's loop, resolved by `set()` as
//! `asyncio.Event.set` resolves its waiters (on the thread that sets it,
//! which is the loop's).

use pyo3::prelude::*;
use pyo3::types::PyList;

use protocore::runtime::query_engine::QueryEngine;

#[pyclass(frozen, module = "protocore._rs", name = "StopEvent")]
pub(crate) struct StopEvent {
    /// The crate's engine, whose `StopFlag` this is.
    engine: QueryEngine,
    /// Futures of Python waiters, resolved by `set()`.
    waiters: Py<PyList>,
}

crate::gc::gc_class!(StopEvent {
    traverse: [waiters]
});

impl StopEvent {
    pub(crate) fn new(py: Python<'_>, engine: QueryEngine) -> Self {
        Self {
            engine,
            waiters: PyList::empty(py).unbind(),
        }
    }

    pub(crate) fn set_now(&self, py: Python<'_>) -> PyResult<()> {
        let flag = self.engine.stop_flag();
        if flag.is_set() {
            return Ok(());
        }
        flag.set();
        let waiters = self.waiters.bind(py);
        let pending: Vec<_> = waiters.iter().collect();
        for fut in pending {
            if !fut.call_method0("done")?.is_truthy()? {
                fut.call_method1("set_result", (true,))?;
            }
        }
        Ok(())
    }
}

#[pymethods]
impl StopEvent {
    fn is_set(&self) -> bool {
        self.engine.stop_flag().is_set()
    }

    fn set(&self, py: Python<'_>) -> PyResult<()> {
        self.set_now(py)
    }

    fn clear(&self) {
        self.engine.stop_flag().clear();
    }

    /// `await event.wait()`: `True` once the flag is set.
    fn wait(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let helper = py
            .import("protocore._rs_query_engine")?
            .getattr("_event_wait")?;
        Ok(helper.call1((slf,))?.unbind())
    }

    fn _add_waiter(&self, py: Python<'_>, fut: Bound<'_, PyAny>) -> PyResult<()> {
        self.waiters.bind(py).append(fut)
    }

    fn _remove_waiter(&self, py: Python<'_>, fut: Bound<'_, PyAny>) -> PyResult<()> {
        let waiters = self.waiters.bind(py);
        if let Ok(index) = waiters.index(&fut) {
            waiters.del_item(index)?;
        }
        Ok(())
    }

    fn __repr__(&self) -> String {
        let state = if self.engine.stop_flag().is_set() {
            "set"
        } else {
            "unset"
        };
        format!("<StopEvent [{state}]>")
    }
}
