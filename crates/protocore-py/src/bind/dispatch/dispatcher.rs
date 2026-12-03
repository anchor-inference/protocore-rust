// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ToolDispatcher`, `DispatchOutcome` and the names of
//! `protocore.runtime.tool_dispatch` a host reaches.
//!
//! The dispatch is the crate's (`protocore::runtime::tool_dispatch`); this
//! side reads the host's objects into it and hands its answer back. The
//! objects the dispatcher was built with stay the host's: the registry, the
//! gate (its `check` is the host's method, a subclass's override included),
//! the hook manager, the error counter, the classifier and the blob store
//! are called through their own methods.
//!
//! The reference's `dispatch` is an async generator that yields the events
//! and then the outcome. The crate collects the events of one call before
//! the outcome (as every caller of the reference buffers them); the
//! generator here yields them in that order once the call is decided.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::contracts::tools::{MetaMap, MetaValue, ToolContext};
use protocore::contracts::types::ToolCall;
use protocore::ports::tools::Tool;
use protocore::ports::{CallCx, PortError, Raised};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::query_engine::TurnError;
use protocore::runtime::tool_dispatch::{
    self as core, ArgumentRefusal, DispatchArgs, DispatchConstants, DispatchGate, DispatchOutcome,
    ErrorCounter, RaisedReader, RawDispatchConstants,
};
use protocore::runtime::tool_permission::{
    CheckArgs, PermissionStage, ToolPermissionDecision, ToolPermissionOutcome,
};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PySet, PyString, PyTuple};
use serde_json::{Map, Value};

use crate::bind::contracts_core::run_state::{PyRunScopedState, host_state, native_handle};
use crate::bind::leaves::{add_function, facade_attr};
use crate::compat::convert::{FromHost, PyHost, ToHost, model_from_host, model_to_host};
use crate::compat::detect;
use crate::native_dataclass;
use crate::rt::drive::{Drive, DriveResult, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::host_error::port_error_from_py;
use crate::rt::py_clock::PyLoopTimer;
use crate::surface::unbuilt::{UnbuiltError, note_unbuilt_hit};
use crate::types::pydantic::json_to_py;
use crate::types::tool_roles::PyToolRoleMap;
use protocore::ports::HostValue;

const MODULE: &str = "protocore.runtime.tool_dispatch";
const ROLES_MODULE: &str = "protocore.contracts.tool_roles";

/// The metadata keys whose values the crate states as lists of names
/// (`frozenset` in the reference) and the one it states as the policy's
/// JSON.
const NAME_SETS: [&str; 4] = [
    "protocore.tool_allowlist",
    "protocore.advertised_tools",
    "protocore.tools_loaded_this_step",
    "protocore.tool_group_rules_given",
];
const POLICY_KEY: &str = "protocore.tool_visibility_policy";

native_dataclass!(
    PyDispatchOutcome,
    "DispatchOutcome",
    "protocore.runtime.tool_dispatch"
);

// --- reading the host's objects -----------------------------------------------------------

pub(super) fn unbuilt(what: &str) -> PyErr {
    note_unbuilt_hit();
    UnbuiltError::new_err(format!(
        "{what} is not built yet: its native translation (area dispatch) has not landed in this \
         wheel"
    ))
}

fn host_value(value: &Bound<'_, PyAny>) -> HostValue {
    HostValue::new(PyHost(Arc::new(value.clone().unbind())))
}

/// `ctx.metadata` as the crate's bag: the name sets and the live policy as
/// JSON (what the crate reads), every other value the host's own object.
fn metadata_of(metadata: &Bound<'_, PyAny>) -> PyResult<MetaMap> {
    let mut out = MetaMap::new();
    if metadata.is_none() {
        return Ok(out);
    }
    let dict = metadata.cast::<PyDict>()?;
    for (key, value) in dict.iter() {
        let key: String = key.extract()?;
        let is_set = value.is_instance_of::<PyFrozenSet>()
            || value.is_instance_of::<PySet>()
            || value.is_instance_of::<PyTuple>()
            || value.is_instance_of::<PyList>();
        let meta = if NAME_SETS.contains(&key.as_str()) && is_set {
            let mut names: Vec<Value> = Vec::new();
            for item in value.try_iter()? {
                match item?.extract::<String>() {
                    Ok(name) => names.push(Value::String(name)),
                    // A member that is no name is the host's set as it is.
                    Err(_) => {
                        names.clear();
                        break;
                    }
                }
            }
            if names.is_empty() && value.len()? > 0 {
                MetaValue::Host(host_value(&value))
            } else {
                MetaValue::Json(Value::Array(names))
            }
        } else if key == POLICY_KEY && !value.is_none() {
            match model_from_host::<Value>(
                &value,
                "protocore.contracts.tool_registry.ToolVisibilityPolicy",
            ) {
                Ok(json) => MetaValue::Json(json),
                Err(_) => MetaValue::Host(host_value(&value)),
            }
        } else {
            MetaValue::Host(host_value(&value))
        };
        out.insert(key, meta);
    }
    Ok(out)
}

/// The host's `ToolContext` as the crate's, with the run state's handle.
pub(super) fn tool_context_of(ctx: &Bound<'_, PyAny>) -> PyResult<ToolContext> {
    let text = |name: &str| -> PyResult<String> { ctx.getattr(name)?.extract() };
    let evidence = ctx.getattr("evidence")?;
    let evidence = if evidence.is_none() {
        None
    } else {
        Some(model_from_host(
            &evidence,
            "protocore.contracts.evidence.ToolEvidenceContext",
        )?)
    };
    let state = ctx.getattr("run_state")?;
    let run_state = if state.is_none() {
        None
    } else {
        match state.cast::<PyRunScopedState>() {
            Ok(native) => Some(native_handle(native)?),
            Err(_) => {
                return Err(unbuilt(
                    "a ToolContext whose run_state is not the native RunScopedState",
                ));
            }
        }
    };
    Ok(ToolContext {
        tenant_id: text("tenant_id")?,
        run_id: text("run_id")?,
        session_id: text("session_id")?,
        work_scope: text("work_scope")?,
        evidence,
        run_state,
        metadata: metadata_of(&ctx.getattr("metadata")?)?,
    })
}

/// `int(value)`, `None` where `int()` raises `TypeError` / `ValueError`.
fn python_int(value: &Bound<'_, PyAny>) -> PyResult<Option<i64>> {
    let py = value.py();
    match py.import("builtins")?.getattr("int")?.call1((value,)) {
        Ok(v) => Ok(Some(v.extract()?)),
        Err(e)
            if e.is_instance_of::<PyTypeError>(py)
                || e.is_instance_of::<pyo3::exceptions::PyValueError>(py) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub(super) fn plain_int(value: &Bound<'_, PyAny>) -> bool {
    value.is_instance_of::<pyo3::types::PyInt>() && !value.is_instance_of::<pyo3::types::PyBool>()
}

/// `_run_constants(ctx)` read the way each `_resolve_*` helper reads it.
pub(super) fn constants_of<'py>(ctx: &Bound<'py, PyAny>) -> PyResult<DispatchConstants> {
    let state = ctx.getattr("run_state")?;
    if state.is_none() {
        return Ok(DispatchConstants::without_run_constants());
    }
    let rc = state.getattr("rc")?;
    if rc.is_none() {
        return Ok(DispatchConstants::without_run_constants());
    }
    let py = rc.py();
    let get = |name: &str, default: Bound<'py, PyAny>| -> PyResult<Bound<'py, PyAny>> {
        match rc.getattr(name) {
            Ok(v) => Ok(v),
            Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => Ok(default),
            Err(e) => Err(e),
        }
    };
    let none = || py.None().into_bound(py);
    let int_of = |name: &str, default: i64| -> PyResult<Option<i64>> {
        python_int(&get(name, default.into_pyobject(py)?.into_any())?)
    };
    let depth = get("max_data_nesting_depth", none())?;
    let drain = get("tool_cancel_drain_seconds", none())?;
    let drain = if drain.is_instance_of::<pyo3::types::PyBool>() {
        None
    } else if plain_int(&drain) || drain.is_instance_of::<pyo3::types::PyFloat>() {
        Some(drain.extract::<f64>()?)
    } else {
        None
    };
    Ok(DispatchConstants::resolve(RawDispatchConstants {
        agent_finalize_tool_as_terminal: get(
            "agent_finalize_tool_as_terminal",
            false.into_pyobject(py)?.to_owned().into_any(),
        )?
        .is_truthy()?,
        max_data_nesting_depth: if plain_int(&depth) {
            depth.extract().ok()
        } else {
            None
        },
        tool_dispatch_consecutive_error_cap: int_of(
            "tool_dispatch_consecutive_error_cap",
            core::DEFAULT_CONSECUTIVE_ERROR_CAP,
        )?,
        sandbox_down_system_message_threshold: int_of(
            "sandbox_down_system_message_threshold",
            core::DEFAULT_TRANSPORT_DOWN_THRESHOLD,
        )?,
        tool_dispatch_string_type_terminal_cap: int_of(
            "tool_dispatch_string_type_terminal_cap",
            core::DEFAULT_STRING_TYPE_TERMINAL_CAP,
        )?,
        tool_preconditions_enabled: get(
            "tool_preconditions_enabled",
            true.into_pyobject(py)?.to_owned().into_any(),
        )?
        .is_truthy()?,
        tool_cancel_drain_seconds: drain,
    }))
}

/// `_nesting_exceeds(value, max_depth)` over the host's containers (the
/// ones `json.dumps` descends into).
fn nesting_exceeds_py(value: &Bound<'_, PyAny>, max_depth: i64) -> PyResult<bool> {
    nesting_exceeds_by(value, |depth| Ok(depth >= max_depth))
}

/// The walk of `_nesting_exceeds` with `reached(depth)` saying whether a
/// container at `depth` is past the limit; asked only of a container.
pub(super) fn nesting_exceeds_by(
    value: &Bound<'_, PyAny>,
    mut reached: impl FnMut(i64) -> PyResult<bool>,
) -> PyResult<bool> {
    let mut stack: Vec<(Bound<'_, PyAny>, i64)> = vec![(value.clone(), 0)];
    while let Some((item, depth)) = stack.pop() {
        let children: Vec<Bound<'_, PyAny>> = if let Ok(dict) = item.cast::<PyDict>() {
            dict.values().iter().collect()
        } else if item.is_instance_of::<PyList>() || item.is_instance_of::<PyTuple>() {
            item.try_iter()?.collect::<PyResult<_>>()?
        } else {
            continue;
        };
        if reached(depth)? {
            return Ok(true);
        }
        stack.extend(children.into_iter().map(|c| (c, depth + 1)));
    }
    Ok(false)
}

/// The call as the crate takes it. Arguments the crate cannot hold (nested
/// past the ceiling, or not JSON at all) are the refusal the reference's
/// step 2 answers, and the call goes on without them.
fn tool_call_of(
    tool_call: &Bound<'_, PyAny>,
    constants: &DispatchConstants,
) -> PyResult<(ToolCall, Option<ArgumentRefusal>)> {
    let py = tool_call.py();
    let arguments = tool_call.getattr("arguments")?;
    let id: String = tool_call.getattr("id")?.extract()?;
    let name: String = tool_call.getattr("name")?.extract()?;
    let flag = |field: &str| -> PyResult<bool> { tool_call.getattr(field)?.is_truthy() };
    let truncated_by_output_cap = flag("truncated_by_output_cap")?;
    let args_partial_truncated = flag("args_partial_truncated")?;
    let empty = || ToolCall {
        id: id.clone(),
        name: name.clone(),
        arguments: Map::new(),
        truncated_by_output_cap,
        args_partial_truncated,
    };
    if nesting_exceeds_py(&arguments, constants.max_data_nesting_depth)? {
        return Ok((empty(), Some(ArgumentRefusal::TooDeep)));
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("ensure_ascii", false)?;
    if let Err(error) = py
        .import("json")?
        .call_method("dumps", (&arguments,), Some(&kwargs))
    {
        if error.is_instance_of::<PyTypeError>(py)
            || error.is_instance_of::<pyo3::exceptions::PyValueError>(py)
        {
            let message = error.value(py).str()?.to_string();
            return Ok((empty(), Some(ArgumentRefusal::NotJson(message))));
        }
        return Err(error);
    }
    let call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    Ok((call, None))
}

/// A decision of the host's gate, read field by field.
fn decision_of(value: &Bound<'_, PyAny>) -> PyResult<ToolPermissionDecision> {
    let member = |name: &str| -> PyResult<String> {
        crate::compat::convert::enum_value(&value.getattr(name)?)
    };
    let outcome = member("outcome")?;
    let outcome = ToolPermissionOutcome::from_value(&outcome)
        .ok_or_else(|| PyTypeError::new_err(format!("{outcome:?} is not a permission outcome")))?;
    let stage = member("stage")?;
    let stage = PermissionStage::from_value(&stage)
        .ok_or_else(|| PyTypeError::new_err(format!("{stage:?} is not a permission stage")))?;
    let reason: String = value.getattr("reason")?.extract()?;
    let modified = value.getattr("modified_input")?;
    let modified_input = if modified.is_none() {
        None
    } else {
        Some(Map::<String, Value>::from_host(&modified)?)
    };
    let token = value.getattr("approval_token")?;
    let approval_token = if token.is_none() {
        None
    } else {
        Some(token.extract()?)
    };
    let mut decision = ToolPermissionDecision::allow();
    decision.outcome = outcome;
    decision.reason = reason;
    decision.stage = stage;
    decision.modified_input = modified_input;
    decision.approval_token = approval_token;
    Ok(decision)
}

// --- the host's gate ------------------------------------------------------------------------

/// `await self._gate.check(...)` on the object the dispatcher was built
/// with.
struct HostGate {
    gate: Arc<Py<PyAny>>,
    hooks: Arc<Py<PyAny>>,
    drive: Drive,
}

impl DispatchGate for HostGate {
    fn check<'a>(
        &'a self,
        _cx: &'a CallCx,
        tool: &'a Arc<dyn Tool>,
        arguments: &'a Map<String, Value>,
        ctx: &'a ToolContext,
        args: CheckArgs<'a>,
    ) -> BoxFuture<'a, Result<ToolPermissionDecision, PortError>> {
        let gate = self.gate.clone();
        let hooks = self.hooks.clone();
        let tool = tool.host_object();
        let arguments = arguments.clone();
        let ctx = ctx.clone();
        let policy = args.visibility_policy.cloned();
        let whitelist: Option<Vec<String>> = args.subagent_whitelist.map(<[String]>::to_vec);
        let child_run = args.child_run;
        let skip = args.skip_pre_tool_approval;
        let call = self.drive.inline(
            move |py| {
                let kwargs = PyDict::new(py);
                match tool {
                    Some(tool) => kwargs.set_item("tool", tool.to_host(py)?)?,
                    None => return Err(unbuilt("a native tool handed to the host's gate")),
                }
                kwargs.set_item("arguments", arguments.to_host(py)?)?;
                kwargs.set_item("ctx", ctx.to_host(py)?)?;
                match policy {
                    Some(policy) => kwargs.set_item("visibility_policy", policy.to_host(py)?)?,
                    None => kwargs.set_item("visibility_policy", py.None())?,
                }
                match whitelist {
                    Some(names) => {
                        kwargs.set_item("subagent_whitelist", PyFrozenSet::new(py, names)?)?
                    }
                    None => kwargs.set_item("subagent_whitelist", py.None())?,
                }
                kwargs.set_item("child_run", child_run)?;
                kwargs.set_item("hook_manager", hooks.bind(py))?;
                kwargs.set_item("skip_pre_tool_approval", skip)?;
                Ok(gate
                    .bind(py)
                    .call_method("check", (), Some(&kwargs))?
                    .unbind())
            },
            |py, value| decision_of(&value).map_err(|e| port_error_from_py(py, e)),
        );
        Box::pin(call)
    }
}

// --- what a raised exception carries ----------------------------------------------------------

/// The host's exception behind a raised error, when it came from the host.
fn origin_of<'py>(py: Python<'py>, raised: &Raised) -> Option<Bound<'py, PyAny>> {
    let origin = raised.origin()?;
    let host = origin.downcast_ref::<crate::rt::host_error::PyOrigin>()?;
    Some(host.0.bind(py).clone())
}

struct HostRaisedReader;

impl RaisedReader for HostRaisedReader {
    fn structured_error(&self, raised: &Raised) -> Option<Map<String, Value>> {
        crate::rt::gil::py_enter(|py| {
            let exc = origin_of(py, raised)?;
            let value = exc.getattr("structured_error").ok()?;
            let dict = value.cast::<PyDict>().ok()?;
            Map::<String, Value>::from_host(dict.as_any()).ok()
        })
    }

    fn ask_user_payload(&self, raised: &Raised) -> Result<Option<Map<String, Value>>, PortError> {
        crate::rt::gil::py_enter(|py| {
            let Some(exc) = origin_of(py, raised) else {
                return Ok(None);
            };
            let dumped = exc
                .getattr("payload")
                .and_then(|p| p.call_method0("model_dump"))
                .map_err(|e| port_error_from_py(py, e))?;
            Map::<String, Value>::from_host(&dumped)
                .map(Some)
                .map_err(|e| port_error_from_py(py, e))
        })
    }

    fn external_call_payload(
        &self,
        raised: &Raised,
    ) -> Result<Option<Map<String, Value>>, PortError> {
        crate::rt::gil::py_enter(|py| {
            let Some(exc) = origin_of(py, raised) else {
                return Ok(None);
            };
            // `dict(pause.payload)`.
            let copied = exc
                .getattr("payload")
                .and_then(|p| py.get_type::<PyDict>().call1((p,)))
                .map_err(|e| port_error_from_py(py, e))?;
            Map::<String, Value>::from_host(&copied)
                .map(Some)
                .map_err(|e| port_error_from_py(py, e))
        })
    }
}

// --- the outcome ----------------------------------------------------------------------------

/// The crate's outcome as the reference's `DispatchOutcome`, carrying the
/// host's own call object.
pub(crate) fn outcome_to_py(
    py: Python<'_>,
    tool_call: &Py<PyAny>,
    outcome: DispatchOutcome,
) -> PyResult<Py<PyAny>> {
    let opt_str = |v: Option<String>| -> Py<PyAny> {
        match v {
            Some(s) => PyString::new(py, &s).into_any().unbind(),
            None => py.None(),
        }
    };
    let opt_map = |v: Option<Map<String, Value>>| -> PyResult<Py<PyAny>> {
        match v {
            Some(m) => json_to_py(py, &Value::Object(m)),
            None => Ok(py.None()),
        }
    };
    if !outcome.evidence_records.is_empty() || outcome.evidence_producer.is_some() {
        return Err(unbuilt(
            "typed evidence on an outcome of the native dispatcher",
        ));
    }
    let error_kind = match outcome.error_kind {
        Some(kind) => facade_attr(py, MODULE, "DispatchErrorKind")?
            .call1((kind.as_str(),))?
            .unbind(),
        None => py.None(),
    };
    let images: Vec<Py<PyAny>> = outcome
        .images
        .iter()
        .map(|image| model_to_host(py, "protocore.contracts.types.ToolResultImage", image))
        .collect::<PyResult<_>>()?;
    let values: Vec<Py<PyAny>> = vec![
        tool_call.clone_ref(py),
        outcome
            .success
            .into_pyobject(py)?
            .to_owned()
            .into_any()
            .unbind(),
        PyString::new(py, &outcome.content).into_any().unbind(),
        outcome
            .is_error
            .into_pyobject(py)?
            .to_owned()
            .into_any()
            .unbind(),
        error_kind,
        outcome
            .approval_required
            .into_pyobject(py)?
            .to_owned()
            .into_any()
            .unbind(),
        opt_str(outcome.approval_token),
        outcome
            .ask_user_required
            .into_pyobject(py)?
            .to_owned()
            .into_any()
            .unbind(),
        opt_map(outcome.ask_user_payload)?,
        outcome
            .external_call_required
            .into_pyobject(py)?
            .to_owned()
            .into_any()
            .unbind(),
        opt_map(outcome.external_call_payload)?,
        outcome.duration_ms.into_pyobject(py)?.into_any().unbind(),
        opt_map(outcome.metadata)?,
        PyTuple::empty(py).into_any().unbind(),
        py.None(),
        opt_str(outcome.canonical_content),
        opt_map(outcome.ui_payload)?,
        opt_str(outcome.canonical_ref),
        opt_str(outcome.path),
        PyTuple::new(py, images)?.into_any().unbind(),
        opt_str(outcome.replay_message),
    ];
    Ok(Py::new(py, PyDispatchOutcome::of(values))?.into_any())
}

// --- the dispatch ---------------------------------------------------------------------------

struct Read {
    tool_call: ToolCall,
    refusal: Option<ArgumentRefusal>,
    ctx: ToolContext,
    state: Option<Py<PyRunScopedState>>,
    policy: ToolVisibilityPolicy,
    timeout_seconds: i64,
    whitelist: Option<Vec<String>>,
    child_run: bool,
    preapproved: Option<String>,
    constants: DispatchConstants,
    disabled_texts: Option<protocore::runtime::tool_permission::DisabledRefusalTexts>,
    roles: Arc<ToolRoleMap>,
    registry: Arc<dyn protocore::ports::tools::ToolRegistry>,
    hooks: Option<Arc<dyn protocore::ports::hooks::HookManager>>,
    counter: Option<Arc<dyn protocore::ports::stores::RunToolErrorCounter>>,
    classifier: Option<Arc<dyn protocore::ports::policy::ResilienceClassifier>>,
    blobs: Option<Arc<dyn protocore::ports::stores::BlobStore>>,
    lifecycle: Option<Arc<dyn protocore::ports::hooks::LifecycleRegistry>>,
    on_start: Option<Arc<Py<PyAny>>>,
    /// The caller gave `admit_evidence`.
    admit_given: bool,
    policy_object: HostValue,
    gate: Arc<Py<PyAny>>,
    hooks_object: Arc<Py<PyAny>>,
    ports: Arc<arc_swap::ArcSwap<protocore::ports::Ports>>,
    call_object: Arc<Py<PyAny>>,
}

struct DispatchCall {
    dispatcher: Py<PyToolDispatcher>,
    args: Py<PyDict>,
    host_call: Py<PyAny>,
    read: Option<Read>,
}

fn opt<'py>(args: &Bound<'py, PyDict>, name: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    Ok(args.get_item(name)?.filter(|v| !v.is_none()))
}

pub(super) fn roles_of(roles: &Bound<'_, PyAny>) -> PyResult<Arc<ToolRoleMap>> {
    match roles.cast::<PyToolRoleMap>() {
        Ok(native) => Ok(Arc::new(native.get().inner.clone())),
        Err(_) => Err(unbuilt(
            "a ToolDispatcher over a roles map that is not the native ToolRoleMap",
        )),
    }
}

impl TurnBody for DispatchCall {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let args = self.args.bind(py);
        let me = self.dispatcher.bind(py).borrow();
        let ctx_obj = args
            .get_item("ctx")?
            .ok_or_else(|| PyTypeError::new_err("dispatch() missing keyword argument 'ctx'"))?;
        let constants = constants_of(&ctx_obj)?;
        let (tool_call, refusal) = tool_call_of(self.host_call.bind(py), &constants)?;
        let ctx = tool_context_of(&ctx_obj)?;
        let state = ctx_obj
            .getattr("run_state")?
            .cast_into::<PyRunScopedState>()
            .ok()
            .map(Bound::unbind);
        let policy_obj = args.get_item("visibility_policy")?.ok_or_else(|| {
            PyTypeError::new_err("dispatch() missing keyword argument 'visibility_policy'")
        })?;
        let policy: ToolVisibilityPolicy = model_from_host(
            &policy_obj,
            "protocore.contracts.tool_registry.ToolVisibilityPolicy",
        )?;
        let disabled_texts = if policy.run_disabled.is_empty() {
            None
        } else {
            Some(super::permission::disabled_texts_of(&ctx_obj)?)
        };
        let timeout_seconds: i64 = args
            .get_item("timeout_seconds")?
            .ok_or_else(|| {
                PyTypeError::new_err("dispatch() missing keyword argument 'timeout_seconds'")
            })?
            .extract()?;
        // `_declared_allowlist(subagent_whitelist)`.
        let whitelist = match opt(args, "subagent_whitelist")? {
            None => None,
            Some(items) => {
                let mut names: Vec<String> = items
                    .try_iter()?
                    .map(|n| n.and_then(|n| n.extract::<String>()))
                    .collect::<PyResult<_>>()?;
                names.sort();
                names.dedup();
                (!names.is_empty()).then_some(names)
            }
        };
        let child_run = match opt(args, "child_run")? {
            Some(v) => v.is_truthy()?,
            None => false,
        };
        let preapproved = match opt(args, "preapproved_tool_call_id")? {
            Some(v) => Some(v.extract::<String>()?),
            None => None,
        };
        let some = |value: &Py<PyAny>| -> Option<Bound<'_, PyAny>> {
            let bound = value.bind(py).clone();
            (!bound.is_none()).then_some(bound)
        };
        self.read = Some(Read {
            tool_call,
            refusal,
            ctx,
            state,
            policy,
            timeout_seconds,
            whitelist,
            child_run,
            preapproved,
            constants,
            disabled_texts,
            roles: roles_of(me.roles.bind(py))?,
            registry: detect::tool_registry(me.registry.bind(py)),
            hooks: some(&me.hooks).map(|h| detect::hook_manager(&h)),
            counter: some(&me.counter).map(|c| detect::run_tool_error_counter(&c)),
            classifier: some(&me.classifier).map(|c| detect::resilience_classifier(&c)),
            blobs: some(&me.blob_store).map(|b| detect::blob_store(&b)),
            lifecycle: opt(args, "lifecycle")?.map(|l| detect::lifecycle_registry(&l)),
            on_start: opt(args, "on_dispatch_start")?.map(|f| Arc::new(f.unbind())),
            admit_given: opt(args, "admit_evidence")?.is_some(),
            policy_object: host_value(&policy_obj),
            gate: Arc::new(me.gate.clone_ref(py)),
            hooks_object: Arc::new(me.hooks.clone_ref(py)),
            ports: crate::rt::callable::no_ports(py),
            call_object: Arc::new(self.host_call.clone_ref(py)),
        });
        Ok(())
    }

    fn events(&self) -> crate::rt::drive::EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let DispatchCall {
            dispatcher: _,
            host_call,
            read,
            ..
        } = *self;
        let read = read.expect("admitted");
        Box::pin(async move {
            let timer: Arc<Box<dyn protocore::exec::clock::Timer>> =
                Arc::new(Box::new(PyLoopTimer::new(drive.clone())));
            let native = core::ToolDispatcher {
                registry: read.registry.clone(),
                gate: Arc::new(HostGate {
                    gate: read.gate.clone(),
                    hooks: read.hooks_object.clone(),
                    drive: drive.clone(),
                }),
                hooks: read.hooks.clone(),
                tool_error_counter: ErrorCounter::Given(read.counter.clone()),
                roles: read.roles.clone(),
                classifier: read.classifier.clone(),
                blob_store: read.blobs.clone(),
                lifecycle: read.lifecycle.clone(),
                rc: Arc::new(LoopConstants::default()),
                timer,
            };
            let ports = read.ports.clone();
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = CallCx::new(
                scope,
                ports,
                drive.id(),
                read.ctx.run_id.clone(),
                read.ctx.tenant_id.clone(),
            );
            let on_start = read.on_start.clone().map(|callable| {
                let call_obj = read.call_object.clone();
                let started = drive.inline(
                    move |py| Ok(callable.bind(py).call1((call_obj.bind(py),))?.unbind()),
                    |_py, _value| Ok(()),
                );
                Box::pin(async move { started.await.map_err(TurnError::from) })
                    as BoxFuture<'_, Result<(), TurnError>>
            });
            // The host's `admit_evidence` is a synchronous Python callable;
            // the dispatch runs off the loop's thread and takes no GIL for
            // it, so a call that must admit through it is refused loudly.
            let host_admit = |_records: &[protocore::contracts::evidence::EvidenceRecord],
                              _producer: &protocore::contracts::evidence::EvidenceProducerBinding| {
                Err(protocore::runtime::tool_dispatch::EvidenceRefusal::Turn(
                    TurnError::unbuilt(
                        "dispatch",
                        "admit_evidence of a host's ToolDispatcher.dispatch",
                    ),
                ))
            };
            let args = DispatchArgs {
                visibility_policy: &read.policy,
                timeout_seconds: read.timeout_seconds,
                subagent_whitelist: read.whitelist.as_deref(),
                child_run: read.child_run,
                preapproved_tool_call_id: read.preapproved.as_deref(),
                on_dispatch_start: on_start,
                constants: Some(read.constants),
                disabled_texts: read.disabled_texts.clone(),
                argument_refusal: read.refusal.clone(),
                visibility_policy_object: Some(read.policy_object.clone()),
                admit_evidence: read.admit_given.then_some(
                    &host_admit as &protocore::runtime::tool_dispatch::EvidenceAdmitter<'_>,
                ),
            };
            let mut events = Vec::new();
            let result = native
                .dispatch(&cx, &read.tool_call, read.ctx.clone(), args, &mut events)
                .await;
            // What the crate wrote into the run's state reaches the host's
            // object, on every way out.
            if let Some(handle) = read.ctx.run_state.clone() {
                crate::rt::gil::py_enter(|py| {
                    if let Some(state) = host_state(py, &handle) {
                        let _ = crate::bind::contracts_core::run_state::push_native_writes(
                            &state, &handle,
                        );
                    }
                });
            }
            drop(read.state);
            match result {
                Ok(outcome) => Ok(Some(Box::new(Dispatched {
                    tool_call: host_call,
                    events,
                    outcome,
                }) as Box<dyn IntoPy>)),
                Err(error) => Err(failure_of(error)),
            }
        })
    }
}

pub(super) fn failure_of(error: TurnError) -> TurnFailure {
    match error {
        TurnError::Port(err) => TurnFailure::Port(err),
        TurnError::Cancelled => TurnFailure::Cancelled,
        TurnError::Closed => TurnFailure::Closed,
        TurnError::Unbuilt { area, what } => TurnFailure::Raise(Box::new(move |_py| {
            note_unbuilt_hit();
            UnbuiltError::new_err(format!(
                "{what} is not built yet: its native translation (area {area}) has not landed \
                 in this wheel"
            ))
        })),
        other => {
            let message = other.to_string();
            TurnFailure::Raise(Box::new(move |_py| {
                pyo3::exceptions::PyRuntimeError::new_err(message)
            }))
        }
    }
}

struct Dispatched {
    tool_call: Py<PyAny>,
    events: Vec<TurnEvent>,
    outcome: DispatchOutcome,
}

impl IntoPy for Dispatched {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let Dispatched {
            tool_call,
            events,
            outcome,
        } = *self;
        let items = PyList::empty(py);
        for event in events {
            items.append(crate::bind::leaves::events::turn_event_to_py(py, event)?)?;
        }
        items.append(outcome_to_py(py, &tool_call, outcome)?)?;
        Ok(items.into_any().unbind())
    }
}

/// A module of the extension's own Python helpers: its code is filed under
/// the extension's file, where it lives.
pub(super) fn helper_module<'py>(
    py: Python<'py>,
    code: &std::ffi::CStr,
    name: &std::ffi::CStr,
) -> PyResult<Bound<'py, PyModule>> {
    let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
    let file = std::ffi::CString::new(file)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    PyModule::from_code(py, code, &file, name)
}

/// `async for item in dispatcher.dispatch(...)`: the native call, awaited
/// at the first step, and its items in order.
fn items_generator(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _dispatch_items(start, kwargs):\n    for item in await start(**kwargs):\n        yield item\n";
        let module = helper_module(py, code, c"protocore._rs._dispatch_items")?;
        Ok(module.getattr("_dispatch_items")?.unbind())
    })?;
    Ok(made.bind(py))
}

/// A call context for a helper the host calls synchronously: no drive, so
/// a port it reaches is called on this thread.
fn sync_cx(py: Python<'_>) -> CallCx {
    use protocore::ports::drive::{DriveId, NativeDrive};
    let (scope, _events) = NativeDrive::open();
    let scope: Arc<dyn protocore::ports::DriveScope> = scope;
    CallCx::new(
        scope,
        crate::rt::callable::no_ports(py),
        DriveId::next(),
        String::new(),
        String::new(),
    )
}

// --- the class ------------------------------------------------------------------------------

/// Orchestrates the 7-step tool-call lifecycle.
#[pyclass(
    subclass,
    dict,
    name = "ToolDispatcher",
    module = "protocore.runtime.tool_dispatch"
)]
pub(crate) struct PyToolDispatcher {
    registry: Py<PyAny>,
    gate: Py<PyAny>,
    hooks: Py<PyAny>,
    counter: Py<PyAny>,
    roles: Py<PyAny>,
    classifier: Py<PyAny>,
    blob_store: Py<PyAny>,
}

crate::gc::gc_class!(PyToolDispatcher {
    traverse: [
        registry, gate, hooks, counter, roles, classifier, blob_store
    ]
});

/// The pin's signature of `ToolDispatcher.__init__`, as
/// `interpreter::check_call` takes it.
const INIT_SIGNATURE: &str = "self, *, registry, permission_gate, hook_manager=None, \
     tool_error_counter=None, roles=None, resilience_classifier=None, blob_store=None";

impl PyToolDispatcher {
    /// The state the pin's `__init__` assigns from these keywords (a
    /// missing one, or `None`, as its default).
    fn from_keywords(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let get = |name: &str| -> PyResult<Option<Py<PyAny>>> {
            Ok(match kwargs {
                Some(kw) => kw
                    .get_item(name)?
                    .filter(|v| !v.is_none())
                    .map(Bound::unbind),
                None => None,
            })
        };
        let roles = match get("roles")? {
            Some(roles) => roles,
            None => facade_attr(py, ROLES_MODULE, "EMPTY_TOOL_ROLE_MAP")?.unbind(),
        };
        let none = || py.None();
        Ok(Self {
            registry: get("registry")?.unwrap_or_else(none),
            gate: get("permission_gate")?.unwrap_or_else(none),
            hooks: get("hook_manager")?.unwrap_or_else(none),
            counter: get("tool_error_counter")?.unwrap_or_else(none),
            roles,
            classifier: get("resilience_classifier")?.unwrap_or_else(none),
            blob_store: get("blob_store")?.unwrap_or_else(none),
        })
    }
}

#[pymethods]
impl PyToolDispatcher {
    /// `object.__setattr__`, except a private step or state of the pin's
    /// dispatcher that the native one never reads: the write is
    /// `UnbuiltError` (`surface/unbuilt/overrides.rs`), not a value nothing
    /// reads. Native, so an assignment costs no Python frame. The class's
    /// `__setattr__` once the refusals are installed
    /// (`overrides::install_refusing_setattr`), a method rather than the
    /// slot, so `object.__setattr__` on an object of a subclass is the
    /// generic write on every interpreter, as on the pin.
    #[pyo3(name = "__protocore_refusing_setattr__")]
    fn refusing_setattr(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if let Ok(text) = name.extract::<&str>() {
            crate::surface::unbuilt::overrides::refuse_assignment(
                slf.as_any(),
                "protocore.runtime.tool_dispatch",
                "ToolDispatcher",
                text,
            )?;
        }
        crate::rt::pyobj::generic_setattr(slf.as_any(), name, Some(value))
    }

    /// `ToolDispatcher(*, registry, permission_gate, hook_manager=None,
    /// tool_error_counter=None, roles=None, resilience_classifier=None,
    /// blob_store=None)`. A subclass with its own `__init__` is built from
    /// whatever of these it was given, as `object.__new__` takes anything.
    #[new]
    #[classmethod]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        cls: &Bound<'_, pyo3::types::PyType>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let py = cls.py();
        let exact = cls.is(py.get_type::<PyToolDispatcher>());
        if exact {
            // Bound as the pin's signature binds it, before anything is read.
            crate::types::interpreter::check_method_call(
                py,
                "ToolDispatcher.__init__",
                INIT_SIGNATURE,
                args,
                kwargs,
            )?;
        }
        Self::from_keywords(py, kwargs)
    }

    /// What a subclass's `super().__init__(registry=..., ...)` reaches: the
    /// pin's `__init__` binds the arguments by its signature and assigns
    /// every attribute (`tool_dispatch.py:834-859`). The native class itself
    /// made its state in `__new__` from the same arguments, so for it this
    /// does nothing.
    #[pyo3(signature = (*args, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let py = slf.py();
        if slf.get_type().is(py.get_type::<PyToolDispatcher>()) {
            return Ok(());
        }
        crate::types::interpreter::check_method_call(
            py,
            "ToolDispatcher.__init__",
            INIT_SIGNATURE,
            args,
            kwargs,
        )?;
        let made = Self::from_keywords(py, kwargs)?;
        *slf.borrow_mut() = made;
        super::host_dispatcher::watch::changed();
        Ok(())
    }

    #[getter]
    fn _registry(&self, py: Python<'_>) -> Py<PyAny> {
        self.registry.clone_ref(py)
    }
    #[getter]
    fn _gate(&self, py: Python<'_>) -> Py<PyAny> {
        self.gate.clone_ref(py)
    }
    #[getter]
    fn _hooks(&self, py: Python<'_>) -> Py<PyAny> {
        self.hooks.clone_ref(py)
    }
    #[getter]
    fn _tool_error_counter(&self, py: Python<'_>) -> Py<PyAny> {
        self.counter.clone_ref(py)
    }
    #[getter]
    fn _roles(&self, py: Python<'_>) -> Py<PyAny> {
        self.roles.clone_ref(py)
    }
    #[getter]
    fn _resilience_classifier(&self, py: Python<'_>) -> Py<PyAny> {
        self.classifier.clone_ref(py)
    }
    #[getter]
    fn _blob_store(&self, py: Python<'_>) -> Py<PyAny> {
        self.blob_store.clone_ref(py)
    }

    // The attributes are the pin's plain instance attributes: a subclass's
    // `__init__` assigns them (`self._roles = ...`). An assignment moves the
    // dispatcher watch, as a change of the instance dictionary would.
    #[setter(_registry)]
    fn set_registry_attr(&mut self, value: Py<PyAny>) {
        self.registry = value;
        super::host_dispatcher::watch::changed();
    }
    #[setter(_gate)]
    fn set_gate_attr(&mut self, value: Py<PyAny>) {
        self.gate = value;
        super::host_dispatcher::watch::changed();
    }
    #[setter(_hooks)]
    fn set_hooks_attr(&mut self, value: Py<PyAny>) {
        self.hooks = value;
        super::host_dispatcher::watch::changed();
    }
    #[setter(_tool_error_counter)]
    fn set_counter_attr(&mut self, value: Py<PyAny>) {
        self.counter = value;
        super::host_dispatcher::watch::changed();
    }
    #[setter(_roles)]
    fn set_roles_attr(&mut self, value: Py<PyAny>) {
        self.roles = value;
        super::host_dispatcher::watch::changed();
    }
    #[setter(_resilience_classifier)]
    fn set_classifier_attr(&mut self, value: Py<PyAny>) {
        self.classifier = value;
        super::host_dispatcher::watch::changed();
    }
    #[setter(_blob_store)]
    fn set_blob_store_attr(&mut self, value: Py<PyAny>) {
        self.blob_store = value;
        super::host_dispatcher::watch::changed();
    }

    /// `_is_string_type_error(kind, message)`.
    #[staticmethod]
    fn _is_string_type_error(kind: &Bound<'_, PyAny>, message: &str) -> bool {
        let _ = kind;
        core::is_string_type_error(message)
    }

    /// `_normalize_error_text(message)`.
    #[staticmethod]
    fn _normalize_error_text(message: &str) -> String {
        core::normalize_error_text(message)
    }

    /// `_resolve_error_attribution_run_id(ctx)`.
    #[staticmethod]
    fn _resolve_error_attribution_run_id(ctx: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let state = ctx.getattr("run_state")?;
        if !state.is_none() {
            let root = state.getattr("root_run_id")?;
            if root.is_truthy()? {
                return Ok(root.unbind());
            }
        }
        Ok(ctx.getattr("run_id")?.unbind())
    }

    /// `_is_transport_down(message, tool_name, classifier)`.
    #[staticmethod]
    fn _is_transport_down(
        py: Python<'_>,
        message: &str,
        tool_name: Option<String>,
        classifier: Option<Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        let classifier = classifier
            .filter(|c| !c.is_none())
            .map(|c| detect::resilience_classifier(&c));
        core::is_transport_down(
            &sync_cx(py),
            message,
            tool_name.as_deref(),
            classifier.as_deref(),
        )
        .map_err(|e| crate::rt::host_error::port_error_into_py(py, &e))
    }

    /// `_error_signature(kind, message, tool_name=None, roles=EMPTY_TOOL_ROLE_MAP, classifier=None)`.
    #[classmethod]
    #[pyo3(signature = (kind, message, tool_name=None, roles=None, classifier=None))]
    fn _error_signature(
        cls: &Bound<'_, pyo3::types::PyType>,
        kind: &Bound<'_, PyAny>,
        message: &str,
        tool_name: Option<String>,
        roles: Option<Bound<'_, PyAny>>,
        classifier: Option<Bound<'_, PyAny>>,
    ) -> PyResult<String> {
        let py = cls.py();
        let value = crate::compat::convert::enum_value(kind)?;
        let kind = core::DispatchErrorKind::parse(&value).ok_or_else(|| {
            PyTypeError::new_err(format!("{value:?} is not a dispatch error kind"))
        })?;
        let roles = match roles {
            Some(roles) => roles_of(&roles)?,
            None => roles_of(&facade_attr(py, ROLES_MODULE, "EMPTY_TOOL_ROLE_MAP")?)?,
        };
        let classifier = classifier
            .filter(|c| !c.is_none())
            .map(|c| detect::resilience_classifier(&c));
        core::error_signature(
            &sync_cx(py),
            kind,
            message,
            tool_name.as_deref(),
            &roles,
            classifier.as_deref(),
        )
        .map_err(|e| crate::rt::host_error::port_error_into_py(py, &e))
    }

    /// `_consume_transport_down_injection_signal(ctx)`.
    #[classmethod]
    fn _consume_transport_down_injection_signal(
        _cls: &Bound<'_, pyo3::types::PyType>,
        ctx: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        consume_transport_down_injection_signal(&ctx.getattr("run_state")?)
    }

    /// Drive one dispatch lifecycle: the events, then the outcome.
    #[pyo3(signature = (*args, **kwargs))]
    fn dispatch(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let given = kwargs;
        let kwargs = match kwargs {
            Some(k) => k.copy()?,
            None => PyDict::new(py),
        };
        crate::types::interpreter::check_method_call(
            py,
            "ToolDispatcher.dispatch",
            "self, *, tool_call, ctx, visibility_policy, timeout_seconds, subagent_whitelist=None, \
             child_run=None, preapproved_tool_call_id=None, admit_evidence=None, \
             on_dispatch_start=None, lifecycle=None",
            args,
            given,
        )?;
        let start = slf.getattr("_native_dispatch")?;
        Ok(items_generator(py)?.call1((start, kwargs))?.unbind())
    }

    /// The awaitable of one dispatch, as a list of its items.
    #[pyo3(signature = (**kwargs))]
    fn _native_dispatch(
        slf: &Bound<'_, Self>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let args = match kwargs {
            Some(k) => k.copy()?,
            None => PyDict::new(py),
        };
        let host_call = args
            .get_item("tool_call")?
            .ok_or_else(|| PyTypeError::new_err("dispatch() missing keyword argument 'tool_call'"))?
            .unbind();
        let body = DispatchCall {
            dispatcher: slf.clone().unbind(),
            args: args.unbind(),
            host_call,
            read: None,
        };
        Ok(host_awaitable(py, Box::new(body))?.into_any())
    }
}

/// `consume_transport_down_injection_signal(state)`.
#[pyfunction]
fn consume_transport_down_injection_signal(state: &Bound<'_, PyAny>) -> PyResult<bool> {
    if state.is_none()
        || !state
            .getattr("transport_down_injection_pending")?
            .is_truthy()?
    {
        return Ok(false);
    }
    state.setattr("transport_down_injection_pending", false)?;
    Ok(true)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    core::install_raised_reader(Arc::new(HostRaisedReader));
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyDispatchOutcome>()?;
    ns.add_class::<PyToolDispatcher>()?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(consume_transport_down_injection_signal, &ns)?,
    )?;
    ns.add(
        "DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY",
        core::DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY,
    )?;
    ns.add(
        "DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY",
        core::DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY,
    )?;
    ns.add(
        "DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY",
        core::DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY,
    )?;
    ns.add(
        "DISPATCH_STRUCTURED_ERROR_METADATA_KEY",
        core::DISPATCH_STRUCTURED_ERROR_METADATA_KEY,
    )?;
    ns.add(
        "STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY",
        core::STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY,
    )?;
    ns.add(
        "STRUCTURED_ERROR_REASON_KEY",
        core::STRUCTURED_ERROR_REASON_KEY,
    )?;
    ns.add(
        "TOOL_CALL_SOFT_CAP_METADATA_KEY",
        core::TOOL_CALL_SOFT_CAP_METADATA_KEY,
    )?;
    ns.add(
        "TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY",
        core::TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY,
    )?;
    ns.add(
        "_TOOL_CANCEL_DRAIN_FALLBACK_SECONDS",
        core::TOOL_CANCEL_DRAIN_FALLBACK_SECONDS,
    )?;
    ns.add("_UNKNOWN_TOOL_SUGGESTIONS", core::UNKNOWN_TOOL_SUGGESTIONS)?;
    ns.add(
        "_DEFAULT_CONSECUTIVE_ERROR_CAP",
        core::DEFAULT_CONSECUTIVE_ERROR_CAP,
    )?;
    ns.add(
        "_DEFAULT_TRANSPORT_DOWN_THRESHOLD",
        core::DEFAULT_TRANSPORT_DOWN_THRESHOLD,
    )?;
    ns.add(
        "_DEFAULT_STRING_TYPE_TERMINAL_CAP",
        core::DEFAULT_STRING_TYPE_TERMINAL_CAP,
    )?;
    ns.add(
        "_TRANSPORT_DOWN_CANONICAL_SUFFIX",
        core::TRANSPORT_DOWN_CANONICAL_SUFFIX,
    )?;
    ns.add(
        "_STRING_TYPE_CANONICAL_MARKER",
        core::STRING_TYPE_CANONICAL_MARKER,
    )?;
    Ok(())
}
