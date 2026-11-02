// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::HashSet;

use indexmap::IndexMap;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule};
use serde_json::Value;

use protocore::contracts::hooks::HookResult;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::runtime::tool_permission::{
    HELPERS_METADATA_KEY, HttpDnsAllowlistPolicy, PermissionStage, SIDE_EFFECT_HTTP,
    SIDE_EFFECT_SANDBOX, SIDE_EFFECT_STATE_ONLY, SIDE_EFFECT_WORKSPACE, ShellSafetyPolicyAdapter,
    ToolPermissionDecision, ToolPermissionOutcome, WorkspacePathPolicy, classify,
    default_side_effect_map, project_hook_result, whitelist_stage,
};

use crate::compat::{facade_member, json_to_py, py_to_value, register_submodule};
use crate::contracts::tool_registry::policy_from_py;
use crate::coroutine::{self, NativeCoroutine, await_py};
use crate::runtime::tool_preconditions::arguments_from_py;
use crate::runtime::tool_registry::string_sequence;

const FACADE: &str = "protocore.runtime.tool_permission";

/// The facade's interned outcome member, so a caller can compare by identity.
fn intern_outcome(py: Python<'_>, outcome: ToolPermissionOutcome) -> PyResult<Py<PyAny>> {
    facade_member(py, FACADE, "ToolPermissionOutcome", outcome.as_str())
}

/// The facade's interned stage member.
fn intern_stage(py: Python<'_>, stage: PermissionStage) -> PyResult<Py<PyAny>> {
    facade_member(py, FACADE, "PermissionStage", stage.as_str())
}

fn outcome_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ToolPermissionOutcome> {
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    ToolPermissionOutcome::parse(&text).ok_or_else(|| {
        crate::compat::pydantic_validation_error(
            obj.py(),
            "ToolPermissionOutcome",
            &format!("unknown outcome: {text}"),
        )
    })
}

fn stage_from_py(obj: Option<&Bound<'_, PyAny>>) -> PyResult<PermissionStage> {
    let Some(obj) = obj else {
        return Ok(PermissionStage::Default);
    };
    if obj.is_none() {
        return Ok(PermissionStage::Default);
    }
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    PermissionStage::parse(&text).ok_or_else(|| {
        crate::compat::pydantic_validation_error(
            obj.py(),
            "PermissionStage",
            &format!("unknown stage: {text}"),
        )
    })
}

/// The outcome envelope one gate run produces.
#[pyclass(
    frozen,
    subclass,
    name = "ToolPermissionDecision",
    module = "protocore.runtime.tool_permission"
)]
#[derive(Clone)]
pub(crate) struct PyToolPermissionDecision {
    pub(crate) inner: ToolPermissionDecision,
}

/// Hand a decision back as the native class.
pub(crate) fn decision_to_py(
    py: Python<'_>,
    decision: ToolPermissionDecision,
) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, PyToolPermissionDecision { inner: decision })?.into_any())
}

/// Read a decision off whatever a policy handed back.
///
/// A host may write its own policy and return anything with the same shape, so
/// the fields are read by attribute when the object is not the native class.
pub(crate) fn decision_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ToolPermissionDecision> {
    if let Ok(own) = obj.cast::<PyToolPermissionDecision>() {
        return Ok(own.get().inner.clone());
    }
    let outcome = outcome_from_py(&obj.getattr("outcome")?)?;
    let reason = obj
        .getattr("reason")
        .ok()
        .and_then(|value| value.extract::<String>().ok())
        .unwrap_or_default();
    let stage = stage_from_py(obj.getattr("stage").ok().as_ref())?;
    let modified_input = match obj.getattr("modified_input") {
        Ok(value) if !value.is_none() => Some(arguments_from_py(Some(&value))?),
        _ => None,
    };
    let approval_token = obj
        .getattr("approval_token")
        .ok()
        .and_then(|value| value.extract::<String>().ok());
    Ok(ToolPermissionDecision {
        outcome,
        reason,
        stage,
        modified_input,
        approval_token,
    })
}

#[pymethods]
impl PyToolPermissionDecision {
    #[classattr]
    fn __dataclass_fields__(py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::runtime::tool_dispatch::dataclass_fields(
            py,
            &[
                "outcome",
                "reason",
                "stage",
                "modified_input",
                "approval_token",
            ],
        )
    }

    #[new]
    #[pyo3(signature = (outcome, reason="".to_string(), stage=None, modified_input=None, approval_token=None))]
    fn new(
        outcome: Bound<'_, PyAny>,
        reason: String,
        stage: Option<Bound<'_, PyAny>>,
        modified_input: Option<Bound<'_, PyAny>>,
        approval_token: Option<String>,
    ) -> PyResult<Self> {
        let modified_input = match modified_input {
            Some(value) if !value.is_none() => Some(arguments_from_py(Some(&value))?),
            _ => None,
        };
        Ok(Self {
            inner: ToolPermissionDecision {
                outcome: outcome_from_py(&outcome)?,
                reason,
                stage: stage_from_py(stage.as_ref())?,
                modified_input,
                approval_token,
            },
        })
    }

    #[getter]
    fn outcome(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_outcome(py, self.inner.outcome)
    }
    #[getter]
    fn reason(&self) -> String {
        self.inner.reason.clone()
    }
    #[getter]
    fn stage(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_stage(py, self.inner.stage)
    }
    #[getter]
    fn modified_input(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.inner.modified_input {
            Some(map) => json_to_py(py, &Value::Object(map.clone().into_iter().collect())),
            None => Ok(py.None()),
        }
    }
    #[getter]
    fn approval_token(&self, py: Python<'_>) -> Py<PyAny> {
        match &self.inner.approval_token {
            Some(token) => token.into_pyobject(py).expect("a str").into_any().unbind(),
            None => py.None(),
        }
    }

    #[getter]
    fn allowed(&self) -> bool {
        self.inner.allowed()
    }
    #[getter]
    fn denied(&self) -> bool {
        self.inner.denied()
    }
    #[getter]
    fn requires_approval(&self) -> bool {
        self.inner.requires_approval()
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_dataclass_error(py))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "ToolPermissionDecision(outcome={}, reason={:?}, stage={})",
            self.inner.outcome.as_str(),
            self.inner.reason,
            self.inner.stage.as_str()
        )
    }
}

/// A frozen dataclass refuses an assignment with this class, not with the
/// validation error a frozen model raises.
fn frozen_dataclass_error(py: Python<'_>) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1(("cannot assign to field",))?))
    };
    built()
        .unwrap_or_else(|_| pyo3::exceptions::PyAttributeError::new_err("cannot assign to field"))
}

/// The shell deny list, wired to the sandbox class.
///
/// The policy is a field, and it is the one the caller passed: a host that
/// stacks its own deny patterns hands one in, and evaluating through the stock
/// one instead would quietly ignore the configuration it was given.
#[pyclass(
    frozen,
    subclass,
    name = "ShellSafetyPolicyAdapter",
    module = "protocore.runtime.tool_permission"
)]
pub(crate) struct PyShellSafetyPolicyAdapter {
    policy: Py<PyAny>,
}

#[pymethods]
impl PyShellSafetyPolicyAdapter {
    #[new]
    #[pyo3(signature = (policy=None))]
    fn new(py: Python<'_>, policy: Option<Bound<'_, PyAny>>) -> PyResult<Self> {
        let policy = match policy {
            Some(policy) if !policy.is_none() => policy,
            _ => py
                .import("protocore.safety.shell")?
                .getattr("DefaultShellSafetyPolicy")?
                .call0()?,
        };
        Ok(Self {
            policy: policy.unbind(),
        })
    }

    /// The deny-pattern policy this adapter evaluates with.
    #[getter]
    fn policy(&self, py: Python<'_>) -> Py<PyAny> {
        self.policy.clone_ref(py)
    }

    fn applies_to(&self, side_effect_class: &str) -> bool {
        ShellSafetyPolicyAdapter::applies_to(side_effect_class)
    }

    /// The shell command, read from the first alias that carries a string.
    ///
    /// The one logical `command` field arrives under any of its validation
    /// aliases, because the gate sees the raw arguments before the tool's own
    /// input model has resolved them. A value that is not a string is nothing
    /// to evaluate, and so is an absent one.
    #[staticmethod]
    #[pyo3(name = "_resolve_command")]
    fn resolve_command(arguments: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        let arguments = arguments_from_py(Some(arguments))?;
        Ok(ShellSafetyPolicyAdapter::resolve_command(&arguments).map(str::to_string))
    }

    fn evaluate(
        &self,
        py: Python<'_>,
        tool: Bound<'_, PyAny>,
        arguments: Option<Bound<'_, PyAny>>,
        ctx: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = (tool, ctx);
        let arguments = arguments_from_py(arguments.as_ref())?;
        let Some(command) = ShellSafetyPolicyAdapter::resolve_command(&arguments) else {
            return decision_to_py(py, ToolPermissionDecision::allow());
        };
        let verdict = self.policy.bind(py).call_method1("evaluate", (command,))?;
        // The verdict is compared to the member itself, not to its text: the
        // reference asks whether this is that verdict, and a policy that hands
        // back something merely equal to it has not said so.
        let deny = facade_member(py, "protocore.safety.shell", "ShellPolicyVerdict", "deny")?;
        let denied = verdict.getattr("verdict")?.is(deny.bind(py));
        if !denied {
            return decision_to_py(py, ToolPermissionDecision::allow());
        }
        let reason: String = verdict.getattr("reason")?.extract().unwrap_or_default();
        decision_to_py(
            py,
            ToolPermissionDecision::deny(reason, PermissionStage::SafetyPolicy),
        )
    }
}

/// A host allowlist for the http class.
#[pyclass(
    frozen,
    subclass,
    name = "HttpDnsAllowlistPolicy",
    module = "protocore.runtime.tool_permission"
)]
pub(crate) struct PyHttpDnsAllowlistPolicy {
    inner: HttpDnsAllowlistPolicy,
}

fn host_set(obj: Option<&Bound<'_, PyAny>>) -> PyResult<HashSet<String>> {
    Ok(string_sequence(obj)?
        .unwrap_or_default()
        .into_iter()
        .collect())
}

fn frozen_set(py: Python<'_>, entries: &HashSet<String>) -> PyResult<Py<PyAny>> {
    let mut sorted: Vec<&String> = entries.iter().collect();
    sorted.sort();
    Ok(PyFrozenSet::new(py, sorted)?.into_any().unbind())
}

#[pymethods]
impl PyHttpDnsAllowlistPolicy {
    #[new]
    #[pyo3(signature = (allowed_hosts=None, blocked_hosts=None))]
    fn new(
        allowed_hosts: Option<Bound<'_, PyAny>>,
        blocked_hosts: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: HttpDnsAllowlistPolicy::new(
                host_set(allowed_hosts.as_ref())?,
                host_set(blocked_hosts.as_ref())?,
            ),
        })
    }

    #[getter]
    fn allowed_hosts(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        frozen_set(py, &self.inner.allowed_hosts)
    }
    #[getter]
    fn blocked_hosts(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        frozen_set(py, &self.inner.blocked_hosts)
    }

    fn applies_to(&self, side_effect_class: &str) -> bool {
        HttpDnsAllowlistPolicy::applies_to(side_effect_class)
    }

    fn evaluate(
        &self,
        py: Python<'_>,
        tool: Bound<'_, PyAny>,
        arguments: Option<Bound<'_, PyAny>>,
        ctx: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = (tool, ctx);
        let arguments = arguments_from_py(arguments.as_ref())?;
        let decision = self
            .inner
            .evaluate(&arguments)
            .map_err(|err| pyo3::exceptions::PyValueError::new_err(err.0))?;
        decision_to_py(py, decision)
    }
}

/// A denied-prefix policy for the workspace class.
#[pyclass(
    frozen,
    subclass,
    name = "WorkspacePathPolicy",
    module = "protocore.runtime.tool_permission"
)]
pub(crate) struct PyWorkspacePathPolicy {
    inner: WorkspacePathPolicy,
}

#[pymethods]
impl PyWorkspacePathPolicy {
    #[new]
    #[pyo3(signature = (denied_path_prefixes=None))]
    fn new(denied_path_prefixes: Option<Bound<'_, PyAny>>) -> PyResult<Self> {
        Ok(Self {
            inner: WorkspacePathPolicy::new(host_set(denied_path_prefixes.as_ref())?),
        })
    }

    #[getter]
    fn denied_path_prefixes(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        frozen_set(py, &self.inner.denied_path_prefixes)
    }

    fn applies_to(&self, side_effect_class: &str) -> bool {
        WorkspacePathPolicy::applies_to(side_effect_class)
    }

    /// The workspace path, read from the first alias that carries a string.
    ///
    /// The one logical `path` field arrives under either of its validation
    /// aliases, because the gate sees the raw arguments before the tool's own
    /// input model has resolved them. A value that is not a string is nothing
    /// to evaluate, and so is an absent one.
    #[staticmethod]
    #[pyo3(name = "_resolve_path")]
    fn resolve_path(arguments: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        let arguments = arguments_from_py(Some(arguments))?;
        Ok(WorkspacePathPolicy::resolve_path(&arguments).map(str::to_string))
    }

    fn evaluate(
        &self,
        py: Python<'_>,
        tool: Bound<'_, PyAny>,
        arguments: Option<Bound<'_, PyAny>>,
        ctx: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = (tool, ctx);
        let arguments = arguments_from_py(arguments.as_ref())?;
        decision_to_py(py, self.inner.evaluate(&arguments))
    }
}

/// The class a tool declares for itself, when it declares one.
fn declared_side_effect(tool: &Bound<'_, PyAny>) -> Option<String> {
    tool.getattr("side_effect_class")
        .ok()
        .filter(|value| value.is_instance_of::<pyo3::types::PyString>())
        .and_then(|value| value.extract::<String>().ok())
}

/// Whether a session grant already covers this command.
///
/// A grant skips the approval prompt; it never overrides a denial. The widening
/// rules live in their own module and are asked for only once a grant is
/// actually present, so a run without grants never reaches for them.
/// Whether a session-wide grant already covers this call's command.
///
/// A grant skips the approval step only; a denial still stands.
#[pyfunction]
#[pyo3(name = "_session_grant_covers")]
fn session_grant_covers(ctx: &Bound<'_, PyAny>, arguments: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = ctx.py();
    let command = match arguments.cast::<PyDict>() {
        Ok(dict) => match dict.get_item("command")? {
            Some(value) if value.is_truthy()? => value.str()?.to_string(),
            _ => String::new(),
        },
        Err(_) => String::new(),
    };
    if command.is_empty() {
        return Ok(false);
    }
    let Ok(metadata) = ctx.getattr("metadata") else {
        return Ok(false);
    };
    let Ok(metadata) = metadata.cast::<PyDict>() else {
        return Ok(false);
    };
    let Some(bag) = metadata.get_item(HELPERS_METADATA_KEY)? else {
        return Ok(false);
    };
    let Ok(bag) = bag.cast::<PyDict>() else {
        return Ok(false);
    };
    let Some(raw_grants) = bag.get_item("session_grants")? else {
        return Ok(false);
    };
    if !raw_grants.is_truthy()? {
        return Ok(false);
    }
    let grant_covers = py
        .import("protocore.runtime.permission_widen")?
        .getattr("grant_covers")?;
    for grant in raw_grants.try_iter()? {
        if grant_covers
            .call1((grant?, command.as_str()))?
            .is_truthy()?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The four-stage permission pipeline.
///
/// A host stacks its own policies on top of the defaults with `register_policy`
/// — including the rate limit, which core leaves as a seam and never enforces
/// itself.
#[pyclass(
    frozen,
    subclass,
    name = "ToolPermissionGate",
    module = "protocore.runtime.tool_permission"
)]
pub(crate) struct PyToolPermissionGate {
    /// The policy stack, as the list the reference keeps it in.
    ///
    /// A host stacks its own onto it, and reads it back to see what a run will
    /// be judged by, so this is that list rather than a reading of it: an
    /// append from outside runs in the very next check.
    policies: Py<PyList>,
    /// The side-effect classification, as the mapping the reference keeps.
    ///
    /// A host declares a class for a tool name it registered, and reads the
    /// table back; a write into it is honoured by the next classification.
    side_effect_map: Py<PyDict>,
}

impl PyToolPermissionGate {
    /// The classification table, as the pairs of strings it is read for.
    ///
    /// An entry a caller wrote that is not a name and a class is passed over
    /// rather than refused: the reference reads this table with `get`, which
    /// says nothing about what else is in it.
    fn classification(&self, py: Python<'_>) -> IndexMap<String, String> {
        let mut out = IndexMap::new();
        for (key, value) in self.side_effect_map.bind(py).iter() {
            if let (Ok(name), Ok(class)) = (key.extract::<String>(), value.extract::<String>()) {
                out.insert(name, class);
            }
        }
        out
    }

    /// The policies to run, read off the stack in the order they were added.
    fn stack(&self, py: Python<'_>) -> Vec<Py<PyAny>> {
        self.policies
            .bind(py)
            .iter()
            .map(|policy| policy.unbind())
            .collect()
    }
}

#[pymethods]
impl PyToolPermissionGate {
    #[new]
    #[pyo3(signature = (*, policies=None, side_effect_map=None))]
    fn new(
        py: Python<'_>,
        policies: Option<Bound<'_, PyAny>>,
        side_effect_map: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let stack = match policies {
            Some(policies) if !policies.is_none() => {
                let list = PyList::empty(py);
                for policy in policies.try_iter()? {
                    list.append(policy?)?;
                }
                list
            }
            _ => Self::default_policies(py)?.bind(py).clone(),
        };
        let map = PyDict::new(py);
        match side_effect_map {
            Some(given) if !given.is_none() => {
                for (key, value) in given.cast::<PyDict>()?.iter() {
                    map.set_item(key, value)?;
                }
            }
            _ => {
                for (name, class) in default_side_effect_map() {
                    map.set_item(name, class)?;
                }
            }
        }
        Ok(Self {
            policies: stack.unbind(),
            side_effect_map: map.unbind(),
        })
    }

    /// The policy stack itself, in the order the policies run.
    #[getter]
    #[pyo3(name = "_policies")]
    fn policy_stack(&self, py: Python<'_>) -> Py<PyList> {
        self.policies.clone_ref(py)
    }

    /// The side-effect classification table itself, tool name to class.
    #[getter]
    #[pyo3(name = "_side_effect_map")]
    fn side_effect_table(&self, py: Python<'_>) -> Py<PyDict> {
        self.side_effect_map.clone_ref(py)
    }

    /// The stack a gate starts with when the caller names none.
    ///
    /// The shell deny patterns and nothing else: core configures no allowlist
    /// and no denied path prefix of its own, and a host stacks the ones its
    /// tenants need on top.
    #[staticmethod]
    #[pyo3(name = "_default_policies")]
    fn default_policies(py: Python<'_>) -> PyResult<Py<PyList>> {
        let shell = Py::new(py, PyShellSafetyPolicyAdapter::new(py, None)?)?.into_any();
        Ok(PyList::new(py, [shell])?.unbind())
    }

    /// Stack an additional policy; it runs after the defaults.
    fn register_policy(&self, py: Python<'_>, policy: Bound<'_, PyAny>) -> PyResult<()> {
        self.policies.bind(py).append(policy)
    }

    /// Declare the side-effect class for a tool name.
    fn set_side_effect_class(
        &self,
        py: Python<'_>,
        tool_name: String,
        side_effect_class: String,
    ) -> PyResult<()> {
        self.side_effect_map
            .bind(py)
            .set_item(tool_name, side_effect_class)
    }

    /// The side-effect class for a tool.
    fn classify(&self, py: Python<'_>, tool: Bound<'_, PyAny>) -> PyResult<String> {
        let declared = declared_side_effect(&tool);
        let name: String = tool.getattr("name")?.extract()?;
        Ok(classify(
            declared.as_deref(),
            &self.classification(py),
            &name,
        ))
    }

    /// Read a hook's verdict as a permission decision.
    ///
    /// An approval asked for in the modifications outranks the action, because
    /// a hook that allows the call and asks for a person to confirm it is
    /// asking for the pause and not for the call. A modification without a new
    /// input is an allow with the hook's reason attached: there is nothing to
    /// replace the arguments with, so they stand as they were.
    #[staticmethod]
    #[pyo3(name = "_project_hook_result")]
    fn project_hook_result_py(
        py: Python<'_>,
        hook_result: &Bound<'_, PyAny>,
        original_args: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = original_args;
        let result = hook_result_from_py(hook_result)?;
        decision_to_py(py, project_hook_result(&result))
    }

    /// Run the pipeline and hand back the first decision that is not allow.
    #[pyo3(signature = (*, tool, arguments, ctx, visibility_policy, subagent_whitelist=None, hook_manager=None, skip_pre_tool_approval=false))]
    #[allow(clippy::too_many_arguments)]
    fn check(
        &self,
        py: Python<'_>,
        tool: Bound<'_, PyAny>,
        arguments: Option<Bound<'_, PyAny>>,
        ctx: Bound<'_, PyAny>,
        visibility_policy: Bound<'_, PyAny>,
        subagent_whitelist: Option<Bound<'_, PyAny>>,
        hook_manager: Option<Bound<'_, PyAny>>,
        skip_pre_tool_approval: bool,
    ) -> PyResult<Py<NativeCoroutine>> {
        let policy: ToolVisibilityPolicy = policy_from_py(&visibility_policy)?;
        let subagent = string_sequence(subagent_whitelist.as_ref())?;
        let policies: Vec<Py<PyAny>> = self.stack(py);
        let declared = declared_side_effect(&tool);
        let tool_name: String = tool.getattr("name")?.extract()?;
        let side_effect = classify(declared.as_deref(), &self.classification(py), &tool_name);
        let tool = tool.unbind();
        let ctx = ctx.unbind();
        let arguments: Py<PyAny> = match arguments {
            Some(value) => value.unbind(),
            None => PyDict::new(py).into_any().unbind(),
        };
        let hook_manager = hook_manager
            .filter(|manager| !manager.is_none())
            .map(|manager| manager.unbind());

        let shared = coroutine::shared();
        let inner_shared = shared.clone();
        let driven = async move {
            if let Some(decision) = whitelist_stage(&tool_name, &policy, subagent.as_deref()) {
                return Python::attach(|py| decision_to_py(py, decision));
            }

            let refused = Python::attach(|py| -> PyResult<Option<ToolPermissionDecision>> {
                for policy in &policies {
                    let policy = policy.bind(py);
                    if !policy
                        .call_method1("applies_to", (side_effect.as_str(),))?
                        .is_truthy()?
                    {
                        continue;
                    }
                    let decision = policy.call_method1(
                        "evaluate",
                        (tool.bind(py), arguments.bind(py), ctx.bind(py)),
                    )?;
                    let decision = decision_from_py(&decision)?;
                    if !decision.allowed() {
                        return Ok(Some(decision));
                    }
                }
                Ok(None)
            })?;
            if let Some(decision) = refused {
                return Python::attach(|py| decision_to_py(py, decision));
            }

            // The rate limit is a seam: a host composes one in as another
            // policy, and core never enforces one of its own.

            let Some(hook_manager) = hook_manager else {
                return Python::attach(|py| decision_to_py(py, ToolPermissionDecision::allow()));
            };

            let started = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let payload = PyDict::new(py);
                payload.set_item("run_id", ctx.bind(py).getattr("run_id")?)?;
                payload.set_item("tenant_id", ctx.bind(py).getattr("tenant_id")?)?;
                payload.set_item("tool_name", tool_name.as_str())?;
                payload.set_item("tool_input", arguments.bind(py))?;
                payload.set_item("side_effect_class", side_effect.as_str())?;
                let event =
                    facade_member(py, "protocore.contracts.types", "HookEvent", "pre_tool_use")?;
                let tenant_id = ctx.bind(py).getattr("tenant_id")?;
                Ok(hook_manager
                    .bind(py)
                    .call_method1("invoke", (event, payload, tenant_id))?
                    .unbind())
            });
            let awaited = match started {
                Ok(awaitable) => await_py(&inner_shared, awaitable).await,
                Err(err) => Err(err),
            };
            let hook_result: HookResult = match awaited {
                // The verdict is read by attribute, the way the reference reads
                // it: a host's hook manager satisfies a Protocol, so what comes
                // back need only have the shape — validating it into this
                // schema would turn a deny it could not express into an allow.
                Ok(result) => Python::attach(|py| hook_result_from_py(result.bind(py)))?,
                Err(err) => return isolated_hook_failure(err, "PreToolUse"),
            };

            let decision = project_hook_result(&hook_result);
            if skip_pre_tool_approval && decision.requires_approval() {
                return Python::attach(|py| {
                    decision_to_py(
                        py,
                        ToolPermissionDecision {
                            outcome: ToolPermissionOutcome::Allow,
                            reason: "pre-tool approval already satisfied".to_string(),
                            stage: PermissionStage::Hook,
                            modified_input: None,
                            approval_token: None,
                        },
                    )
                });
            }
            if decision.requires_approval() {
                let covered = Python::attach(|py| {
                    session_grant_covers(ctx.bind(py), arguments.bind(py)).unwrap_or(false)
                });
                if covered {
                    return Python::attach(|py| {
                        decision_to_py(
                            py,
                            ToolPermissionDecision {
                                outcome: ToolPermissionOutcome::Allow,
                                reason: "session_grant_covers".to_string(),
                                stage: PermissionStage::Hook,
                                modified_input: None,
                                approval_token: None,
                            },
                        )
                    });
                }
            }
            Python::attach(|py| decision_to_py(py, decision))
        };
        NativeCoroutine::spawn(py, shared, driven)
    }
}

/// Read a hook verdict off whatever the manager returned.
fn hook_result_from_py(result: &Bound<'_, PyAny>) -> PyResult<HookResult> {
    let action = result
        .getattr("action")?
        .extract::<String>()
        .unwrap_or_default();
    let reason = result
        .getattr("reason")
        .ok()
        .and_then(|value| value.extract::<String>().ok())
        .unwrap_or_default();
    let modifications = match result.getattr("modifications") {
        Ok(value) if !value.is_none() => match py_to_value(&value)? {
            Value::Object(map) => map.into_iter().collect(),
            _ => Default::default(),
        },
        _ => Default::default(),
    };
    Ok(HookResult {
        action,
        reason,
        modifications,
        raw_results: Vec::new(),
    })
}

/// A hook that raised must not take the loop down, so the call is allowed and
/// the failure is recorded on the decision rather than propagated. A cancel is
/// not an ordinary failure and is left to travel.
fn isolated_hook_failure(err: PyErr, stage: &str) -> PyResult<Py<PyAny>> {
    Python::attach(|py| {
        if !err.is_instance_of::<PyException>(py) {
            return Err(err);
        }
        let _ = (|| -> PyResult<()> {
            py.import(FACADE)?.getattr("_logger")?.call_method1(
                "warning",
                ("%s hook raised; isolating: %s", stage, err.value(py).str()?),
            )?;
            Ok(())
        })();
        decision_to_py(
            py,
            ToolPermissionDecision {
                outcome: ToolPermissionOutcome::Allow,
                reason: "hook dispatch failed; allowing".to_string(),
                stage: PermissionStage::Hook,
                modified_input: None,
                approval_token: None,
            },
        )
    })
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "tool_permission",
        "protocore._native.runtime.tool_permission",
    )?;
    use protocore::runtime::tool_permission as permission;
    m.add("_HELPERS_METADATA_KEY", permission::HELPERS_METADATA_KEY)?;
    m.add(
        "_DEFAULT_SIDE_EFFECT_MAP",
        permission::DEFAULT_SIDE_EFFECT_MAP
            .iter()
            .copied()
            .collect::<Vec<_>>(),
    )?;
    m.add(
        "_SHELL_COMMAND_ARG_ALIASES",
        pyo3::types::PyTuple::new(m.py(), permission::SHELL_COMMAND_ARG_ALIASES)?,
    )?;
    m.add(
        "_WORKSPACE_PATH_ARG_ALIASES",
        pyo3::types::PyTuple::new(m.py(), permission::WORKSPACE_PATH_ARG_ALIASES)?,
    )?;
    m.add_function(wrap_pyfunction!(session_grant_covers, &m)?)?;
    m.add("SIDE_EFFECT_SANDBOX", SIDE_EFFECT_SANDBOX)?;
    m.add("SIDE_EFFECT_HTTP", SIDE_EFFECT_HTTP)?;
    m.add("SIDE_EFFECT_WORKSPACE", SIDE_EFFECT_WORKSPACE)?;
    m.add("SIDE_EFFECT_STATE_ONLY", SIDE_EFFECT_STATE_ONLY)?;
    m.add_class::<PyToolPermissionDecision>()?;
    m.add_class::<PyShellSafetyPolicyAdapter>()?;
    m.add_class::<PyHttpDnsAllowlistPolicy>()?;
    m.add_class::<PyWorkspacePathPolicy>()?;
    m.add_class::<PyToolPermissionGate>()?;
    Ok(())
}
