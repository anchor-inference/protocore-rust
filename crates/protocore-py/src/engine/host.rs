// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The crate's `EngineHost` for a Python engine object.
//!
//! The crate asks it what the host put on the instance (the bit of the
//! host-attribute mask, read without the GIL), calls such an attribute or a
//! replaced `_persist_snapshot` through the drive's trampoline (in the
//! consumer's task, as the reference awaits it in `run`'s body), and tells
//! it when the drive enters and leaves `driving_turn`, which is where
//! `_current_turn_task` is set to the consuming task and cleared.

use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::types::PyTuple;
use serde_json::Value;

use protocore::ports::drive::CallCx;
use protocore::ports::{HostValue, PortError, PortFuture};
use protocore::runtime::query_engine::EngineHost;

use crate::compat::convert::{FromHost, ToHost};
use crate::compat::host::drive_of;
use crate::rt::drive::DriveShared;

use super::core::EngineCell;

/// `_persist_snapshot` as the host may replace it on the instance.
const PERSIST_SNAPSHOT: &str = "_persist_snapshot";

pub(crate) struct BindingHost {
    cell: Arc<EngineCell>,
    /// `weakref.ref(engine)`: the Python object, without a cycle through the
    /// crate's engine that holds this host.
    engine: Arc<Py<PyAny>>,
}

impl BindingHost {
    pub(crate) fn new(cell: Arc<EngineCell>, engine: Py<PyAny>) -> Self {
        Self {
            cell,
            engine: Arc::new(engine),
        }
    }
}

fn engine_object<'py>(py: Python<'py>, weak: &Py<PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let engine = weak.bind(py).call0()?;
    if engine.is_none() {
        return Err(pyo3::exceptions::PyReferenceError::new_err(
            "the engine object is gone",
        ));
    }
    Ok(engine)
}

fn no_drive(what: &str) -> PortError {
    PortError::exception(
        ["builtins.RuntimeError", "builtins.Exception"],
        format!("{what} of a Python engine is called only in a drive of the binding"),
    )
}

impl EngineHost for BindingHost {
    fn has_attr(&self, name: &str) -> bool {
        self.cell.host_has(name)
    }

    fn call_attr<'a>(
        &'a self,
        cx: &CallCx,
        name: &str,
        args: Vec<Value>,
    ) -> PortFuture<'a, HostValue> {
        let Some(drive) = drive_of(cx) else {
            return protocore::ports::ready(Err(no_drive(name)));
        };
        let weak = self.engine.clone();
        let name = name.to_string();
        Box::pin(drive.inline(
            move |py| {
                let engine = engine_object(py, &weak)?;
                let args = args
                    .into_iter()
                    .map(|a| a.to_host(py))
                    .collect::<PyResult<Vec<_>>>()?;
                Ok(engine
                    .getattr(name.as_str())?
                    .call1(PyTuple::new(py, args)?)?
                    .unbind())
            },
            |_py, value| {
                HostValue::from_host(&value)
                    .map_err(|e| crate::rt::host_error::port_error_from_py(value.py(), e))
            },
        ))
    }

    fn persist_snapshot<'a>(&'a self, cx: &CallCx) -> Option<PortFuture<'a, ()>> {
        if !self.cell.host_has(PERSIST_SNAPSHOT) {
            return None;
        }
        let Some(drive) = drive_of(cx) else {
            return Some(protocore::ports::ready(Err(no_drive(PERSIST_SNAPSHOT))));
        };
        let weak = self.engine.clone();
        Some(Box::pin(drive.inline(
            move |py| {
                Ok(engine_object(py, &weak)?
                    .call_method0(PERSIST_SNAPSHOT)?
                    .unbind())
            },
            |_py, _value| Ok(()),
        )))
    }

    fn enter_drive(&self, cx: &CallCx) -> Result<(), PortError> {
        let Some(drive) = drive_of(cx) else {
            return Ok(());
        };
        // On the loop's thread, in order with the drive's requests: the
        // consumer sees the task set before the drive's first event.
        let scope = cx.scope().clone();
        let cell = self.cell.clone();
        drive.on_loop(move |py| {
            let task = scope
                .host()
                .and_then(|h| h.downcast_ref::<DriveShared>())
                .and_then(|d| d.slot.with(|s| s.task.as_ref().map(|t| t.clone_ref(py))));
            cell.set_current_task(task);
        });
        Ok(())
    }

    fn leave_drive(&self, cx: &CallCx) {
        let Some(drive) = drive_of(cx) else {
            self.cell.set_current_task(None);
            return;
        };
        // Before the drive's end reaches the consumer (the same queue).
        let cell = self.cell.clone();
        drive.on_loop(move |_py| cell.set_current_task(None));
    }
}
