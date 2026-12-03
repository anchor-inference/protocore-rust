// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_permission`: the four-stage permission gate.
//!
//! The stages are the crate's (`protocore::runtime::tool_permission`): the
//! whitelist, the classification, the policies' verdicts on the text they
//! read, the hook projection and its settlement. The binding reads the
//! host's objects as the reference reads them - the tool's `name` and
//! `side_effect_class`, the visibility sets, the arguments through the
//! facade's `tool_arguments` readers, the role map's `roles_of` - and calls
//! whatever is the host's: a policy's `applies_to` / `evaluate`, the shell
//! policy object's `evaluate`, the hook manager's `invoke`, and the gate's
//! own `classify` / `_project_hook_result`, so a subclass's override is the
//! one called. `check` is a native coroutine: nothing runs until it is
//! awaited, and the hook's awaitable is awaited in the caller's task.
//!
//! A URL whose host the crate does not read natively (a bracketed or
//! non-ASCII network location, or one `urlsplit` refuses) is read by the
//! interpreter's own `urllib.parse.urlparse`, which also raises its own
//! `ValueError`.

use std::collections::{BTreeMap, BTreeSet};

use protocore::contracts::hooks::HookAction;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole};
use protocore::runtime::tool_arguments::argument_names;
use protocore::runtime::tool_permission::{
    self as core, DisabledRefusalTexts, DisabledWording, HookFacts, HttpDnsAllowlistPolicy,
    PermissionStage, SIDE_EFFECT_HTTP, SIDE_EFFECT_SANDBOX, SIDE_EFFECT_STATE_ONLY,
    SIDE_EFFECT_WORKSPACE, ShellSafetyPolicyAdapter, ToolPermissionDecision, ToolPermissionOutcome,
    UrlHost, WorkspacePathPolicy,
};
use protocore::safety::ShellPolicyVerdict;
use protocore::safety::shell::DefaultShellSafetyPolicy;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PySet, PyString, PyType};

use super::post_init::post_init_dataclass;
use super::widen;
use crate::bind::adapters::then::{Next, coroutine};
use crate::bind::contracts_core::support::getattr_opt;
use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::native_dataclass;
use crate::types::tool_roles::PyToolRoleMap;

pub(crate) const MODULE: &str = "protocore.runtime.tool_permission";
const ROLES_MODULE: &str = "protocore.contracts.tool_roles";
const ARGUMENTS_MODULE: &str = "protocore.runtime.tool_arguments";

// --- reading and making the reference's objects --------------------------------

/// `module.name[.attr]` of the facade, read once: classes, enum members and
/// functions the module binds at import and never rebinds.
macro_rules! cached {
    ($py:expr, $module:expr, $name:expr $(, $attr:expr)?) => {{
        static CELL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
        CELL.get_or_try_init($py, || -> PyResult<Py<PyAny>> {
            let value = facade_attr($py, $module, $name)?;
            $(let value = value.getattr($attr)?;)?
            Ok(value.unbind())
        })
        .map(|value| value.bind($py).clone())
    }};
}

fn outcome_member<'py>(
    py: Python<'py>,
    outcome: ToolPermissionOutcome,
) -> PyResult<Bound<'py, PyAny>> {
    match outcome {
        ToolPermissionOutcome::Allow => cached!(py, MODULE, "ToolPermissionOutcome", "allow"),
        ToolPermissionOutcome::Deny => cached!(py, MODULE, "ToolPermissionOutcome", "deny"),
        ToolPermissionOutcome::RequireApproval => {
            cached!(py, MODULE, "ToolPermissionOutcome", "require_approval")
        }
    }
}

fn stage_member<'py>(py: Python<'py>, stage: PermissionStage) -> PyResult<Bound<'py, PyAny>> {
    match stage {
        PermissionStage::Whitelist => cached!(py, MODULE, "PermissionStage", "whitelist"),
        PermissionStage::SafetyPolicy => cached!(py, MODULE, "PermissionStage", "safety_policy"),
        PermissionStage::RateLimit => cached!(py, MODULE, "PermissionStage", "rate_limit"),
        PermissionStage::Hook => cached!(py, MODULE, "PermissionStage", "hook"),
        PermissionStage::Default => cached!(py, MODULE, "PermissionStage", "default"),
    }
}

fn is_allow(decision: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = decision.py();
    Ok(decision
        .getattr("outcome")?
        .is(&outcome_member(py, ToolPermissionOutcome::Allow)?))
}

/// A decision object from the reason and token objects themselves.
fn make_decision(
    py: Python<'_>,
    decision: &ToolPermissionDecision,
    reason: Option<Py<PyAny>>,
    modified_input: Option<Py<PyAny>>,
    token: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    let token = match (token, &decision.approval_token) {
        (Some(token), _) => token,
        (None, Some(token)) => PyString::new(py, token).into_any().unbind(),
        (None, None) => py.None(),
    };
    let reason = reason.unwrap_or_else(|| PyString::new(py, &decision.reason).into_any().unbind());
    let values = vec![
        outcome_member(py, decision.outcome)?.unbind(),
        reason,
        stage_member(py, decision.stage)?.unbind(),
        modified_input.unwrap_or_else(|| py.None()),
        token,
    ];
    Ok(Py::new(py, PyToolPermissionDecision::of(values))?.into_any())
}

/// The decision object for the crate's `decision`; `modified_input`, when
/// given, is the host's dict copy in place of the crate's map.
fn decision_object(
    py: Python<'_>,
    decision: &ToolPermissionDecision,
    modified_input: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    make_decision(py, decision, None, modified_input, None)
}

fn slot<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    match name {
        "shell_command" => cached!(py, ROLES_MODULE, "ToolArgumentSlot", "shell_command"),
        "url" => cached!(py, ROLES_MODULE, "ToolArgumentSlot", "url"),
        "path" => cached!(py, ROLES_MODULE, "ToolArgumentSlot", "path"),
        other => facade_attr(py, ROLES_MODULE, "ToolArgumentSlot")?.getattr(other),
    }
}

/// The crate's spellings of `slot_name` when `roles` is the native map.
fn native_names(roles: &Bound<'_, PyAny>, slot_name: &str) -> Option<Vec<String>> {
    let native = roles.cast::<PyToolRoleMap>().ok()?;
    let slot = ToolArgumentSlot::from_value(slot_name)?;
    Some(argument_names(slot, &native.get().inner))
}

/// `argument_names(slot, roles=roles)` is non-empty.
fn declared(roles: &Bound<'_, PyAny>, slot_name: &str) -> PyResult<bool> {
    if let Some(names) = native_names(roles, slot_name) {
        return Ok(!names.is_empty());
    }
    let py = roles.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("roles", roles)?;
    cached!(py, ARGUMENTS_MODULE, "argument_names")?
        .call((slot(py, slot_name)?,), Some(&kwargs))?
        .is_truthy()
}

/// `present_string_argument` / `string_argument(arguments, slot, roles=roles)`.
fn slot_argument<'py>(
    arguments: &Bound<'py, PyAny>,
    roles: &Bound<'py, PyAny>,
    slot_name: &str,
    present: bool,
) -> PyResult<Option<Bound<'py, PyString>>> {
    let py = arguments.py();
    // The native map over a plain dict: the readers' own walk (`dict.get`
    // of each spelling, the first `str` kept).
    if let (Some(names), Ok(dict)) = (native_names(roles, slot_name), arguments.cast::<PyDict>())
        && dict.is_exact_instance_of::<PyDict>()
    {
        for name in names {
            if let Some(value) = dict.get_item(name)?
                && let Ok(text) = value.cast_into::<PyString>()
                && (present || text.is_truthy()?)
            {
                return Ok(Some(text));
            }
        }
        return Ok(None);
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("roles", roles)?;
    let reader = if present {
        cached!(py, ARGUMENTS_MODULE, "present_string_argument")?
    } else {
        cached!(py, ARGUMENTS_MODULE, "string_argument")?
    };
    let found = reader.call((arguments, slot(py, slot_name)?), Some(&kwargs))?;
    Ok(found.cast_into::<PyString>().ok())
}

/// `_warn_once(message, subject)` over the module's `_warned_undeclared_slots`.
fn warn_once(py: Python<'_>, message: &str, subject: &Bound<'_, PyAny>) -> PyResult<()> {
    let key = format!("{message}:{}", subject.str()?);
    let warned = facade_attr(py, MODULE, "_warned_undeclared_slots")?;
    if warned.contains(&key)? {
        return Ok(());
    }
    warned.call_method1("add", (key,))?;
    facade_attr(py, MODULE, "_logger")?.call_method1("warning", (message, subject))?;
    Ok(())
}

#[pyfunction]
#[pyo3(name = "_warn_once")]
fn warn_once_py(py: Python<'_>, message: &str, subject: &Bound<'_, PyAny>) -> PyResult<()> {
    warn_once(py, message, subject)
}

/// `_session_grant_covers(ctx, arguments)`: a session grant skips approval
/// only; denials still stand.
pub(crate) fn session_grant_covers(
    ctx: &Bound<'_, PyAny>,
    arguments: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let py = ctx.py();
    let mapping = if arguments.is_truthy()? {
        arguments.clone()
    } else {
        PyDict::new(py).into_any()
    };
    let raw = mapping.call_method1("get", ("command",))?;
    let command = if raw.is_truthy()? {
        raw.str()?.to_string()
    } else {
        String::new()
    };
    if command.is_empty() {
        return Ok(false);
    }
    let state = ctx.getattr("run_state")?;
    if state.is_none() {
        return Ok(false);
    }
    let grants = PyList::new(
        py,
        state
            .getattr("session_grants")?
            .try_iter()?
            .collect::<PyResult<Vec<_>>>()?,
    )?;
    for grant in grants.iter() {
        if widen::covers(&grant, &command)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[pyfunction]
#[pyo3(name = "_session_grant_covers")]
fn session_grant_covers_py(ctx: &Bound<'_, PyAny>, arguments: &Bound<'_, PyAny>) -> PyResult<bool> {
    session_grant_covers(ctx, arguments)
}

/// The crate's role of a member (or of a string with a role's value).
fn role_of(item: &Bound<'_, PyAny>) -> Option<ToolRole> {
    let text = item.cast::<PyString>().ok()?;
    ToolRole::from_value(text.to_str().ok()?)
}

/// The side-effect class a set of roles implies, or None when they imply none.
#[pyfunction]
fn side_effect_class_for_roles(held: &Bound<'_, PyAny>) -> PyResult<Option<&'static str>> {
    let mut roles = BTreeSet::new();
    for item in held.try_iter()? {
        roles.extend(role_of(&item?));
    }
    Ok(core::side_effect_class_for_roles(&roles))
}

// --- the decision ---------------------------------------------------------------

native_dataclass!(
    PyToolPermissionDecision,
    "ToolPermissionDecision",
    "protocore.runtime.tool_permission"
);

#[pymethods]
impl PyToolPermissionDecision {
    #[getter]
    fn allowed(&self, py: Python<'_>) -> PyResult<bool> {
        self.is_outcome(py, ToolPermissionOutcome::Allow)
    }

    #[getter]
    fn denied(&self, py: Python<'_>) -> PyResult<bool> {
        self.is_outcome(py, ToolPermissionOutcome::Deny)
    }

    #[getter]
    fn requires_approval(&self, py: Python<'_>) -> PyResult<bool> {
        self.is_outcome(py, ToolPermissionOutcome::RequireApproval)
    }
}

impl PyToolPermissionDecision {
    fn is_outcome(&self, py: Python<'_>, outcome: ToolPermissionOutcome) -> PyResult<bool> {
        Ok(self.field(py, "outcome").is(&outcome_member(py, outcome)?))
    }
}

// --- the policies ---------------------------------------------------------------

native_dataclass!(
    PyShellSafetyPolicyAdapter,
    "ShellSafetyPolicyAdapter",
    "protocore.runtime.tool_permission"
);

#[pymethods]
impl PyShellSafetyPolicyAdapter {
    fn applies_to(&self, side_effect_class: &Bound<'_, PyAny>) -> PyResult<bool> {
        side_effect_class.eq(SIDE_EFFECT_SANDBOX)
    }

    fn evaluate(
        &self,
        py: Python<'_>,
        tool: &Bound<'_, PyAny>,
        arguments: &Bound<'_, PyAny>,
        ctx: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = ctx;
        let roles = self.field(py, "roles");
        if !declared(&roles, "shell_command")? {
            warn_once(py, core::SHELL_UNDECLARED_WARNING, &tool.getattr("name")?)?;
            let decision = ToolPermissionDecision::new(
                ToolPermissionOutcome::RequireApproval,
                "shell command argument spelling is not declared",
                PermissionStage::SafetyPolicy,
            );
            return decision_object(py, &decision, None);
        }
        let command = slot_argument(arguments, &roles, "shell_command", true)?;
        let Some(command) = command else {
            return decision_object(py, &ToolPermissionDecision::allow(), None);
        };
        let policy = self.field(py, "policy");
        if policy.get_type().is(&cached!(
            py,
            "protocore.safety.shell",
            "DefaultShellSafetyPolicy"
        )?) {
            // The native policy itself: its decision without the Python object.
            let decision = running_shell_policy(py)?.evaluate(&command.to_string_lossy());
            let verdict = decision.verdict;
            let reason = decision.reason;
            let found = ShellSafetyPolicyAdapter::decide_with(Some(""), |_| (verdict, reason));
            return decision_object(py, &found, None);
        }
        let verdict = policy.call_method1("evaluate", (&command,))?;
        let deny = cached!(py, "protocore.safety.shell", "ShellPolicyVerdict", "deny")?;
        let is_deny = verdict.getattr("verdict")?.is(&deny);
        if is_deny {
            // The reason is the policy's object, as the reference passes it on.
            let decision = ToolPermissionDecision::new(
                ToolPermissionOutcome::Deny,
                "",
                PermissionStage::SafetyPolicy,
            );
            let reason = verdict.getattr("reason")?.unbind();
            return make_decision(py, &decision, Some(reason), None, None);
        }
        let decision = ShellSafetyPolicyAdapter::decide_with(Some(command.to_str()?), |_| {
            (ShellPolicyVerdict::Allow, String::new())
        });
        decision_object(py, &decision, None)
    }
}

/// The shell policy as the running interpreter's `re` matches, as
/// `DefaultShellSafetyPolicy()` makes it.
fn running_shell_policy(py: Python<'_>) -> PyResult<DefaultShellSafetyPolicy> {
    static POLICY: PyOnceLock<Option<DefaultShellSafetyPolicy>> = PyOnceLock::new();
    let found = POLICY.get_or_try_init(py, || -> PyResult<_> {
        let info = py.import("sys")?.getattr("version_info")?;
        let version = format!(
            "{}.{}",
            info.getattr("major")?.extract::<u32>()?,
            info.getattr("minor")?.extract::<u32>()?
        );
        Ok(DefaultShellSafetyPolicy::for_python(&version))
    })?;
    // An instance exists, so its constructor found a table for this
    // interpreter; the same lookup cannot miss here.
    found.ok_or_else(|| PyTypeError::new_err("no shell deny table for this interpreter"))
}

/// `__post_init__`: both host sets lowercased with `str.lower`.
fn lowered_hosts(py: Python<'_>, mut values: Vec<Py<PyAny>>) -> PyResult<Vec<Py<PyAny>>> {
    for hosts in values.iter_mut().take(2) {
        let mut lowered = Vec::new();
        for host in hosts.bind(py).try_iter()? {
            lowered.push(host?.call_method0("lower")?);
        }
        *hosts = PyFrozenSet::new(py, lowered)?.into_any().unbind();
    }
    Ok(values)
}

post_init_dataclass!(
    PyHttpDnsAllowlistPolicy,
    "HttpDnsAllowlistPolicy",
    "protocore.runtime.tool_permission",
    lowered_hosts
);

fn string_set(items: &Bound<'_, PyAny>) -> PyResult<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for item in items.try_iter()? {
        let item = item?;
        if let Ok(text) = item.cast::<PyString>() {
            out.insert(text.to_str()?.to_owned());
        }
    }
    Ok(out)
}

/// `urlparse(url).hostname`: the crate's reading, or the interpreter's
/// where the crate defers or the URL is one `urlsplit` refuses.
fn hostname(url: &Bound<'_, PyString>) -> PyResult<Option<String>> {
    let text = url.to_str()?;
    if let Ok(UrlHost::Host(host)) = core::url_hostname(text) {
        return Ok(host);
    }
    let parsed = url
        .py()
        .import("urllib.parse")?
        .call_method1("urlparse", (url,))?;
    parsed.getattr("hostname")?.extract()
}

#[pymethods]
impl PyHttpDnsAllowlistPolicy {
    fn applies_to(&self, side_effect_class: &Bound<'_, PyAny>) -> PyResult<bool> {
        side_effect_class.eq(SIDE_EFFECT_HTTP)
    }

    fn evaluate(
        &self,
        py: Python<'_>,
        tool: &Bound<'_, PyAny>,
        arguments: &Bound<'_, PyAny>,
        ctx: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = ctx;
        let roles = self.field(py, "roles");
        if !declared(&roles, "url")? {
            warn_once(py, core::URL_UNDECLARED_WARNING, &tool.getattr("name")?)?;
            let decision = ToolPermissionDecision::new(
                ToolPermissionOutcome::RequireApproval,
                "target address argument spelling is not declared",
                PermissionStage::SafetyPolicy,
            );
            return decision_object(py, &decision, None);
        }
        let Some(url) = slot_argument(arguments, &roles, "url", false)? else {
            return decision_object(py, &ToolPermissionDecision::allow(), None);
        };
        let host = hostname(&url)?;
        let policy = HttpDnsAllowlistPolicy {
            allowed_hosts: string_set(&self.field(py, "allowed_hosts"))?,
            blocked_hosts: string_set(&self.field(py, "blocked_hosts"))?,
            roles: Default::default(),
            host_reader: None,
        };
        decision_object(py, &policy.decide_host(host.as_deref()), None)
    }
}

native_dataclass!(
    PyWorkspacePathPolicy,
    "WorkspacePathPolicy",
    "protocore.runtime.tool_permission"
);

#[pymethods]
impl PyWorkspacePathPolicy {
    fn applies_to(&self, side_effect_class: &Bound<'_, PyAny>) -> PyResult<bool> {
        side_effect_class.eq(SIDE_EFFECT_WORKSPACE)
    }

    fn evaluate(
        &self,
        py: Python<'_>,
        tool: &Bound<'_, PyAny>,
        arguments: &Bound<'_, PyAny>,
        ctx: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = (tool, ctx);
        let roles = self.field(py, "roles");
        let path = slot_argument(arguments, &roles, "path", true)?;
        let prefixes = string_set(&self.field(py, "denied_path_prefixes"))?;
        let decision = match &path {
            Some(path) => WorkspacePathPolicy::decide_path(&prefixes, Some(path.to_str()?)),
            None => WorkspacePathPolicy::decide_path(&prefixes, None),
        };
        decision_object(py, &decision, None)
    }
}

// --- the gate ---------------------------------------------------------------------

/// 4-stage permission decision pipeline.
#[pyclass(
    subclass,
    dict,
    name = "ToolPermissionGate",
    module = "protocore.runtime.tool_permission"
)]
pub(crate) struct PyToolPermissionGate {
    roles: Py<PyAny>,
    policies: Py<PyAny>,
    side_effect_map: Py<PyAny>,
}

crate::gc::gc_class!(PyToolPermissionGate {
    traverse: [roles, policies, side_effect_map]
});

/// Whether `roles.roles_of(name)` holds `never_delegated`.
fn never_delegated(roles: &Bound<'_, PyAny>, name: &str) -> PyResult<bool> {
    if let Ok(native) = roles.cast::<PyToolRoleMap>() {
        return Ok(native
            .get()
            .inner
            .has_role(Some(name), ToolRole::NeverDelegated));
    }
    let py = roles.py();
    let role = cached!(py, ROLES_MODULE, "ToolRole", "never_delegated")?;
    roles.call_method1("roles_of", (name,))?.contains(role)
}

/// The visibility policy's sets and the run-disabled mapping, as the crate
/// holds them. A name of the mapping is read when it is a string and its
/// streak when it is an `int` that is not a `bool`; any other streak is a
/// streak that was not recorded.
fn visibility_of(policy: &Bound<'_, PyAny>) -> PyResult<ToolVisibilityPolicy> {
    let mut run_disabled = BTreeMap::new();
    if let Some(mapping) = getattr_opt(policy, "run_disabled")?
        && !mapping.is_none()
    {
        for key in mapping.try_iter()? {
            let key = key?;
            let Ok(name) = key.cast::<PyString>() else {
                continue;
            };
            let streak = mapping.get_item(&key)?;
            let streak = if streak.is_instance_of::<pyo3::types::PyBool>() {
                None
            } else {
                streak.extract::<i64>().ok()
            };
            run_disabled.insert(name.to_str()?.to_owned(), streak);
        }
    }
    Ok(ToolVisibilityPolicy {
        visible: string_set(&policy.getattr("visible")?)?,
        blocked: string_set(&policy.getattr("blocked")?)?,
        run_disabled,
        pinned: string_set(&policy.getattr("pinned")?)?,
        forced_pinned: string_set(&policy.getattr("forced_pinned")?)?,
    })
}

/// `_run_disabled_reason(tool_name, streak, ctx)` (`tool_permission.py:99`).
#[pyfunction]
#[pyo3(name = "_run_disabled_reason")]
fn run_disabled_reason_py(
    tool_name: &str,
    streak: Option<&Bound<'_, PyAny>>,
    ctx: &Bound<'_, PyAny>,
) -> PyResult<String> {
    let streak = match streak {
        Some(streak) if !streak.is_none() => Some(streak.str()?.to_string()),
        _ => None,
    };
    let texts = disabled_texts_of(ctx)?;
    // The count reads as `str(streak)`, whatever the streak is.
    let (template, count) = match &streak {
        None => (&texts.no_count, "None".to_owned()),
        Some(count) => (&texts.with_count, count.clone()),
    };
    Ok(template
        .replace("{tool}", tool_name)
        .replace("{count}", &count))
}

/// `override_text(rc, name)` over `ctx.run_state.rc` of the host: a context
/// without a run state or a state without constants gets the defaults.
pub(super) fn disabled_texts_of(ctx: &Bound<'_, PyAny>) -> PyResult<DisabledRefusalTexts> {
    let rc = match getattr_opt(ctx, "run_state")? {
        Some(state) if !state.is_none() => state.getattr("rc")?,
        _ => return Ok(DisabledRefusalTexts::defaults()),
    };
    let text = |name: &str| -> PyResult<String> {
        let value = getattr_opt(&rc, name)?;
        let value = value.as_ref().and_then(|v| v.cast::<PyString>().ok());
        let value = match value {
            Some(text) => Some(text.to_str()?.to_owned()),
            None => None,
        };
        Ok(protocore::contracts::runtime_constants::text_or_default(
            value.as_deref(),
            name,
        ))
    };
    Ok(DisabledRefusalTexts::new(
        text("tool_disabled_refusal_text")?,
        text("tool_disabled_refusal_text_no_count")?,
    ))
}

/// What the hook stage reads off a `HookResult` of the host.
fn hook_facts(result: &Bound<'_, PyAny>) -> PyResult<(HookFacts, Option<Py<PyAny>>)> {
    let py = result.py();
    let modifications = result.getattr("modifications")?;
    let requires_approval = modifications
        .call_method1("get", ("requires_approval",))?
        .is_truthy()?;
    let token = modifications.call_method1("get", ("approval_token",))?;
    let approval_token = match token.cast::<PyString>() {
        Ok(token) => Some(token.to_str()?.to_owned()),
        Err(_) => None,
    };
    let action = result.getattr("action")?;
    let action = if action.eq(cached!(
        py,
        "protocore.contracts.hooks",
        "HookActionKind",
        "DENY"
    )?)? {
        Some(HookAction::Deny)
    } else if action.eq(cached!(
        py,
        "protocore.contracts.hooks",
        "HookActionKind",
        "MODIFY"
    )?)? {
        Some(HookAction::Modify)
    } else {
        None
    };
    let reason = result.getattr("reason")?;
    let reason = if reason.is_truthy()? {
        reason.str()?.to_string()
    } else {
        String::new()
    };
    let mut copy = None;
    let mut tool_input_is_dict = false;
    if action == Some(HookAction::Modify) && !requires_approval {
        let modified = modifications.call_method1("get", ("tool_input",))?;
        if modified.is_instance_of::<PyDict>() {
            tool_input_is_dict = true;
            copy = Some(py.get_type::<PyDict>().call1((modified,))?.unbind());
        }
    }
    Ok((
        HookFacts {
            requires_approval,
            approval_token,
            action,
            reason,
            tool_input_is_dict,
        },
        copy,
    ))
}

/// The pipeline after the hook's answer: projection, then settlement.
fn after_hook(
    py: Python<'_>,
    gate: &Bound<'_, PyAny>,
    hook_result: &Bound<'_, PyAny>,
    arguments: &Bound<'_, PyAny>,
    ctx: &Bound<'_, PyAny>,
    skip_pre_tool_approval: bool,
) -> PyResult<Py<PyAny>> {
    let decision = gate.call_method1("_project_hook_result", (hook_result, arguments))?;
    let requires = decision.getattr("requires_approval")?.is_truthy()?;
    if skip_pre_tool_approval && requires {
        let settled = ToolPermissionDecision::new(
            ToolPermissionOutcome::Allow,
            "pre-tool approval already satisfied",
            PermissionStage::Hook,
        );
        return decision_object(py, &settled, None);
    }
    if requires && session_grant_covers(ctx, arguments)? {
        let settled = ToolPermissionDecision::new(
            ToolPermissionOutcome::Allow,
            "session_grant_covers",
            PermissionStage::Hook,
        );
        return decision_object(py, &settled, None);
    }
    Ok(decision.unbind())
}

#[pymethods]
impl PyToolPermissionGate {
    #[new]
    #[classmethod]
    #[pyo3(signature = (*, policies=None, side_effect_map=None, roles=None))]
    fn new(
        cls: &Bound<'_, PyType>,
        policies: Option<&Bound<'_, PyAny>>,
        side_effect_map: Option<&Bound<'_, PyAny>>,
        roles: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let py = cls.py();
        let roles = match roles {
            Some(roles) => roles.clone(),
            None => facade_attr(py, ROLES_MODULE, "EMPTY_TOOL_ROLE_MAP")?,
        };
        // ``None`` is the defaults and an empty list is none.
        let source = match policies.filter(|p| !p.is_none()) {
            Some(policies) => policies.clone(),
            None => cls.call_method1("_default_policies", (&roles,))?,
        };
        let policies = PyList::new(py, source.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
        let map = PyDict::new(py);
        if let Some(given) = side_effect_map
            && given.is_truthy()?
        {
            map.call_method1("update", (given,))?;
        }
        Ok(Self {
            roles: roles.unbind(),
            policies: policies.into_any().unbind(),
            side_effect_map: map.into_any().unbind(),
        })
    }

    #[getter]
    fn _roles(&self, py: Python<'_>) -> Py<PyAny> {
        self.roles.clone_ref(py)
    }

    #[setter(_roles)]
    fn set_roles(&mut self, value: Py<PyAny>) {
        self.roles = value;
    }

    #[getter]
    fn _policies(&self, py: Python<'_>) -> Py<PyAny> {
        self.policies.clone_ref(py)
    }

    #[setter(_policies)]
    fn set_policies(&mut self, value: Py<PyAny>) {
        self.policies = value;
    }

    #[getter]
    fn _side_effect_map(&self, py: Python<'_>) -> Py<PyAny> {
        self.side_effect_map.clone_ref(py)
    }

    #[setter(_side_effect_map)]
    fn set_side_effect_map(&mut self, value: Py<PyAny>) {
        self.side_effect_map = value;
    }

    /// Default policy stack - shell deny patterns only.
    #[staticmethod]
    fn _default_policies(py: Python<'_>, roles: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("roles", roles)?;
        let adapter =
            facade_attr(py, MODULE, "ShellSafetyPolicyAdapter")?.call((), Some(&kwargs))?;
        Ok(PyList::new(py, [adapter])?.into_any().unbind())
    }

    /// Stack an additional policy. Evaluated after the defaults.
    fn register_policy(&self, py: Python<'_>, policy: &Bound<'_, PyAny>) -> PyResult<()> {
        self.policies.bind(py).call_method1("append", (policy,))?;
        Ok(())
    }

    /// Override the side-effect class for a tool name.
    fn set_side_effect_class(
        &self,
        py: Python<'_>,
        tool_name: &Bound<'_, PyAny>,
        side_effect_class: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.side_effect_map
            .bind(py)
            .set_item(tool_name, side_effect_class)
    }

    /// Return the side-effect class for ``tool``.
    fn classify(&self, py: Python<'_>, tool: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let attr = match tool.getattr("side_effect_class") {
            Ok(attr) => Some(attr),
            Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => None,
            Err(err) => return Err(err),
        };
        if let Some(attr) = attr
            && attr.is_instance_of::<PyString>()
        {
            return Ok(attr.unbind());
        }
        let name = tool.getattr("name")?;
        let found = self
            .side_effect_map
            .bind(py)
            .call_method1("get", (&name,))?;
        if !found.is_none() {
            return Ok(found.unbind());
        }
        let roles = self.roles.bind(py);
        let held = match roles.cast::<PyToolRoleMap>() {
            Ok(native) => {
                let name = name.cast::<PyString>().ok().map(|n| n.to_string());
                native.get().inner.roles_of(name.as_deref())
            }
            Err(_) => {
                let mut held = BTreeSet::new();
                for item in roles.call_method1("roles_of", (&name,))?.try_iter()? {
                    held.extend(role_of(&item?));
                }
                held
            }
        };
        let class = core::side_effect_class_for_roles(&held).unwrap_or(SIDE_EFFECT_STATE_ONLY);
        Ok(PyString::new(py, class).into_any().unbind())
    }

    /// Run the 4-stage pipeline; return the first non-allow decision.
    #[pyo3(signature = (
        *, tool, arguments, ctx, visibility_policy, subagent_whitelist=None,
        child_run=None, hook_manager=None, skip_pre_tool_approval=None
    ))]
    #[allow(
        clippy::too_many_arguments,
        reason = "the reference's keyword arguments"
    )]
    fn check(
        slf: &Bound<'_, Self>,
        tool: &Bound<'_, PyAny>,
        arguments: &Bound<'_, PyAny>,
        ctx: &Bound<'_, PyAny>,
        visibility_policy: &Bound<'_, PyAny>,
        subagent_whitelist: Option<&Bound<'_, PyAny>>,
        child_run: Option<&Bound<'_, PyAny>>,
        hook_manager: Option<&Bound<'_, PyAny>>,
        skip_pre_tool_approval: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let gate = slf.clone().into_any().unbind();
        let tool = tool.clone().unbind();
        let arguments = arguments.clone().unbind();
        let ctx = ctx.clone().unbind();
        let visibility = visibility_policy.clone().unbind();
        let whitelist = subagent_whitelist.map(|w| w.clone().unbind());
        let child_run = child_run.map(|c| c.clone().unbind());
        let hooks = hook_manager
            .filter(|h| !h.is_none())
            .map(|h| h.clone().unbind());
        let skip = skip_pre_tool_approval.map(|s| s.clone().unbind());
        coroutine(py, "ToolPermissionGate.check", move |py| {
            let gate = gate.bind(py);
            let tool = tool.bind(py);
            let arguments = arguments.bind(py);
            let ctx = ctx.bind(py);
            let name_obj = tool.getattr("name")?;
            let name: String = name_obj
                .cast::<PyString>()
                .map_err(|_| PyTypeError::new_err("a tool's name is a str"))?
                .to_str()?
                .to_owned();
            // Apply the whitelist.
            let policy = visibility_of(visibility.bind(py))?;
            let allow_list = match &whitelist {
                Some(w) if !w.bind(py).is_none() => Some(
                    string_set(
                        PyFrozenSet::new(
                            py,
                            w.bind(py).try_iter()?.collect::<PyResult<Vec<_>>>()?,
                        )?
                        .as_any(),
                    )?
                    .into_iter()
                    .collect::<Vec<_>>(),
                ),
                _ => None,
            };
            let child = match &child_run {
                Some(c) => c.bind(py).is_truthy()?,
                None => false,
            };
            let roles = gate.getattr("_roles")?;
            let texts = if policy.run_disabled.contains_key(&name) {
                Some(disabled_texts_of(ctx)?)
            } else {
                None
            };
            let wording = texts
                .as_ref()
                .map_or(DisabledWording::Defaults, DisabledWording::Given);
            let refused =
                core::whitelist_with(&name, &policy, allow_list.as_deref(), &wording, || {
                    if child {
                        never_delegated(&roles, &name)
                    } else {
                        Ok(false)
                    }
                })?;
            if let Some(decision) = refused {
                return Next::done(decision_object(py, &decision, None)?);
            }
            // Apply per-side-effect safety policies.
            let side_effect = gate.call_method1("classify", (tool,))?;
            let policies = gate.getattr("_policies")?;
            for policy in policies.try_iter()? {
                let policy = policy?;
                if !policy
                    .call_method1("applies_to", (&side_effect,))?
                    .is_truthy()?
                {
                    continue;
                }
                let decision = policy.call_method1("evaluate", (tool, arguments, ctx))?;
                if !is_allow(&decision)? {
                    return Next::done(decision.unbind());
                }
            }
            // Run the PreToolUse hook.
            let Some(hooks) = &hooks else {
                return Next::done(decision_object(py, &ToolPermissionDecision::allow(), None)?);
            };
            let payload = PyDict::new(py);
            payload.set_item("run_id", ctx.getattr("run_id")?)?;
            payload.set_item("tenant_id", ctx.getattr("tenant_id")?)?;
            payload.set_item("tool_name", &name_obj)?;
            payload.set_item("tool_input", arguments)?;
            payload.set_item("side_effect_class", &side_effect)?;
            let event = cached!(py, "protocore.contracts.types", "HookEvent", "pre_tool_use")?;
            let skip = match &skip {
                Some(s) => s.bind(py).is_truthy()?,
                None => false,
            };
            let gate = gate.clone().unbind();
            let arguments = arguments.clone().unbind();
            let ctx_kept = ctx.clone().unbind();
            let name_kept = name_obj.unbind();
            let finish = move |py: Python<'_>, outcome: PyResult<Py<PyAny>>| -> PyResult<Next> {
                match outcome {
                    Ok(result) => Next::done(after_hook(
                        py,
                        gate.bind(py),
                        result.bind(py),
                        arguments.bind(py),
                        ctx_kept.bind(py),
                        skip,
                    )?),
                    Err(err) if crate::surface::unbuilt::caught_by_except_exception(py, &err) => {
                        // Fail CLOSED: a stage that cannot answer has not said yes.
                        let kwargs = PyDict::new(py);
                        kwargs.set_item("exc_info", err.value(py))?;
                        facade_attr(py, MODULE, "_logger")?.call_method(
                            "warning",
                            (core::HOOK_RAISED_WARNING, name_kept.bind(py)),
                            Some(&kwargs),
                        )?;
                        Next::done(decision_object(py, &core::hook_failed(), None)?)
                    }
                    Err(err) => Err(err),
                }
            };
            let tenant = ctx.getattr("tenant_id")?;
            match hooks
                .bind(py)
                .call_method1("invoke", (event, payload, tenant))
            {
                Ok(awaitable) => Ok(Next::then(awaitable, finish)),
                Err(err) => finish(py, Err(err)),
            }
        })
    }

    /// Translate a HookResult to a ToolPermissionDecision.
    #[staticmethod]
    fn _project_hook_result(
        py: Python<'_>,
        hook_result: &Bound<'_, PyAny>,
        original_args: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = original_args;
        let (facts, copy) = hook_facts(hook_result)?;
        let decision = core::project_hook_facts(&facts);
        let token = hook_result
            .getattr("modifications")?
            .call_method1("get", ("approval_token",))?;
        // The token object itself, as the reference keeps it.
        let token =
            (facts.requires_approval && token.is_instance_of::<PyString>()).then(|| token.unbind());
        make_decision(py, &decision, None, copy, token)
    }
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
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add("SIDE_EFFECT_SANDBOX", SIDE_EFFECT_SANDBOX)?;
    ns.add("SIDE_EFFECT_HTTP", SIDE_EFFECT_HTTP)?;
    ns.add("SIDE_EFFECT_WORKSPACE", SIDE_EFFECT_WORKSPACE)?;
    ns.add("SIDE_EFFECT_STATE_ONLY", SIDE_EFFECT_STATE_ONLY)?;
    ns.add("_warned_undeclared_slots", PySet::empty(py)?)?;
    ns.add_class::<PyToolPermissionDecision>()?;
    ns.add_class::<PyShellSafetyPolicyAdapter>()?;
    ns.add_class::<PyHttpDnsAllowlistPolicy>()?;
    ns.add_class::<PyWorkspacePathPolicy>()?;
    ns.add_class::<PyToolPermissionGate>()?;
    add_function(&ns, MODULE, wrap_pyfunction!(warn_once_py, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(run_disabled_reason_py, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(session_grant_covers_py, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(side_effect_class_for_roles, &ns)?,
    )?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
