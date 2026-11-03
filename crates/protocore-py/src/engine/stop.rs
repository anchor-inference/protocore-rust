// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine._stop_requested`: a native flag with the API of the
//! `asyncio.Event` the pin keeps there.
//!
//! The flag is an `AtomicBool` the native turn reads without the GIL, and a
//! `tokio::sync::Notify` it waits on; Python waits through futures of the
//! waiting task's loop, resolved by `set()` as `asyncio.Event.set` resolves
//! its waiters (on the thread that sets it, which is the loop's).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pyo3::prelude::*;
use pyo3::types::PyList;

/// The flag the engine and its turn share.
#[derive(Default)]
pub(crate) struct StopFlag {
    set: AtomicBool,
    notify: tokio::sync::Notify,
}

impl StopFlag {
    pub(crate) fn is_set(&self) -> bool {
        self.set.load(Ordering::Acquire)
    }

    /// Wait until the flag is set (native waiters).
    #[allow(dead_code, reason = "the native turn waits on it once it lands")]
    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_set() {
                return;
            }
            notified.await;
        }
    }
}

#[pyclass(frozen, module = "protocore._rs", name = "StopEvent")]
pub(crate) struct StopEvent {
    pub(crate) flag: Arc<StopFlag>,
    /// Futures of Python waiters, resolved by `set()`.
    waiters: Py<PyList>,
}

impl StopEvent {
    pub(crate) fn new(py: Python<'_>, flag: Arc<StopFlag>) -> Self {
        Self {
            flag,
            waiters: PyList::empty(py).unbind(),
        }
    }

    pub(crate) fn set_now(&self, py: Python<'_>) -> PyResult<()> {
        if self.flag.set.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.flag.notify.notify_waiters();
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
        self.flag.is_set()
    }

    fn set(&self, py: Python<'_>) -> PyResult<()> {
        self.set_now(py)
    }

    fn clear(&self) {
        self.flag.set.store(false, Ordering::Release);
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
        let state = if self.flag.is_set() { "set" } else { "unset" };
        format!("<StopEvent [{state}]>")
    }
}
