// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine._tool_dispatcher = dispatcher`: a `ToolDispatcher` of the host as
//! the crate's [`HostToolDispatcher`].
//!
//! `_ensure_tool_dispatcher(engine)` (`runtime/query.py:13582-13583`) reuses
//! the object it finds when it is a `ToolDispatcher` (a subclass included),
//! and the serial dispatch, the deferred drain of a batch and the
//! consecutive-error cap go through it. The port is made when the attribute
//! is assigned and kept in the engine's ports until it is assigned again or
//! deleted (a re-arm deletes it), so a turn asks nothing of the host to find
//! out whether it is there. What the cap reads off the object (`_roles`,
//! `_resilience_classifier`, whether a method the crate would skip is
//! defined on it) the reference reads at every application; here the
//! object is read again at an application only when its type or instance
//! dictionary changed since the last read, which the interpreter's watchers
//! tell ([`watch`]): an atomic load when nothing changed.
//!
//! A dispatch is one call into the host: a coroutine of the extension's own
//! that runs `async for item in dispatcher.dispatch(...)` as the reference
//! does (`query.py:6971-7001`) and hands back the events and the outcome.
//! `on_dispatch_start` is a callable whose awaitable runs the crate's step
//! (the intent marked in flight, the outcome store told, the serial path's
//! snapshot) on a drive of its own, in the task of the host's code that
//! awaits it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use protocore::contracts::evidence::{EvidenceProducerBinding, EvidenceRecord};
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::exec::lock::{Level, LevelLock};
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
use crate::compat::detect;
use crate::compat::host::drive_of;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::host_error::port_error_from_py;
use crate::surface::unbuilt::{UnbuiltError, note_unbuilt_hit};

use super::dispatcher::PyToolDispatcher;

pub(crate) mod watch;

/// The methods of the dispatcher the crate answers itself when the cap of
/// the replay is applied (`_ensure_tool_dispatcher(engine)._apply_consecutive_error_cap`,
/// `query.py:10674`). A class of the host that defines one would have its
/// own method skipped, so the assignment is refused; one defined later, on
/// the object or on a class of its MRO, refuses the next application.
const CAP_METHODS: [&str; 2] = ["_apply_consecutive_error_cap", "_error_signature"];

/// Names whose definition on a class of the host makes what the cap reads
/// off the object computed at each read rather than stored: the hooks of
/// attribute access, and the two inputs when a class defines them as a
/// descriptor (a property). A plain value on a class is watched with the
/// class.
const COMPUTED: [&str; 4] = [
    "_roles",
    "_resilience_classifier",
    "__getattr__",
    "__getattribute__",
];

/// The port of `value` when it is a `ToolDispatcher`, `None` otherwise
/// (`_ensure_tool_dispatcher` passes anything else over). `engine` is a
/// weak reference to the engine the attribute is set on.
pub(crate) fn host_dispatcher(
    value: &Bound<'_, PyAny>,
    engine: &Bound<'_, PyAny>,
) -> PyResult<Option<Arc<dyn HostToolDispatcher>>> {
    if value.cast::<PyToolDispatcher>().is_err() {
        return Ok(None);
    }
    let (inputs, watched) = read_cap_inputs(value)?;
    Ok(Some(Arc::new(PyHostDispatcher {
        entry: AtomicUsize::new(
            watched
                .as_ref()
                .map_or(NO_ENTRY, watch::Registration::index),
        ),
        watched: LevelLock::new(Level::Cell, watched),
        dispatcher: crate::gc::host_ref(value),
        engine: Arc::new(engine.clone().unbind()),
        inputs: LevelLock::new(Level::Cell, inputs),
    })))
}

/// `UnbuiltError` when the object, or a class of its MRO below the native
/// `ToolDispatcher`, defines a method of [`CAP_METHODS`]; otherwise its
/// `_roles` and `_resilience_classifier` as the reference reads them
/// (`self._roles`, `self._resilience_classifier`,
/// `tool_dispatch.py:1146-1152`), through the object, so a property of a
/// subclass answers. The object's type and instance dictionary are
/// watched from here on ([`watch`]); the second value, while kept, says
/// they are.
fn read_cap_inputs(value: &Bound<'_, PyAny>) -> PyResult<(CapInputs, Option<watch::Registration>)> {
    let py = value.py();
    let base = py.get_type::<PyToolDispatcher>();
    let cls = value.get_type();
    let own = value.getattr("__dict__").ok();
    let watched = watch::watch(value, own.as_ref());
    let refused = |owner: String, name: &str| -> PyErr {
        note_unbuilt_hit();
        UnbuiltError::new_err(format!(
            "protocore.runtime.query_engine.QueryEngine._tool_dispatcher = {} is not built \
             yet: the native turn applies the consecutive-error cap itself and would skip \
             {owner}.{name}",
            cls.name().map(|n| n.to_string()).unwrap_or_default(),
        ))
    };
    if let Some(own) = &own
        && let Some(name) = CAP_METHODS
            .iter()
            .find(|name| own.contains(**name).unwrap_or(false))
    {
        return Err(refused(
            format!(
                "{} object",
                cls.qualname().map(|n| n.to_string()).unwrap_or_default()
            ),
            name,
        ));
    }
    // A class that answers the inputs itself (a property, a
    // `__getattr__`) may answer differently with nothing watched changing:
    // such an object is read at every application, as the reference reads it.
    let mut computed = false;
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
            return Err(refused(klass.qualname()?.to_string(), name));
        }
        for name in COMPUTED {
            if own.contains(name)?
                && (name.starts_with("__") || own.get_item(name)?.get_type().hasattr("__get__")?)
            {
                computed = true;
            }
        }
    }
    let roles = super::dispatcher::roles_of(&value.getattr("_roles")?)?;
    let classifier = value.getattr("_resilience_classifier")?;
    // Last, after the lookups through the type: a type that holds no version
    // tag now (from 3.13, a class changed more than a thousand times) calls
    // no watcher at its next change, so its read is not kept.
    let watched = watched.filter(|_| !computed && watch::has_version_tag(value));
    let classifier = (!classifier.is_none()).then(|| detect::resilience_classifier(&classifier));
    Ok(((roles, classifier), watched))
}

/// [`PyHostDispatcher::entry`] of a dispatcher whose object's dictionary is
/// not listed.
const NO_ENTRY: usize = usize::MAX;

/// What the consecutive-error cap reads off a dispatcher: its roles and its
/// classifier.
type CapInputs = (Arc<ToolRoleMap>, Option<Arc<dyn ResilienceClassifier>>);

struct PyHostDispatcher {
    /// [`watch::Registration::index`] of `watched`, [`NO_ENTRY`] without
    /// one: read without the lock at every application. While its entry is
    /// unmarked, nothing the object answers from changed since the last
    /// read, and the object is not read again.
    entry: AtomicUsize,
    /// The object's dictionary on the list of those read, while it was
    /// watched at the last read.
    watched: LevelLock<Option<watch::Registration>>,
    dispatcher: Arc<Py<PyAny>>,
    /// A weak reference to the engine (the ports are the engine's: a strong
    /// one would keep it alive past its owner).
    engine: Arc<Py<PyAny>>,
    /// The roles and classifier the object answered when it was last read.
    inputs: LevelLock<CapInputs>,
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
        self.inputs.with(|(roles, _)| roles.clone())
    }

    fn classifier(&self) -> Option<Arc<dyn ResilienceClassifier>> {
        self.inputs.with(|(_, classifier)| classifier.clone())
    }

    /// An atomic read when nothing the object answers from has changed
    /// since it was last read; otherwise the object is read again on the
    /// loop's thread.
    fn settle(&self, cx: &CallCx) -> Result<(), PortError> {
        if !watch::is_changed(self.entry.load(Ordering::Acquire)) {
            return Ok(());
        }
        let Some(drive) = drive_of(cx) else {
            return Err(no_drive());
        };
        let dispatcher = self.dispatcher.clone();
        // A read of the host's object made on the turn's behalf: counted
        // with the turn's calls into the host.
        crate::rt::counters::INLINE_HOST_CALLS.bump();
        let read = drive.on_loop_blocking(move |py| {
            Some(read_cap_inputs(dispatcher.bind(py)).map_err(|err| port_error_from_py(py, err)))
        });
        match read {
            Some(Ok((inputs, watched))) => {
                let displaced = self.inputs.with(|slot| std::mem::replace(slot, inputs));
                drop(displaced);
                self.entry.store(
                    watched
                        .as_ref()
                        .map_or(NO_ENTRY, watch::Registration::index),
                    Ordering::Release,
                );
                // The new registration is taken before the old one is given
                // back: the dictionary read is on the list throughout.
                let given_back = self.watched.with(|slot| std::mem::replace(slot, watched));
                drop(given_back);
                Ok(())
            }
            Some(Err(err)) => Err(err),
            None => Err(PortError::exception(
                [
                    "builtins.RuntimeError",
                    "builtins.Exception",
                    "builtins.BaseException",
                ],
                "the host's ToolDispatcher could not be read: its loop is gone",
            )),
        }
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
