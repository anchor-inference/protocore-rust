// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `turn.engine` of a consultation a host drives itself, as the crate's
//! [`TurnState`].
//!
//! The reference's policies read the run as `turn.engine.<member>`, whatever
//! object that is: the engine, a host's wrapper of it, or a stand-in of a
//! test. The crate's policy reads the same members of the same object, each
//! a sync call (or, for `persist_snapshot`, an awaited one) of the consuming
//! task, made when the crate's policy reaches it.

use std::sync::Arc;

use protocore::contracts::interrupt::PendingInterrupt;
use protocore::contracts::runtime_constants::SharedLoopConstants;
use protocore::ports::drive::CallCx;
use protocore::ports::history::HistorySnapshot;
use protocore::ports::policy::TurnState;
use protocore::ports::{PortError, PortFuture};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::usage::TokenUsage;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use serde_json::{Map, Value};

use crate::compat::convert::{FromHost, ToHost};
use crate::compat::host::drive_of;
use crate::rt::host_error::port_error_from_py;

fn no_drive() -> PortError {
    PortError::exception(
        ["builtins.RuntimeError", "builtins.Exception"],
        "a host's engine is read only in a drive of the binding",
    )
}

/// A sync read or write of the host's object, in the consuming task.
pub(crate) fn on_host<T: Send + 'static>(
    cx: &CallCx,
    obj: &Arc<Py<PyAny>>,
    call: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T> + Send + 'static,
) -> Result<T, PortError> {
    let Some(drive) = drive_of(cx) else {
        return Err(no_drive());
    };
    let obj = obj.clone();
    let slot: Arc<protocore::exec::lock::LevelLock<Option<T>>> = Arc::new(
        protocore::exec::lock::LevelLock::new(protocore::exec::lock::Level::Cell, None),
    );
    let put = slot.clone();
    drive.inline_blocking(
        move |py| {
            let value = call(obj.bind(py))?;
            put.with(|held| *held = Some(value));
            Ok(py.None())
        },
        |_py, _value| Ok(()),
    )?;
    let value = slot.with(Option::take);
    value.ok_or_else(no_drive)
}

/// `await obj.<method>(*args)`, in the consuming task.
pub(crate) fn awaited<'a>(
    cx: &CallCx,
    obj: &Arc<Py<PyAny>>,
    make: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<Py<PyAny>> + Send + 'static,
) -> PortFuture<'a, ()> {
    let Some(drive) = drive_of(cx) else {
        return protocore::ports::ready(Err(no_drive()));
    };
    let obj = obj.clone();
    Box::pin(drive.inline(move |py| make(obj.bind(py)), |_py, _value| Ok(())))
}

/// The host's object as the run a policy reads.
#[derive(Clone)]
pub(crate) struct HostEngine(pub(crate) Arc<Py<PyAny>>);

fn read<T: FromHost>(e: &Bound<'_, PyAny>, name: &str) -> PyResult<T> {
    T::from_host(&e.getattr(name)?)
}

impl TurnState for HostEngine {
    fn history(&self, cx: &CallCx) -> Result<HistorySnapshot, PortError> {
        on_host(cx, &self.0, |e| {
            let messages =
                crate::bind::context_manager::common::messages_of(&e.getattr("history")?)?;
            Ok(messages.into_iter().collect::<HistorySnapshot>())
        })
    }
    fn set_history(&self, cx: &CallCx, history: HistorySnapshot) -> Result<(), PortError> {
        on_host(cx, &self.0, move |e| {
            let py = e.py();
            let list = pyo3::types::PyList::empty(py);
            for message in history.iter_shared() {
                list.append(crate::bind::context_manager::common::message_to_py(
                    py, message,
                )?)?;
            }
            e.setattr("history", list)
        })
    }
    fn state(&self, cx: &CallCx) -> Result<LoopState, PortError> {
        on_host(cx, &self.0, |e| read(e, "state"))
    }
    fn set_state(&self, cx: &CallCx, state: LoopState) -> Result<(), PortError> {
        on_host(cx, &self.0, move |e| {
            e.setattr("state", state.to_host(e.py())?)
        })
    }
    fn compaction_backoff_left(&self, cx: &CallCx) -> Result<i64, PortError> {
        on_host(cx, &self.0, |e| read(e, "compaction_backoff_left"))
    }
    fn set_compaction_backoff_left(&self, cx: &CallCx, value: i64) -> Result<(), PortError> {
        on_host(cx, &self.0, move |e| {
            e.setattr("compaction_backoff_left", value)
        })
    }
    fn compaction_backoff_prompt_tokens(&self, cx: &CallCx) -> Result<i64, PortError> {
        on_host(cx, &self.0, |e| read(e, "compaction_backoff_prompt_tokens"))
    }
    fn set_compaction_backoff_prompt_tokens(
        &self,
        cx: &CallCx,
        value: i64,
    ) -> Result<(), PortError> {
        on_host(cx, &self.0, move |e| {
            e.setattr("compaction_backoff_prompt_tokens", value)
        })
    }
    fn rc(&self, cx: &CallCx) -> Result<SharedLoopConstants, PortError> {
        on_host(cx, &self.0, |e| {
            crate::types::runtime_constants::snapshot_of(&e.getattr("rc")?)
        })
    }
    fn stop_requested(&self, cx: &CallCx) -> Result<bool, PortError> {
        on_host(cx, &self.0, |e| e.getattr("stop_requested")?.is_truthy())
    }
    fn is_terminal(&self, cx: &CallCx) -> Result<bool, PortError> {
        on_host(cx, &self.0, |e| e.getattr("is_terminal")?.is_truthy())
    }
    fn total_usage(&self, cx: &CallCx) -> Result<TokenUsage, PortError> {
        on_host(cx, &self.0, |e| read(e, "total_usage"))
    }
    fn transition_to(&self, cx: &CallCx, new_state: LoopState) -> Result<(), PortError> {
        on_host(cx, &self.0, move |e| {
            e.call_method1("transition_to", (new_state.to_host(e.py())?,))
                .map(drop)
        })
    }
    fn turn_id(&self, cx: &CallCx) -> Result<String, PortError> {
        on_host(cx, &self.0, |e| e.call_method0("turn_id")?.extract())
    }
    fn prompt_text(
        &self,
        cx: &CallCx,
        name: &str,
        context: Map<String, Value>,
    ) -> Result<String, PortError> {
        let name = name.to_owned();
        on_host(cx, &self.0, move |e| {
            let py = e.py();
            let kwargs = PyDict::new(py);
            for (key, value) in context {
                kwargs.set_item(key, crate::types::pydantic::json_to_py(py, &value)?)?;
            }
            e.call_method("prompt_text", (name,), Some(&kwargs))?
                .extract()
        })
    }
    fn persist_snapshot<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()> {
        awaited(cx, &self.0, |e| {
            Ok(e.call_method0("persist_snapshot")?.unbind())
        })
    }
    fn mark_pending_approval(
        &self,
        _: &CallCx,
        _: &str,
        _: &str,
        _: Option<Map<String, Value>>,
    ) -> Result<PendingInterrupt, PortError> {
        // No policy of the reference marks an approval through `turn.engine`.
        Err(crate::rt::gil::py_enter(|py| {
            port_error_from_py(
                py,
                crate::surface::unbuilt::UnbuiltError::new_err(
                    "turn.engine.mark_pending_approval of a host's consultation is not built \
                     yet: no turn policy reads it",
                ),
            )
        }))
    }
    fn needs_compaction(&self, cx: &CallCx) -> Result<bool, PortError> {
        on_host(cx, &self.0, |e| {
            e.call_method0("needs_compaction")?.is_truthy()
        })
    }
    fn needs_emergency_compaction(&self, cx: &CallCx) -> Result<bool, PortError> {
        on_host(cx, &self.0, |e| {
            e.call_method0("needs_emergency_compaction")?.is_truthy()
        })
    }
    fn forget_tool_name(&self, cx: &CallCx, tool_call_id: &str) -> Result<(), PortError> {
        let id = tool_call_id.to_owned();
        on_host(cx, &self.0, move |e| {
            e.call_method1("forget_tool_name", (id,)).map(drop)
        })
    }
    fn release_interrupt(&self, cx: &CallCx, interrupt_id: &str) -> Result<(), PortError> {
        let id = interrupt_id.to_owned();
        on_host(cx, &self.0, move |e| {
            e.call_method1("release_interrupt", (id,)).map(drop)
        })
    }
}
