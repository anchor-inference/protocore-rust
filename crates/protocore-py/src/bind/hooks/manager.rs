// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.hooks.manager`: `HookManager` over the crate's registry.
//!
//! The registry, the order, the failure policy and the `around` chain are
//! the crate's (`protocore::hooks::manager`). What the binding adds is the
//! host's side of a handler:
//!
//! * `dispatch` and `around` are native coroutines ([`host_awaitable`]): the
//!   chain runs on the runtime and every Python handler is called *inline*,
//!   in the task that awaits the coroutine - as the reference's `await
//!   self._call(...)` runs it. A cancellation of that task is delivered to
//!   the handler being awaited (its `except`/`finally` run) and then
//!   propagates; it is never made a verdict.
//! * A handler's awaitable is wrapped in `asyncio.wait_for(result,
//!   timeout_s)` when the registration has a timeout, exactly where the
//!   reference applies it, so a timeout is the host's `TimeoutError`.
//! * The `next_` an around handler gets is a callable whose call is a native
//!   coroutine running the rest of the chain; it returns the inner
//!   `LifecycleOutcome`, and the exception of the wrapped work (a
//!   `CancelledError` above all) comes out of it as the very object.
//!
//! The contexts, decisions and outcomes are the facade's classes of
//! `protocore.contracts.middleware`; the binding makes and reads them by
//! their fields. A context's payload crosses as JSON: a payload holding a
//! value JSON cannot carry is refused with a `TypeError`, not passed on
//! altered.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::middleware::{
    LifecycleContext, LifecycleDecision, LifecycleFailure, LifecycleOutcome, LifecycleRegistration,
    LifecycleScope, RegistrationKind,
};
use protocore::contracts::types::HookEvent;
use protocore::exec::cancel::cancellable_task;
use protocore::exec::lock::{Level, LevelLock};
use protocore::hooks::HookManager;
use protocore::hooks::manager::{
    HandlerAnswer, NEXT_FAILED, capture_next_error, failure, raise_through_next, read_decision,
    refuse_lifecycle_when_disabled, unreadable,
};
use protocore::ports::hooks::{AroundNext, Handler, RegisterArgs};
use protocore::ports::{CANCELLED_ERROR, DriveScope, HostValue, PortError, Raised};
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyString, PyTuple};
use serde_json::{Map, Value};

use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::host_error::port_error_from_py;
use crate::rt::turn_next::TurnNext;
use crate::types::pydantic::{json_to_py, py_to_value};

const MODULE: &str = "protocore.hooks.manager";
const MIDDLEWARE: &str = "protocore.contracts.middleware";
const TYPES: &str = "protocore.contracts.types";

tokio::task_local! {
    /// The drive whose consuming task runs the host's handlers.
    static HOST_DRIVE: Drive;
}

fn no_drive() -> PortError {
    PortError::exception(
        [
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        "a Python lifecycle handler runs only inside HookManager.dispatch or HookManager.around",
    )
}

fn cancelled() -> PortError {
    PortError::Cancelled(Raised::new(CANCELLED_ERROR.iter().copied(), ""))
}

// --- Python objects <-> the crate's -------------------------------------------

fn enum_member<'py>(
    py: Python<'py>,
    module: &str,
    class: &str,
    value: &str,
) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, module, class)?.call1((value,))
}

fn str_attr(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    obj.getattr(name)?.extract()
}

fn opt_str_attr(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<String>> {
    obj.getattr(name)?.extract()
}

fn json_object(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Map<String, Value>> {
    match py_to_value(obj) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(PyTypeError::new_err(format!("{what} is not a mapping"))),
        Err(err) => Err(PyTypeError::new_err(format!(
            "{what} holds a value the native registry cannot carry: {err}"
        ))),
    }
}

fn point_from_py(obj: &Bound<'_, PyAny>) -> PyResult<HookEvent> {
    let value: String = obj.extract()?;
    value
        .parse()
        .map_err(|_| PyValueError::new_err(format!("{value:?} is not a valid HookEvent")))
}

fn kind_from_py(obj: &Bound<'_, PyAny>) -> PyResult<RegistrationKind> {
    let value: String = obj.extract()?;
    value
        .parse()
        .map_err(|_| PyValueError::new_err(format!("{value:?} is not a valid RegistrationKind")))
}

fn context_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LifecycleContext> {
    let mut ctx = LifecycleContext::new(point_from_py(&obj.getattr("point")?)?);
    ctx.run_id = str_attr(obj, "run_id")?;
    ctx.session_id = str_attr(obj, "session_id")?;
    ctx.tenant_id = str_attr(obj, "tenant_id")?;
    ctx.payload = json_object(&obj.getattr("payload")?, "the context's payload")?;
    Ok(ctx)
}

fn context_to_py(py: Python<'_>, ctx: &LifecycleContext) -> PyResult<Py<PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "point",
        enum_member(py, TYPES, "HookEvent", ctx.point.as_str())?,
    )?;
    kwargs.set_item("run_id", &ctx.run_id)?;
    kwargs.set_item("session_id", &ctx.session_id)?;
    kwargs.set_item("tenant_id", &ctx.tenant_id)?;
    kwargs.set_item(
        "payload",
        json_to_py(py, &Value::Object(ctx.payload.clone()))?,
    )?;
    Ok(facade_attr(py, MIDDLEWARE, "LifecycleContext")?
        .call((), Some(&kwargs))?
        .unbind())
}

fn scope_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LifecycleScope> {
    Ok(LifecycleScope {
        tenant_id: opt_str_attr(obj, "tenant_id")?,
        session_id: opt_str_attr(obj, "session_id")?,
        run_id: opt_str_attr(obj, "run_id")?,
    })
}

fn decision_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LifecycleDecision> {
    let verdict: String = obj.getattr("verdict")?.extract()?;
    let replacement = obj.getattr("replacement")?;
    Ok(LifecycleDecision {
        verdict: verdict
            .parse()
            .map_err(|_| PyValueError::new_err(format!("{verdict:?} is not a LifecycleVerdict")))?,
        reason: str_attr(obj, "reason")?,
        approval_token: opt_str_attr(obj, "approval_token")?,
        replacement: if replacement.is_none() {
            None
        } else {
            Some(json_object(&replacement, "the decision's replacement")?)
        },
    })
}

fn failure_to_py<'py>(py: Python<'py>, failure: &LifecycleFailure) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("owner", &failure.owner)?;
    kwargs.set_item(
        "point",
        enum_member(py, TYPES, "HookEvent", failure.point.as_str())?,
    )?;
    kwargs.set_item(
        "kind",
        enum_member(py, MIDDLEWARE, "RegistrationKind", failure.kind.as_str())?,
    )?;
    kwargs.set_item("error", &failure.error)?;
    kwargs.set_item("isolated", failure.isolated)?;
    facade_attr(py, MIDDLEWARE, "LifecycleFailure")?.call((), Some(&kwargs))
}

fn outcome_to_py(py: Python<'_>, outcome: &LifecycleOutcome) -> PyResult<Py<PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "verdict",
        enum_member(py, MIDDLEWARE, "LifecycleVerdict", outcome.verdict.as_str())?,
    )?;
    kwargs.set_item("reason", &outcome.reason)?;
    kwargs.set_item("approval_token", outcome.approval_token.as_deref())?;
    kwargs.set_item(
        "payload",
        json_to_py(py, &Value::Object(outcome.payload.clone()))?,
    )?;
    kwargs.set_item("decided_by", &outcome.decided_by)?;
    let failures = outcome
        .failures
        .iter()
        .map(|f| failure_to_py(py, f))
        .collect::<PyResult<Vec<_>>>()?;
    kwargs.set_item("failures", PyTuple::new(py, failures)?)?;
    Ok(facade_attr(py, MIDDLEWARE, "LifecycleOutcome")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// `type(raw).__name__`.
fn type_name(raw: &Bound<'_, PyAny>) -> String {
    raw.get_type()
        .name()
        .map(|n| n.to_string())
        .unwrap_or_else(|_| "object".into())
}

/// A handler's return value as `_read_decision` sees it.
fn answer_from_py(
    py: Python<'_>,
    kind: RegistrationKind,
    raw: &Bound<'_, PyAny>,
) -> PyResult<HandlerAnswer> {
    if raw.is_none() {
        return Ok(HandlerAnswer::Nothing);
    }
    if raw.is_instance(&facade_attr(py, MIDDLEWARE, "LifecycleDecision")?)? {
        return Ok(HandlerAnswer::Decision(decision_from_py(raw)?));
    }
    if raw.is_instance(&facade_attr(py, MIDDLEWARE, "LifecycleVerdict")?)? {
        let value: String = raw.extract()?;
        if let Ok(verdict) = value.parse() {
            return Ok(HandlerAnswer::Verdict(verdict));
        }
    }
    if let Ok(text) = raw.cast::<PyString>() {
        return Ok(HandlerAnswer::Text {
            value: text.to_str()?.to_string(),
            type_name: type_name(raw),
        });
    }
    let mapping = py.import("collections.abc")?.getattr("Mapping")?;
    if kind == RegistrationKind::Transform && raw.is_instance(&mapping)? {
        let as_dict = py.get_type::<PyDict>().call1((raw,))?;
        return Ok(HandlerAnswer::Mapping {
            map: json_object(&as_dict, "the transform's mapping")?,
            type_name: type_name(raw),
        });
    }
    Ok(HandlerAnswer::Other {
        type_name: type_name(raw),
    })
}

/// `result = handler(...)`; `asyncio.wait_for(result, timeout_s)` when it is
/// awaitable and the registration has a timeout.
fn awaited(
    py: Python<'_>,
    result: Bound<'_, PyAny>,
    timeout_s: Option<f64>,
) -> PyResult<Py<PyAny>> {
    let inspect = py.import("inspect")?;
    if inspect
        .getattr("isawaitable")?
        .call1((&result,))?
        .is_truthy()?
    {
        if let Some(seconds) = timeout_s {
            return Ok(py
                .import("asyncio")?
                .getattr("wait_for")?
                .call1((result, seconds))?
                .unbind());
        }
        // A generator-based coroutine has no `__await__`; the consuming task
        // steps what `__await__` gives, so hand it an awaitable that does.
        if !result.hasattr("__await__")? {
            return Ok(py
                .import("asyncio")?
                .getattr("ensure_future")?
                .call1((result,))?
                .unbind());
        }
        return Ok(result.unbind());
    }
    Ok(PyTuple::new(py, [result])?.into_any().unbind())
}

/// The value the inline call ended with: a non-awaitable result comes back
/// wrapped in a 1-tuple by [`awaited`], an awaited one as itself.
fn unwrap_result<'py>(
    value: Bound<'py, PyAny>,
    was_awaitable: bool,
) -> PyResult<Bound<'py, PyAny>> {
    if was_awaitable {
        Ok(value)
    } else {
        value.cast_into::<PyTuple>()?.get_item(0)
    }
}

/// Call a Python handler inline in the drive's consuming task.
async fn call_host(
    make: impl FnOnce(Python<'_>) -> PyResult<(Py<PyAny>, bool)> + Send + 'static,
    kind: RegistrationKind,
) -> Result<HostValue, PortError> {
    let drive = HOST_DRIVE.try_with(Clone::clone).map_err(|_| no_drive())?;
    let awaitable = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = awaitable.clone();
    let call = drive.inline(
        move |py| {
            let (made, is_awaitable) = make(py)?;
            seen.store(is_awaitable, std::sync::atomic::Ordering::Release);
            Ok(made)
        },
        move |py, value| {
            let was = awaitable.load(std::sync::atomic::Ordering::Acquire);
            let raw = unwrap_result(value, was).map_err(|e| port_error_from_py(py, e))?;
            if matches!(kind, RegistrationKind::Observe | RegistrationKind::Notify) {
                return Ok(HostValue::new(HandlerAnswer::Nothing));
            }
            answer_from_py(py, kind, &raw)
                .map(HostValue::new)
                .map_err(|e| port_error_from_py(py, e))
        },
    );
    match cancellable_task(drive.cancel(), call).await {
        Ok(result) => result,
        Err(_) => Err(cancelled()),
    }
}

fn make_call(
    py: Python<'_>,
    handler: &Py<PyAny>,
    args: Bound<'_, PyTuple>,
    timeout_s: Option<f64>,
) -> PyResult<(Py<PyAny>, bool)> {
    let result = handler.bind(py).call1(args)?;
    let made = awaited(py, result, timeout_s)?;
    let is_tuple_wrap =
        made.bind(py).is_exact_instance_of::<PyTuple>() && !made.bind(py).hasattr("__await__")?;
    Ok((made, !is_tuple_wrap))
}

fn host_handler(
    kind: RegistrationKind,
    handler: Arc<Py<PyAny>>,
    timeout_s: Option<f64>,
) -> Handler {
    if kind == RegistrationKind::Around {
        Handler::Around(Arc::new(move |ctx, next| {
            let handler = handler.clone();
            Box::pin(call_host(
                move |py| {
                    let ctx = context_to_py(py, &ctx)?;
                    let next = next_to_py(py, next, NextAnswers::Outcome)?;
                    make_call(py, &handler, PyTuple::new(py, [ctx, next])?, timeout_s)
                },
                kind,
            ))
        }))
    } else {
        Handler::Lifecycle(Arc::new(move |ctx| {
            let handler = handler.clone();
            Box::pin(call_host(
                move |py| {
                    let ctx = context_to_py(py, &ctx)?;
                    make_call(py, &handler, PyTuple::new(py, [ctx])?, timeout_s)
                },
                kind,
            ))
        }))
    }
}

/// The work `around` wraps: the caller's `next_`, called inline.
fn host_work(work: Arc<Py<PyAny>>) -> AroundNext {
    Arc::new(move |ctx: LifecycleContext| {
        let work = work.clone();
        let point = ctx.point;
        Box::pin(async move {
            let drive = match HOST_DRIVE.try_with(Clone::clone) {
                Ok(drive) => drive,
                Err(_) => return Err(raise_through_next(point, no_drive())),
            };
            let call = drive.inline(
                move |py| {
                    let ctx = context_to_py(py, &ctx)?;
                    Ok(work.bind(py).call1((ctx,))?.unbind())
                },
                |_py, _value| Ok(()),
            );
            let result = match cancellable_task(drive.cancel(), call).await {
                Ok(result) => result,
                Err(_) => Err(cancelled()),
            };
            result
                .map(|()| Value::Null)
                .map_err(|err| raise_through_next(point, err))
        })
    })
}

// --- the native coroutines -----------------------------------------------------

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err(
        "a lifecycle coroutine emits no events",
    ))
}

struct OutcomeValue(LifecycleOutcome);

impl IntoPy for OutcomeValue {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        outcome_to_py(py, &self.0)
    }
}

/// What a `next_` answered that is not an outcome, as the value it is.
struct PlainValue(Value);

impl IntoPy for PlainValue {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.0)
    }
}

enum Op {
    Dispatch,
    Around(Py<PyAny>),
    /// The rest of an around chain, behind a handler's `next_`.
    Next(AroundNext, NextAnswers),
}

/// What a `next_` hands back.
#[derive(Clone, Copy)]
enum NextAnswers {
    /// The rest of an around chain (a handler's `next_`): its outcome, a
    /// `LifecycleOutcome` (`_invoke` of `hooks/manager.py:278`).
    Outcome,
    /// The work a caller of `around` wraps, as the host registry it is
    /// handed to calls it: whatever the work answered, as it is - never an
    /// outcome read off its shape.
    AsIs,
}

/// `await manager.dispatch(ctx)`, `await manager.around(ctx, next_)` or
/// `await next_(ctx)` as a native coroutine.
struct LifecycleCall {
    manager: HookManager,
    context: Py<PyAny>,
    native: Option<LifecycleContext>,
    op: Option<Op>,
}

impl TurnBody for LifecycleCall {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        self.native = Some(context_from_py(self.context.bind(py))?);
        Ok(())
    }

    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    /// A handler's `next_` waits for whatever runs the chain to run the
    /// rest of it.
    fn asks_its_maker(&self) -> bool {
        matches!(self.op, Some(Op::Next(..)))
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let LifecycleCall {
            manager,
            native,
            op,
            ..
        } = *self;
        let scoped = drive.clone();
        Box::pin(HOST_DRIVE.scope(scoped, async move {
            let ctx = native.expect("admitted");
            let outcome = match op.expect("an operation") {
                Op::Dispatch => manager.dispatch(ctx).await,
                Op::Around(work) => manager.around(ctx, host_work(Arc::new(work))).await,
                Op::Next(next, answers) => {
                    return match capture_next_error(next(ctx)).await {
                        // `AroundNext` answers `Any`. The rest of a chain
                        // answers its outcome (`outcome_value`); the work a
                        // caller of `around` wraps - which the host registry
                        // it was handed to calls as its `next_` - answers
                        // whatever it likes, the dispatch's tool call
                        // nothing (`produced.append(await _run_tool())`),
                        // and that is handed back as it is, whatever its
                        // shape.
                        Ok(value) => match answers {
                            NextAnswers::Outcome => {
                                match serde_json::from_value::<LifecycleOutcome>(value.clone()) {
                                    Ok(outcome) => {
                                        Ok(Some(Box::new(OutcomeValue(outcome)) as Box<dyn IntoPy>))
                                    }
                                    Err(error) => Err(TurnFailure::Port(PortError::exception(
                                        NEXT_FAILED.iter().copied(),
                                        format!(
                                            "the rest of the around chain answered no \
                                             LifecycleOutcome: {error}"
                                        ),
                                    ))),
                                }
                            }
                            NextAnswers::AsIs => {
                                Ok(Some(Box::new(PlainValue(value)) as Box<dyn IntoPy>))
                            }
                        },
                        Err((_, Some(err))) => Err(TurnFailure::Port(err)),
                        Err((failure, None)) => Err(TurnFailure::Port(PortError::exception(
                            NEXT_FAILED.iter().copied(),
                            failure.error,
                        ))),
                    };
                }
            };
            match outcome {
                Ok(outcome) => Ok(Some(Box::new(OutcomeValue(outcome)) as Box<dyn IntoPy>)),
                Err(err) => Err(TurnFailure::Port(err)),
            }
        }))
    }
}

/// The work a caller of `around` wraps, as the `next_` the host registry's
/// `around` is handed: the same callable an around handler is handed, which
/// answers what the work answered, as it is.
pub(crate) fn around_next_to_host(py: Python<'_>, next: AroundNext) -> PyResult<Py<PyAny>> {
    next_to_py(py, next, NextAnswers::AsIs)
}

/// The `next_` an around handler is handed.
fn next_to_py(py: Python<'_>, next: AroundNext, answers: NextAnswers) -> PyResult<Py<PyAny>> {
    let function = PyCFunction::new_closure(
        py,
        Some(c"next_"),
        Some(c"Run the rest of the around chain with the given context."),
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<TurnNext>> {
            let py = args.py();
            if args.len() != 1 {
                return Err(PyTypeError::new_err(format!(
                    "next_() takes 1 positional argument but {} were given",
                    args.len()
                )));
            }
            host_awaitable(
                py,
                Box::new(LifecycleCall {
                    manager: HookManager::new(),
                    context: args.get_item(0)?.unbind(),
                    native: None,
                    op: Some(Op::Next(next.clone(), answers)),
                }),
            )
        },
    )?;
    Ok(function.into_any().unbind())
}

// --- HookManager ---------------------------------------------------------------

/// What the Python side keeps of a registration: the objects it was made
/// with, which `registrations()` hands back.
struct Kept {
    handler: Arc<Py<PyAny>>,
    scope: Option<Py<PyAny>>,
}

crate::gc::trace_fields!(Kept { handler, scope });

/// The core's lifecycle registry and dispatcher.
#[pyclass(subclass, name = "HookManager", module = "protocore.hooks.manager")]
pub(crate) struct PyHookManager {
    inner: HookManager,
    kept: Arc<LevelLock<HashMap<i64, Kept>>>,
}

crate::gc::gc_class!(PyHookManager { traverse: [kept] });

impl PyHookManager {
    fn prune(&self) {
        let live: std::collections::HashSet<i64> = self
            .inner
            .registrations(None)
            .iter()
            .map(|r| r.seq)
            .collect();
        self.kept
            .with(|kept| kept.retain(|seq, _| live.contains(seq)));
    }

    fn registration_to_py(&self, py: Python<'_>, r: &LifecycleRegistration) -> PyResult<Py<PyAny>> {
        let (handler, scope) = self.kept.with(|kept| {
            kept.get(&r.seq)
                .map(|k| {
                    (
                        k.handler.clone_ref(py),
                        k.scope.as_ref().map(|s| s.clone_ref(py)),
                    )
                })
                .unzip()
        });
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "point",
            enum_member(py, TYPES, "HookEvent", r.point.as_str())?,
        )?;
        kwargs.set_item(
            "kind",
            enum_member(py, MIDDLEWARE, "RegistrationKind", r.kind.as_str())?,
        )?;
        kwargs.set_item("owner", &r.owner)?;
        kwargs.set_item("handler", handler)?;
        let scope = match scope.flatten() {
            Some(scope) => scope,
            None => facade_attr(py, MIDDLEWARE, "ANY_SCOPE")?.unbind(),
        };
        kwargs.set_item("scope", scope)?;
        kwargs.set_item("priority", r.priority)?;
        kwargs.set_item("timeout_s", r.timeout_s)?;
        kwargs.set_item("seq", r.seq)?;
        Ok(facade_attr(py, MIDDLEWARE, "LifecycleRegistration")?
            .call((), Some(&kwargs))?
            .unbind())
    }
}

#[pymethods]
impl PyHookManager {
    #[new]
    #[classmethod]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        cls: &Bound<'_, pyo3::types::PyType>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let py = cls.py();
        if !args.is_empty() || kwargs.is_some_and(|k| !k.is_empty()) {
            let object_init = py.get_type::<PyAny>().getattr("__init__")?;
            if cls.getattr("__init__")?.is(&object_init) {
                return Err(PyTypeError::new_err(format!(
                    "{}() takes no arguments",
                    cls.name()?
                )));
            }
        }
        Ok(Self {
            inner: HookManager::new(),
            kept: Arc::new(LevelLock::new(Level::Cell, HashMap::new())),
        })
    }

    /// Place `handler` on `point` and return the disposer that lifts it.
    #[pyo3(signature = (point, kind, handler, *, owner, scope=None, priority=100, timeout_s=None))]
    #[allow(clippy::too_many_arguments)]
    fn register(
        &self,
        py: Python<'_>,
        point: &Bound<'_, PyAny>,
        kind: &Bound<'_, PyAny>,
        handler: Py<PyAny>,
        owner: String,
        scope: Option<Bound<'_, PyAny>>,
        priority: i64,
        timeout_s: Option<f64>,
    ) -> PyResult<Py<PyAny>> {
        if owner.is_empty() {
            return Err(PyValueError::new_err("registration_requires_owner"));
        }
        let point_native = point_from_py(point)?;
        let kind_native = kind_from_py(kind)?;
        let scope_native = scope.as_ref().map(scope_from_py).transpose()?;
        let handler = Arc::new(handler);
        let registration = self
            .inner
            .register_host(
                point_native,
                kind_native,
                host_handler(kind_native, handler.clone(), timeout_s),
                RegisterArgs {
                    owner: owner.clone(),
                    scope: scope_native,
                    priority: Some(priority),
                    timeout_s: Some(timeout_s),
                },
            )
            .map_err(PyValueError::new_err)?;
        let seq = registration.seq;
        self.kept.with(|kept| {
            kept.insert(
                seq,
                Kept {
                    handler,
                    scope: scope.map(Bound::unbind),
                },
            )
        });
        let inner = self.inner.clone();
        let kept = self.kept.clone();
        let remove = PyCFunction::new_closure(
            py,
            Some(c"_remove"),
            None,
            move |_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>| -> bool {
                let removed = inner.remove(point_native, seq);
                if removed {
                    kept.with(|kept| kept.remove(&seq));
                }
                removed
            },
        )?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("owner", owner)?;
        kwargs.set_item("point", point)?;
        Ok(facade_attr(py, MIDDLEWARE, "LifecycleDisposer")?
            .call((remove,), Some(&kwargs))?
            .unbind())
    }

    /// Drop every registration made by `owner`. Returns how many went.
    fn dispose_owner(&self, owner: &str) -> usize {
        let removed = self.inner.dispose_owner(owner);
        self.prune();
        removed
    }

    /// Live registrations in dispatch order (all points, or just one).
    #[pyo3(signature = (point=None))]
    fn registrations<'py>(
        &self,
        py: Python<'py>,
        point: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let point = point.map(point_from_py).transpose()?;
        let items = self
            .inner
            .registrations(point.as_ref())
            .iter()
            .map(|r| self.registration_to_py(py, r))
            .collect::<PyResult<Vec<_>>>()?;
        PyTuple::new(py, items)
    }

    /// Coordinates that currently carry at least one registration.
    fn points<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let items = self
            .inner
            .points()
            .iter()
            .map(|p| enum_member(py, TYPES, "HookEvent", p.as_str()))
            .collect::<PyResult<Vec<_>>>()?;
        PyTuple::new(py, items)
    }

    /// Every owner holding a live registration, once each, sorted.
    fn owners<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.owners())
    }

    /// Run the chain at `context.point`.
    fn dispatch(&self, py: Python<'_>, context: Py<PyAny>) -> PyResult<Py<TurnNext>> {
        host_awaitable(
            py,
            Box::new(LifecycleCall {
                manager: self.inner.clone(),
                context,
                native: None,
                op: Some(Op::Dispatch),
            }),
        )
    }

    /// Wrap `next_` in the `around` chain registered at the coordinate.
    fn around(
        &self,
        py: Python<'_>,
        context: Py<PyAny>,
        next_: Py<PyAny>,
    ) -> PyResult<Py<TurnNext>> {
        host_awaitable(
            py,
            Box::new(LifecycleCall {
                manager: self.inner.clone(),
                context,
                native: None,
                op: Some(Op::Around(next_)),
            }),
        )
    }
}

// --- the module's functions ------------------------------------------------------

/// `refuse_lifecycle_when_disabled(enabled)`.
#[pyfunction(name = "refuse_lifecycle_when_disabled")]
fn refuse_lifecycle_when_disabled_py(enabled: &Bound<'_, PyAny>) -> PyResult<()> {
    refuse_lifecycle_when_disabled(enabled.is_truthy()?).map_err(PyValueError::new_err)
}

/// `point_payload_unchanged(context)`: `dict(context.payload)`.
#[pyfunction]
fn point_payload_unchanged<'py>(
    py: Python<'py>,
    context: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    py.get_type::<PyDict>()
        .call1((context.getattr("payload")?,))
}

/// A Python registration as the crate's, for the record helpers.
fn registration_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LifecycleRegistration> {
    Ok(LifecycleRegistration {
        point: point_from_py(&obj.getattr("point")?)?,
        kind: kind_from_py(&obj.getattr("kind")?)?,
        owner: str_attr(obj, "owner")?,
        handler: Handler::Lifecycle(Arc::new(|_| Box::pin(async { Ok(HostValue::new(())) }))),
        scope: protocore::contracts::middleware::ANY_SCOPE,
        priority: 0,
        timeout_s: None,
        seq: 0,
    })
}

/// A registration read off a host object's fields (the native dataclass or any
/// object with the same attributes): the handler is a call of the host's own
/// callable, run inline in the drive's task like every host handler.
pub(crate) fn registration_from_host(obj: &Bound<'_, PyAny>) -> PyResult<LifecycleRegistration> {
    let kind = kind_from_py(&obj.getattr("kind")?)?;
    let timeout_s: Option<f64> = obj.getattr("timeout_s")?.extract()?;
    let handler = Arc::new(obj.getattr("handler")?.unbind());
    Ok(LifecycleRegistration {
        point: point_from_py(&obj.getattr("point")?)?,
        kind,
        owner: str_attr(obj, "owner")?,
        handler: host_handler(kind, handler, timeout_s),
        scope: scope_from_py(&obj.getattr("scope")?)?,
        priority: obj.getattr("priority")?.extract()?,
        timeout_s,
        seq: obj.getattr("seq")?.extract()?,
    })
}

/// `_failure(registration, exc)`.
#[pyfunction]
fn _failure<'py>(
    py: Python<'py>,
    registration: &Bound<'py, PyAny>,
    exc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let registration = registration_from_py(registration)?;
    let err = port_error_from_py(py, PyErr::from_value(exc.clone()));
    failure_to_py(py, &failure(&registration, &err))
}

/// `_unreadable(registration, raw)`.
#[pyfunction]
fn _unreadable<'py>(
    py: Python<'py>,
    registration: &Bound<'py, PyAny>,
    raw: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let registration = registration_from_py(registration)?;
    let answer = HandlerAnswer::Other {
        type_name: type_name(raw),
    };
    failure_to_py(py, &unreadable(&registration, &answer))
}

/// `_read_decision(registration, raw)`: the decision, or `None`.
#[pyfunction]
fn _read_decision(
    py: Python<'_>,
    registration: &Bound<'_, PyAny>,
    raw: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let kind = kind_from_py(&registration.getattr("kind")?)?;
    let answer = answer_from_py(py, kind, raw)?;
    let Some(decision) = read_decision(kind, &answer) else {
        return Ok(py.None());
    };
    // A decision handed back is the very object.
    if matches!(answer, HandlerAnswer::Decision(_)) {
        return Ok(raw.clone().unbind());
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "verdict",
        enum_member(
            py,
            MIDDLEWARE,
            "LifecycleVerdict",
            decision.verdict.as_str(),
        )?,
    )?;
    if let Some(replacement) = &decision.replacement {
        // `dict(raw)`: the mapping's own values, not their JSON copies.
        let _ = replacement;
        kwargs.set_item("replacement", py.get_type::<PyDict>().call1((raw,))?)?;
    }
    Ok(facade_attr(py, MIDDLEWARE, "LifecycleDecision")?
        .call((), Some(&kwargs))?
        .unbind())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (MODULE,))?
                .unbind(),
        ),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyHookManager>()?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(refuse_lifecycle_when_disabled_py, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(point_payload_unchanged, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_failure, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_unreadable, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_read_decision, &ns)?)?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
