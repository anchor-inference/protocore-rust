// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine._tool_dispatcher = dispatcher`: a `ToolDispatcher` of the host as
//! the crate's [`HostToolDispatcher`].
//!
//! `_ensure_tool_dispatcher(engine)` (`runtime/query.py:13582-13583`) reuses
//! the object it finds when it is a `ToolDispatcher` (a subclass included),
//! and the serial dispatch, the deferred drain of a batch and the
//! consecutive-error cap go through it. The object is read once, when it is
//! assigned: the port is made then and kept in the engine's ports until the
//! attribute is assigned again or deleted (a re-arm deletes it), so a turn
//! asks nothing of the host to find out whether it is there.
//!
//! A dispatch is one call into the host: a coroutine of the extension's own
//! that runs `async for item in dispatcher.dispatch(...)` as the reference
//! does (`query.py:6971-7001`) and hands back the events and the outcome.
//! `on_dispatch_start` is a callable whose awaitable runs the crate's step
//! (the intent marked in flight, the outcome store told, the serial path's
//! snapshot) on a drive of its own, in the task of the host's code that
//! awaits it.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::evidence::{EvidenceProducerBinding, EvidenceRecord};
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::ports::drive::CallCx;
use protocore::ports::policy::ResilienceClassifier;
use protocore::ports::{PortError, PortFuture, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::tool_dispatch::{
    HostDispatchCall, HostDispatchStart, HostDispatched, HostToolDispatcher,
};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFrozenSet, PyType};

use crate::compat::convert::{FromHost, ToHost, model_from_host, model_to_host};
use crate::compat::host::drive_of;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::host_error::port_error_from_py;
use crate::surface::unbuilt::{UnbuiltError, note_unbuilt_hit};

use super::dispatcher::PyToolDispatcher;

/// The methods of the dispatcher the crate answers itself when the cap of
/// the replay is applied (`_ensure_tool_dispatcher(engine)._apply_consecutive_error_cap`,
/// `query.py:10674`). A class of the host that defines one would have its
/// own method skipped, so the assignment is refused.
const CAP_METHODS: [&str; 2] = ["_apply_consecutive_error_cap", "_error_signature"];

/// The port of `value` when it is a `ToolDispatcher`, `None` otherwise
/// (`_ensure_tool_dispatcher` passes anything else over). `engine` is a
/// weak reference to the engine the attribute is set on.
pub(crate) fn host_dispatcher(
    value: &Bound<'_, PyAny>,
    engine: &Bound<'_, PyAny>,
) -> PyResult<Option<Arc<dyn HostToolDispatcher>>> {
    let py = value.py();
    let base = py.get_type::<PyToolDispatcher>();
    let Ok(native) = value.cast::<PyToolDispatcher>() else {
        return Ok(None);
    };
    let cls = value.get_type();
    for klass in cls.getattr("__mro__")?.try_iter()? {
        let klass = klass?.cast_into::<PyType>()?;
        if klass.is(&base) {
            break;
        }
        let own = klass.getattr("__dict__")?;
        if let Some(name) = CAP_METHODS
            .iter()
            .find(|name| own.contains(**name).unwrap_or(false))
        {
            note_unbuilt_hit();
            return Err(UnbuiltError::new_err(format!(
                "protocore.runtime.query_engine.QueryEngine._tool_dispatcher = {} is not built \
                 yet: the native turn applies the consecutive-error cap itself and would skip \
                 {}.{name}",
                cls.name()?,
                klass.qualname()?,
            )));
        }
    }
    let (roles, classifier) = native.borrow().cap_inputs(py)?;
    Ok(Some(Arc::new(PyHostDispatcher {
        dispatcher: Arc::new(value.clone().unbind()),
        engine: Arc::new(engine.clone().unbind()),
        roles,
        classifier,
    })))
}

struct PyHostDispatcher {
    dispatcher: Arc<Py<PyAny>>,
    /// A weak reference to the engine (the ports are the engine's: a strong
    /// one would keep it alive past its owner).
    engine: Arc<Py<PyAny>>,
    roles: Arc<ToolRoleMap>,
    classifier: Option<Arc<dyn ResilienceClassifier>>,
}

fn no_drive() -> PortError {
    PortError::exception(
        [
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        "a ToolDispatcher of the host is called only in a drive of the binding",
    )
}

/// `async for item in dispatcher.dispatch(**kwargs)` with the two arguments
/// that need the engine (`admit_evidence`, `lifecycle`) made from it.
fn helper(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _host_dispatch(dispatcher, engine_ref, admit, lifecycle, kwargs):
    from protocore.runtime.tool_dispatch import DispatchOutcome
    engine = engine_ref()
    if admit and engine is not None:
        kwargs['admit_evidence'] = lambda records, producer: engine.append_tool_evidence(
            records, producer=producer
        )
    else:
        kwargs['admit_evidence'] = None
    kwargs['lifecycle'] = engine.lifecycle_hooks if lifecycle and engine is not None else None
    events = []
    outcome = None
    async for item in dispatcher.dispatch(**kwargs):
        if isinstance(item, DispatchOutcome):
            outcome = item
            break
        events.append(item)
    return events, outcome
";
        let module = super::dispatcher::helper_module(py, code, c"protocore._rs._host_dispatch")?;
        Ok(module.getattr("_host_dispatch")?.unbind())
    })?;
    Ok(made.bind(py))
}

fn kwargs_of<'py>(py: Python<'py>, call: HostDispatchCall) -> PyResult<Bound<'py, PyDict>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "tool_call",
        model_to_host(py, "protocore.contracts.types.ToolCall", &call.tool_call)?,
    )?;
    kwargs.set_item("ctx", call.ctx.to_host(py)?)?;
    kwargs.set_item("visibility_policy", call.visibility_policy.to_host(py)?)?;
    kwargs.set_item("timeout_seconds", call.timeout_seconds)?;
    match call.subagent_whitelist {
        Some(names) => kwargs.set_item("subagent_whitelist", PyFrozenSet::new(py, names)?)?,
        None => kwargs.set_item("subagent_whitelist", py.None())?,
    }
    kwargs.set_item("child_run", call.child_run)?;
    kwargs.set_item("preapproved_tool_call_id", call.preapproved_tool_call_id)?;
    match call.on_dispatch_start {
        Some(step) => {
            kwargs.set_item("on_dispatch_start", Py::new(py, DispatchStart::new(step))?)?
        }
        None => kwargs.set_item("on_dispatch_start", py.None())?,
    }
    Ok(kwargs)
}

/// The `(events, outcome)` the helper returned.
fn read_dispatched(value: &Bound<'_, PyAny>) -> PyResult<HostDispatched> {
    let (events, outcome): (Bound<'_, PyAny>, Bound<'_, PyAny>) = value.extract()?;
    let events = events
        .try_iter()?
        .map(|event| event.and_then(|event| TurnEvent::from_host(&event)))
        .collect::<PyResult<Vec<_>>>()?;
    let outcome = if outcome.is_none() {
        None
    } else {
        let mut native = super::deferred::outcome_from_py(&outcome)?;
        let record_class = crate::compat::convert::facade_class(
            value.py(),
            "protocore.contracts.evidence.EvidenceRecord",
        )?;
        for item in outcome.getattr("evidence_records")?.try_iter()? {
            let item = item?;
            if !item.is_instance(&record_class)? {
                return Err(PyTypeError::new_err(format!(
                    "DispatchOutcome.evidence_records holds a {}, not an EvidenceRecord",
                    item.get_type().name()?
                )));
            }
            native
                .evidence_records
                .push(model_from_host::<EvidenceRecord>(
                    &item,
                    "protocore.contracts.evidence.EvidenceRecord",
                )?);
        }
        let producer = outcome.getattr("evidence_producer")?;
        if !producer.is_none() {
            native.evidence_producer = Some(model_from_host::<EvidenceProducerBinding>(
                &producer,
                "protocore.contracts.evidence.EvidenceProducerBinding",
            )?);
        }
        Some(native)
    };
    Ok(HostDispatched { events, outcome })
}

impl HostToolDispatcher for PyHostDispatcher {
    fn dispatch<'a>(
        &'a self,
        cx: &CallCx,
        call: HostDispatchCall,
    ) -> PortFuture<'a, HostDispatched> {
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive()));
        };
        let dispatcher = self.dispatcher.clone();
        let engine = self.engine.clone();
        Box::pin(drive.inline(
            move |py| {
                let admit = call.admit_evidence;
                let lifecycle = call.lifecycle;
                let kwargs = kwargs_of(py, call)?;
                Ok(helper(py)?
                    .call1((
                        dispatcher.bind(py),
                        engine.bind(py),
                        admit,
                        lifecycle,
                        kwargs,
                    ))?
                    .unbind())
            },
            |py, value| read_dispatched(&value).map_err(|err| port_error_from_py(py, err)),
        ))
    }

    fn roles(&self) -> Arc<ToolRoleMap> {
        self.roles.clone()
    }

    fn classifier(&self) -> Option<Arc<dyn ResilienceClassifier>> {
        self.classifier.clone()
    }
}

/// `on_dispatch_start(tool_call)`: an awaitable that runs the crate's step
/// once; a second call is a no-op, as the step has run.
#[pyclass(module = "protocore._rs", name = "_DispatchStart")]
struct DispatchStart {
    step: Option<HostDispatchStart>,
}

impl DispatchStart {
    fn new(step: HostDispatchStart) -> Self {
        Self { step: Some(step) }
    }
}

#[pymethods]
impl DispatchStart {
    #[pyo3(signature = (*_args, **_kwargs))]
    fn __call__(
        &mut self,
        py: Python<'_>,
        _args: &Bound<'_, pyo3::types::PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let body = StartBody {
            step: self.step.take(),
        };
        Ok(host_awaitable(py, Box::new(body))?.into_any())
    }
}

struct StartBody {
    step: Option<HostDispatchStart>,
}

impl TurnBody for StartBody {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let StartBody { step } = *self;
        Box::pin(async move {
            let Some(step) = step else {
                return Ok(None);
            };
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            step(scope, drive.id())
                .await
                .map(|()| None)
                .map_err(super::dispatcher::failure_of)
        })
    }
}
