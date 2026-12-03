// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_permission.py @ 0e80b0c.
//!
//! The four-stage permission pipeline: the tenant whitelist (and a delegated
//! run's narrowing), the per-side-effect-class safety policies, the rate
//! limit (a policy like any other), and the `PreToolUse` hook, which fails
//! closed.
//!
//! Every stage is a function here, so the binding (which holds the host's
//! objects) and the native turn (which holds ports) take the same decisions:
//! [`ToolPermissionGate::whitelist`], [`ToolPermissionGate::classify`], the
//! policies' text-level `decide`, [`project_hook_result`] and
//! [`settle_hook_decision`]. [`ToolPermissionGate::check`] runs them over
//! the ports.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value};

use crate::contracts::hooks::{HookAction, HookResult};
use crate::contracts::runtime_constants::{LoopConstants, override_text};
use crate::contracts::tool_registry::ToolVisibilityPolicy;
use crate::contracts::tool_roles::{
    ToolArgumentSlot, ToolRole, ToolRoleMap, WORKSPACE_MUTATION_ROLES,
};
use crate::contracts::tools::ToolContext;
use crate::contracts::types::HookEvent;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::hooks::HookManager;
use crate::ports::tools::{Tool, ToolSafetyPolicy};
use crate::prompts::str_repr;
use crate::runtime::permission_widen::{CommandGrant, grant_covers};
use crate::runtime::tool_arguments::argument_names;
use crate::safety::ShellPolicyVerdict;
use crate::safety::shell::DefaultShellSafetyPolicy;

/// The logger of the reference module.
pub const LOGGER: &str = "protocore.runtime.tool_permission";

/// Side-effect classes (`SIDE_EFFECT_*`): protocol values, not tunables.
pub const SIDE_EFFECT_SANDBOX: &str = "sandbox";
/// The side-effect class of a network call.
pub const SIDE_EFFECT_HTTP: &str = "http";
/// The side-effect class of a workspace write.
pub const SIDE_EFFECT_WORKSPACE: &str = "workspace";
/// The side-effect class of a call that changes only run state.
pub const SIDE_EFFECT_STATE_ONLY: &str = "state_only";

/// The warning of the shell adapter with no declared command spelling
/// (`tool_permission.py:236`); `%r` is the tool's name.
pub const SHELL_UNDECLARED_WARNING: &str = "shell deny patterns cannot run for %r: no argument spelling is declared for the command, so the call is sent for approval instead of being examined";
/// The warning of the host allowlist with no declared URL spelling (`:320`).
pub const URL_UNDECLARED_WARNING: &str = "the host allowlist cannot run for %r: no argument spelling is declared for the target address, so the call is sent for approval instead of being checked";
/// The warning of a raising `PreToolUse` hook (`:601`), with `exc_info`.
pub const HOOK_RAISED_WARNING: &str = "PreToolUse hook raised for tool=%s; denying";

/// `side_effect_class_for_roles(held)` (`tool_permission.py:97`).
pub fn side_effect_class_for_roles(held: &BTreeSet<ToolRole>) -> Option<&'static str> {
    if held.contains(&ToolRole::RunsShell) {
        return Some(SIDE_EFFECT_SANDBOX);
    }
    if held.contains(&ToolRole::FetchesUrl) {
        return Some(SIDE_EFFECT_HTTP);
    }
    if WORKSPACE_MUTATION_ROLES.iter().any(|r| held.contains(r)) {
        return Some(SIDE_EFFECT_WORKSPACE);
    }
    None
}

/// `ToolPermissionOutcome`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToolPermissionOutcome {
    /// The call may run.
    #[default]
    Allow,
    /// The call is refused.
    Deny,
    /// The call waits for a person's approval.
    RequireApproval,
}

impl ToolPermissionOutcome {
    /// Every outcome, in declaration order.
    pub const ALL: [Self; 3] = [Self::Allow, Self::Deny, Self::RequireApproval];

    /// The outcome as the reference spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::RequireApproval => "require_approval",
        }
    }

    /// The outcome named `value`, if it is one.
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|o| o.as_str() == value)
    }
}

/// `PermissionStage`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PermissionStage {
    /// The visibility allowlist.
    Whitelist,
    /// A tool safety policy.
    SafetyPolicy,
    /// The rate limit.
    RateLimit,
    /// A hook.
    Hook,
    /// The default, when no stage decided.
    #[default]
    Default,
}

impl PermissionStage {
    /// Every stage, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Whitelist,
        Self::SafetyPolicy,
        Self::RateLimit,
        Self::Hook,
        Self::Default,
    ];

    /// The stage as the reference spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Whitelist => "whitelist",
            Self::SafetyPolicy => "safety_policy",
            Self::RateLimit => "rate_limit",
            Self::Hook => "hook",
            Self::Default => "default",
        }
    }

    /// The stage named `value`, if it is one.
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }
}

/// `ToolPermissionDecision` (`tool_permission.py:136`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolPermissionDecision {
    /// The decision.
    pub outcome: ToolPermissionOutcome,
    /// Why, for the model and the logs.
    pub reason: String,
    /// The stage that decided.
    pub stage: PermissionStage,
    /// The arguments as a hook changed them, when one did.
    pub modified_input: Option<Map<String, Value>>,
    /// The token an approver quotes, when approval is required.
    pub approval_token: Option<String>,
}

impl ToolPermissionDecision {
    /// `ToolPermissionDecision(outcome=allow)`.
    pub fn allow() -> Self {
        Self::default()
    }

    /// A decision of `outcome` by `stage` with `reason`.
    pub fn new(
        outcome: ToolPermissionOutcome,
        reason: impl Into<String>,
        stage: PermissionStage,
    ) -> Self {
        Self {
            outcome,
            reason: reason.into(),
            stage,
            modified_input: None,
            approval_token: None,
        }
    }

    /// Whether the call may run.
    pub fn allowed(&self) -> bool {
        self.outcome == ToolPermissionOutcome::Allow
    }

    /// Whether it is refused.
    pub fn denied(&self) -> bool {
        self.outcome == ToolPermissionOutcome::Deny
    }

    /// Whether it waits for approval.
    pub fn requires_approval(&self) -> bool {
        self.outcome == ToolPermissionOutcome::RequireApproval
    }
}

// --- warn once ---------------------------------------------------------------

fn warned() -> &'static LevelLock<HashSet<String>> {
    static WARNED: OnceLock<LevelLock<HashSet<String>>> = OnceLock::new();
    // A leaf: nothing is taken, awaited or called under it.
    WARNED.get_or_init(|| LevelLock::new(Level::Cell, HashSet::new()))
}

/// `_warn_once(message, subject)` (`tool_permission.py:61`): whether this
/// pair is new (and is now remembered). The key is the reference's
/// `f"{message}:{subject}"`.
pub fn first_warning(message: &str, subject: &str) -> bool {
    let key = format!("{message}:{subject}");
    warned().with(|set| set.insert(key))
}

/// The keys remembered so far (`_warned_undeclared_slots`), unordered.
pub fn warned_keys() -> Vec<String> {
    warned().with(|set| set.iter().cloned().collect())
}

/// Forget every key (`_warned_undeclared_slots.clear()`).
pub fn clear_warned() {
    warned().with(HashSet::clear);
}

/// Remember `key` as the reference's `set.add` would.
pub fn remember_warned(key: String) {
    warned().with(|set| set.insert(key));
}

/// Forget `key` (`set.discard`); whether it was there.
pub fn forget_warned(key: &str) -> bool {
    warned().with(|set| set.remove(key))
}

/// `_warn_once` with the message formatted as `%r` of `tool_name`.
fn warn_once(message: &'static str, tool_name: &str) {
    if first_warning(message, tool_name) {
        let text = message.replacen("%r", &str_repr(tool_name), 1);
        tracing::warn!(target: LOGGER, "{text}");
    }
}

// --- arguments ----------------------------------------------------------------

/// The first string of `arguments` under a spelling of `slot`
/// (`present_string_argument` / `string_argument` over a dict).
pub fn slot_string<'a>(
    arguments: &'a Map<String, Value>,
    slot: ToolArgumentSlot,
    roles: &ToolRoleMap,
    accept_empty: bool,
) -> Option<&'a str> {
    argument_names(slot, roles).iter().find_map(|name| {
        arguments
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| accept_empty || !text.is_empty())
    })
}

// --- the policies -------------------------------------------------------------

/// `ShellSafetyPolicyAdapter` (`tool_permission.py:208`).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ShellSafetyPolicyAdapter {
    /// The shell policy.
    pub policy: DefaultShellSafetyPolicy,
    /// What the host's tools do.
    pub roles: Arc<ToolRoleMap>,
}

impl ShellSafetyPolicyAdapter {
    /// The adapter of `policy` over the tools of `roles`.
    pub fn new(policy: DefaultShellSafetyPolicy, roles: Arc<ToolRoleMap>) -> Self {
        Self { policy, roles }
    }

    /// Whether the policy applies to calls of `side_effect_class`.
    pub fn applies(side_effect_class: &str) -> bool {
        side_effect_class == SIDE_EFFECT_SANDBOX
    }

    /// Whether the host declared a spelling for the command at all; when it
    /// did not, [`Self::undeclared`] is the decision.
    pub fn declared(&self) -> bool {
        !argument_names(ToolArgumentSlot::ShellCommand, &self.roles).is_empty()
    }

    /// The decision with no declared spelling (`:235-246`), warning once.
    pub fn undeclared(tool_name: &str) -> ToolPermissionDecision {
        warn_once(SHELL_UNDECLARED_WARNING, tool_name);
        ToolPermissionDecision::new(
            ToolPermissionOutcome::RequireApproval,
            "shell command argument spelling is not declared",
            PermissionStage::SafetyPolicy,
        )
    }

    /// The verdict on the command the arguments carry (`:247-259`), with
    /// `decide_command` standing for `self.policy.evaluate(command)`.
    pub fn decide_with(
        command: Option<&str>,
        decide_command: impl FnOnce(&str) -> (ShellPolicyVerdict, String),
    ) -> ToolPermissionDecision {
        let Some(command) = command else {
            return ToolPermissionDecision::allow();
        };
        let (verdict, reason) = decide_command(command);
        if verdict == ShellPolicyVerdict::Deny {
            return ToolPermissionDecision::new(
                ToolPermissionOutcome::Deny,
                reason,
                PermissionStage::SafetyPolicy,
            );
        }
        ToolPermissionDecision::allow()
    }

    /// `evaluate(tool, arguments, ctx)` over plain arguments.
    pub fn evaluate_arguments(
        &self,
        tool_name: &str,
        arguments: &Map<String, Value>,
    ) -> ToolPermissionDecision {
        if !self.declared() {
            return Self::undeclared(tool_name);
        }
        let command = slot_string(arguments, ToolArgumentSlot::ShellCommand, &self.roles, true);
        Self::decide_with(command, |text| {
            let decision = self.policy.evaluate(text);
            (decision.verdict, decision.reason)
        })
    }
}

impl ToolSafetyPolicy for ShellSafetyPolicyAdapter {
    fn applies_to(&self, _cx: &CallCx, side_effect_class: &str) -> Result<bool, PortError> {
        Ok(Self::applies(side_effect_class))
    }

    fn evaluate(
        &self,
        cx: &CallCx,
        tool: &Arc<dyn Tool>,
        arguments: &Map<String, Value>,
        _ctx: &ToolContext,
    ) -> Result<ToolPermissionDecision, PortError> {
        if !self.declared() {
            return Ok(Self::undeclared(&tool.name(cx)?));
        }
        Ok(self.evaluate_arguments("", arguments))
    }
}

/// What the address parser read: the host of a URL (`urlparse(url).hostname`,
/// `None` when it has none), or that the address is one this parser leaves
/// to the interpreter's own `urllib` (a bracketed host, or a non-ASCII
/// network location, whose checks need the interpreter's `ipaddress` and
/// NFKC tables).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UrlHost {
    /// The URL's host; `None` when it has none.
    Host(Option<String>),
    /// The address is left to a later check.
    Deferred,
}

/// `urlsplit`'s error for a network location with an unbalanced bracket.
pub const INVALID_IPV6_URL: &str = "Invalid IPv6 URL";

/// Bytes `urlsplit` removes anywhere in the URL.
const UNSAFE_URL_BYTES: [char; 3] = ['\t', '\r', '\n'];

/// `urlsplit`'s scheme characters.
fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

/// `urlparse(url).hostname` for the URLs whose answer does not depend on
/// the interpreter, as Python 3.12–3.14 compute it: leading C0 controls and
/// spaces stripped, tab/CR/LF removed, the scheme split off, the network
/// location up to the first of `/?#`, the user info dropped, the port cut at
/// `:`, the part before a `%` lowercased. `Err` is the reference's
/// `ValueError` text.
pub fn url_hostname(url: &str) -> Result<UrlHost, String> {
    let stripped = url.trim_start_matches(|c: char| c <= ' ');
    let cleaned: String = stripped
        .chars()
        .filter(|c| !UNSAFE_URL_BYTES.contains(c))
        .collect();
    let mut rest = cleaned.as_str();
    if let Some(i) = rest.find(':')
        && i > 0
    {
        let first = rest.chars().next().unwrap_or(' ');
        if first.is_ascii_alphabetic() && rest[..i].chars().all(is_scheme_char) {
            rest = &rest[i + 1..];
        }
    }
    let Some(after) = rest.strip_prefix("//") else {
        return Ok(UrlHost::Host(None));
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let netloc = &after[..end];
    let open = netloc.contains('[');
    let close = netloc.contains(']');
    if open != close {
        return Err(INVALID_IPV6_URL.to_owned());
    }
    if open || !netloc.is_ascii() {
        return Ok(UrlHost::Deferred);
    }
    let hostinfo = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let hostname = hostinfo.split_once(':').map_or(hostinfo, |(h, _)| h);
    if hostname.is_empty() {
        return Ok(UrlHost::Host(None));
    }
    let lowered = match hostname.split_once('%') {
        Some((host, zone)) => format!("{}%{zone}", host.to_ascii_lowercase()),
        None => hostname.to_ascii_lowercase(),
    };
    Ok(UrlHost::Host(Some(lowered)))
}

/// Python's `str.lower()`. Rust's full lowercase mapping is the same one
/// (special casing and the final sigma included); the Unicode version is
/// Rust's.
pub fn py_lower(text: &str) -> String {
    if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        text.to_lowercase()
    }
}

/// Reads a URL's host where [`url_hostname`] defers (the binding asks the
/// interpreter's `urllib.parse.urlparse`).
pub type HostReader = Arc<dyn Fn(&str) -> Result<Option<String>, PortError> + Send + Sync>;

/// `HttpDnsAllowlistPolicy` (`tool_permission.py:263`).
#[derive(Clone)]
pub struct HttpDnsAllowlistPolicy {
    /// The only hosts allowed; empty allows any.
    pub allowed_hosts: BTreeSet<String>,
    /// Hosts always refused.
    pub blocked_hosts: BTreeSet<String>,
    /// What the host's tools do.
    pub roles: Arc<ToolRoleMap>,
    /// Where a deferred address is read; without one, such an address is
    /// refused with an error rather than read differently.
    pub host_reader: Option<HostReader>,
}

impl std::fmt::Debug for HttpDnsAllowlistPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpDnsAllowlistPolicy")
            .field("allowed_hosts", &self.allowed_hosts)
            .field("blocked_hosts", &self.blocked_hosts)
            .field("roles", &self.roles)
            .finish_non_exhaustive()
    }
}

/// The class chain of `ValueError`.
pub const VALUE_ERROR: [&str; 3] = [
    "builtins.ValueError",
    "builtins.Exception",
    "builtins.BaseException",
];

impl HttpDnsAllowlistPolicy {
    /// The sets lowercased (`__post_init__`, `:293`).
    pub fn new(
        allowed_hosts: impl IntoIterator<Item = String>,
        blocked_hosts: impl IntoIterator<Item = String>,
        roles: Arc<ToolRoleMap>,
    ) -> Self {
        Self {
            allowed_hosts: allowed_hosts.into_iter().map(|h| py_lower(&h)).collect(),
            blocked_hosts: blocked_hosts.into_iter().map(|h| py_lower(&h)).collect(),
            roles,
            host_reader: None,
        }
    }

    /// Whether the policy applies to calls of `side_effect_class`.
    pub fn applies(side_effect_class: &str) -> bool {
        side_effect_class == SIDE_EFFECT_HTTP
    }

    /// Whether the host declared a URL slot, without which the policy cannot read the address.
    pub fn declared(&self) -> bool {
        !argument_names(ToolArgumentSlot::Url, &self.roles).is_empty()
    }

    /// The decision with no declared spelling (`:319-330`), warning once.
    pub fn undeclared(tool_name: &str) -> ToolPermissionDecision {
        warn_once(URL_UNDECLARED_WARNING, tool_name);
        ToolPermissionDecision::new(
            ToolPermissionOutcome::RequireApproval,
            "target address argument spelling is not declared",
            PermissionStage::SafetyPolicy,
        )
    }

    /// The host of `url`, with the reader for a deferred one.
    pub fn hostname(&self, url: &str) -> Result<Option<String>, PortError> {
        match url_hostname(url) {
            Ok(UrlHost::Host(host)) => Ok(host),
            Ok(UrlHost::Deferred) => match &self.host_reader {
                Some(read) => read(url),
                None => Err(PortError::exception(
                    VALUE_ERROR,
                    format!(
                        "the host of {} cannot be read natively: a bracketed or non-ASCII \
                         network location needs the interpreter's urllib",
                        str_repr(url)
                    ),
                )),
            },
            Err(message) => Err(PortError::exception(VALUE_ERROR, message)),
        }
    }

    /// The verdict on a host already read (`:338-357`); `host` is
    /// `urlparse(url).hostname`.
    pub fn decide_host(&self, host: Option<&str>) -> ToolPermissionDecision {
        let host = py_lower(host.unwrap_or(""));
        if host.is_empty() {
            return ToolPermissionDecision::new(
                ToolPermissionOutcome::Deny,
                "url missing host component",
                PermissionStage::SafetyPolicy,
            );
        }
        if self.blocked_hosts.contains(&host) {
            return ToolPermissionDecision::new(
                ToolPermissionOutcome::Deny,
                format!("host {} is on the blocklist", str_repr(&host)),
                PermissionStage::SafetyPolicy,
            );
        }
        if !self.allowed_hosts.is_empty() && !self.allowed_hosts.contains(&host) {
            return ToolPermissionDecision::new(
                ToolPermissionOutcome::Deny,
                format!("host {} not in DNS allowlist", str_repr(&host)),
                PermissionStage::SafetyPolicy,
            );
        }
        ToolPermissionDecision::allow()
    }

    /// The decision on calling a tool with `arguments`.
    pub fn evaluate_arguments(
        &self,
        tool_name: &str,
        arguments: &Map<String, Value>,
    ) -> Result<ToolPermissionDecision, PortError> {
        if !self.declared() {
            return Ok(Self::undeclared(tool_name));
        }
        let Some(url) = slot_string(arguments, ToolArgumentSlot::Url, &self.roles, false) else {
            return Ok(ToolPermissionDecision::allow());
        };
        let host = self.hostname(url)?;
        Ok(self.decide_host(host.as_deref()))
    }
}

impl ToolSafetyPolicy for HttpDnsAllowlistPolicy {
    fn applies_to(&self, _cx: &CallCx, side_effect_class: &str) -> Result<bool, PortError> {
        Ok(Self::applies(side_effect_class))
    }

    fn evaluate(
        &self,
        cx: &CallCx,
        tool: &Arc<dyn Tool>,
        arguments: &Map<String, Value>,
        _ctx: &ToolContext,
    ) -> Result<ToolPermissionDecision, PortError> {
        if !self.declared() {
            return Ok(Self::undeclared(&tool.name(cx)?));
        }
        self.evaluate_arguments("", arguments)
    }
}

/// `WorkspacePathPolicy` (`tool_permission.py:361`).
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct WorkspacePathPolicy {
    /// Path prefixes no call may touch.
    pub denied_path_prefixes: BTreeSet<String>,
    /// What the host's tools do.
    pub roles: Arc<ToolRoleMap>,
}

impl WorkspacePathPolicy {
    /// Whether the policy applies to calls of `side_effect_class`.
    pub fn applies(side_effect_class: &str) -> bool {
        side_effect_class == SIDE_EFFECT_WORKSPACE
    }

    /// The verdict on the path the arguments carry (`:382-394`). Which
    /// prefix matched does not reach the reason, so the order the
    /// reference's frozenset is walked in cannot show.
    pub fn decide_path(prefixes: &BTreeSet<String>, path: Option<&str>) -> ToolPermissionDecision {
        let Some(path) = path else {
            return ToolPermissionDecision::allow();
        };
        let denied = prefixes.iter().any(|prefix| {
            path == prefix || {
                let trimmed = prefix.trim_end_matches('/');
                path.strip_prefix(trimmed)
                    .is_some_and(|rest| rest.starts_with('/'))
            }
        });
        if denied {
            return ToolPermissionDecision::new(
                ToolPermissionOutcome::Deny,
                format!("path {} is denied by tenant policy", str_repr(path)),
                PermissionStage::SafetyPolicy,
            );
        }
        ToolPermissionDecision::allow()
    }

    /// The decision on calling a tool with `arguments`.
    pub fn evaluate_arguments(&self, arguments: &Map<String, Value>) -> ToolPermissionDecision {
        let path = slot_string(arguments, ToolArgumentSlot::Path, &self.roles, true);
        Self::decide_path(&self.denied_path_prefixes, path)
    }
}

impl ToolSafetyPolicy for WorkspacePathPolicy {
    fn applies_to(&self, _cx: &CallCx, side_effect_class: &str) -> Result<bool, PortError> {
        Ok(Self::applies(side_effect_class))
    }

    fn evaluate(
        &self,
        _cx: &CallCx,
        _tool: &Arc<dyn Tool>,
        arguments: &Map<String, Value>,
        _ctx: &ToolContext,
    ) -> Result<ToolPermissionDecision, PortError> {
        Ok(self.evaluate_arguments(arguments))
    }
}

// --- the hook stage -----------------------------------------------------------

/// Python's truthiness of a JSON value.
pub fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// What the hook stage read off a `HookResult`, for a caller that holds the
/// host's object: `modifications.get("requires_approval")` is truthy, the
/// token when it is a `str`, the action, the reason, and whether
/// `modifications.get("tool_input")` is a `dict`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HookFacts {
    /// Whether the hook asked for approval.
    pub requires_approval: bool,
    /// The approval token it gave.
    pub approval_token: Option<String>,
    /// Its action.
    pub action: Option<HookAction>,
    /// Its reason.
    pub reason: String,
    /// Whether its changed input is a dict.
    pub tool_input_is_dict: bool,
}

impl HookFacts {
    /// The facts of `result`.
    pub fn of(result: &HookResult) -> Self {
        Self {
            requires_approval: result
                .modifications
                .get("requires_approval")
                .is_some_and(json_truthy),
            approval_token: result
                .modifications
                .get("approval_token")
                .and_then(Value::as_str)
                .map(str::to_owned),
            action: Some(result.action),
            reason: result.reason.clone(),
            tool_input_is_dict: matches!(
                result.modifications.get("tool_input"),
                Some(Value::Object(_))
            ),
        }
    }
}

fn or_default(reason: &str, fallback: &str) -> String {
    if reason.is_empty() {
        fallback.to_owned()
    } else {
        reason.to_owned()
    }
}

/// `_project_hook_result` (`tool_permission.py:628`) over the facts. The
/// decision of a `MODIFY` with a dict `tool_input` has `modified_input`
/// left `None`: the caller puts the copy of its dict there (see
/// [`project_hook_result`]).
pub fn project_hook_facts(facts: &HookFacts) -> ToolPermissionDecision {
    if facts.requires_approval {
        let mut decision = ToolPermissionDecision::new(
            ToolPermissionOutcome::RequireApproval,
            facts.reason.clone(),
            PermissionStage::Hook,
        );
        decision.approval_token = facts.approval_token.clone();
        return decision;
    }
    match facts.action {
        Some(HookAction::Deny) => ToolPermissionDecision::new(
            ToolPermissionOutcome::Deny,
            or_default(&facts.reason, "blocked by policy"),
            PermissionStage::Hook,
        ),
        Some(HookAction::Modify) if facts.tool_input_is_dict => ToolPermissionDecision::new(
            ToolPermissionOutcome::Allow,
            or_default(&facts.reason, "modified by hook"),
            PermissionStage::Hook,
        ),
        Some(HookAction::Modify) => ToolPermissionDecision::new(
            ToolPermissionOutcome::Allow,
            facts.reason.clone(),
            PermissionStage::Hook,
        ),
        _ => ToolPermissionDecision::allow(),
    }
}

/// `_project_hook_result(hook_result, original_args)`.
pub fn project_hook_result(result: &HookResult) -> ToolPermissionDecision {
    let facts = HookFacts::of(result);
    let mut decision = project_hook_facts(&facts);
    if facts.action == Some(HookAction::Modify)
        && !facts.requires_approval
        && let Some(Value::Object(input)) = result.modifications.get("tool_input")
    {
        decision.modified_input = Some(input.clone());
    }
    decision
}

/// The decision of a hook stage that raised (`:595-610`): fail closed.
pub fn hook_failed() -> ToolPermissionDecision {
    ToolPermissionDecision::new(
        ToolPermissionOutcome::Deny,
        "hook dispatch failed; denying",
        PermissionStage::Hook,
    )
}

/// What follows the projection (`:612-625`): a satisfied pre-tool approval
/// and a covering session grant turn a `require_approval` into an allow.
/// `grant_covers` is asked only when it can change the answer.
pub fn settle_hook_decision<E>(
    decision: ToolPermissionDecision,
    skip_pre_tool_approval: bool,
    grant_covers: impl FnOnce() -> Result<bool, E>,
) -> Result<ToolPermissionDecision, E> {
    if skip_pre_tool_approval && decision.requires_approval() {
        return Ok(ToolPermissionDecision::new(
            ToolPermissionOutcome::Allow,
            "pre-tool approval already satisfied",
            PermissionStage::Hook,
        ));
    }
    if decision.requires_approval() && grant_covers()? {
        return Ok(ToolPermissionDecision::new(
            ToolPermissionOutcome::Allow,
            "session_grant_covers",
            PermissionStage::Hook,
        ));
    }
    Ok(decision)
}

/// The command `_session_grant_covers` matches (`:77`): `str(arguments.get
/// ("command") or "")`, `None` when that is empty. A non-string truthy value
/// is the caller's to render with `str()`; here it is `None`.
pub fn grant_command(arguments: &Map<String, Value>) -> Option<&str> {
    arguments
        .get("command")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
}

/// `any(grant_covers(grant, command) for grant in grants)`.
pub fn grants_cover(
    grants: &[CommandGrant],
    command: &str,
) -> Result<bool, crate::runtime::permission_widen::GrantIndexError> {
    for grant in grants {
        if grant_covers(grant, command)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The `PreToolUse` payload (`:586-592`).
pub fn hook_payload(
    ctx: &ToolContext,
    tool_name: &str,
    arguments: &Map<String, Value>,
    side_effect: &str,
) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert("run_id".into(), Value::String(ctx.run_id.clone()));
    payload.insert("tenant_id".into(), Value::String(ctx.tenant_id.clone()));
    payload.insert("tool_name".into(), Value::String(tool_name.to_owned()));
    payload.insert("tool_input".into(), Value::Object(arguments.clone()));
    payload.insert(
        "side_effect_class".into(),
        Value::String(side_effect.to_owned()),
    );
    payload
}

// --- the gate -----------------------------------------------------------------

/// The keyword arguments of `ToolPermissionGate.check` after `ctx`.
#[derive(Clone, Copy, Default)]
#[non_exhaustive]
pub struct CheckArgs<'a> {
    /// Which tools the run may see.
    pub visibility_policy: Option<&'a ToolVisibilityPolicy>,
    /// The only tools a subagent may use, for a child run.
    pub subagent_whitelist: Option<&'a [String]>,
    /// Whether the call is made by a child run.
    pub child_run: bool,
    /// The hooks the gate consults, when the host has them.
    pub hook_manager: Option<&'a Arc<dyn HookManager>>,
    /// Whether the `pre_tool_use` approval stage is skipped (the call is already approved).
    pub skip_pre_tool_approval: bool,
    /// `getattr(tool, "side_effect_class", None)` when it is a `str`.
    pub declared_side_effect_class: Option<&'a str>,
    /// Where the refusal of a tool the run disabled reads its wording.
    pub disabled_wording: DisabledWording<'a>,
}

/// `ToolPermissionGate` (`tool_permission.py:402`).
#[derive(Clone)]
pub struct ToolPermissionGate {
    roles: Arc<ToolRoleMap>,
    policies: Vec<Arc<dyn ToolSafetyPolicy>>,
    side_effect_map: HashMap<String, String>,
}

impl ToolPermissionGate {
    /// `ToolPermissionGate(policies=..., side_effect_map=..., roles=...)`:
    /// `None` policies are the defaults (over `shell`), an empty list none.
    pub fn new(
        policies: Option<Vec<Arc<dyn ToolSafetyPolicy>>>,
        side_effect_map: Option<HashMap<String, String>>,
        roles: Arc<ToolRoleMap>,
        shell: DefaultShellSafetyPolicy,
    ) -> Self {
        let policies = policies.unwrap_or_else(|| Self::default_policies(&roles, shell));
        Self {
            roles,
            policies,
            side_effect_map: side_effect_map.unwrap_or_default(),
        }
    }

    /// The gate the turn's dispatcher makes (`query.py:13587`):
    /// `ToolPermissionGate(policies=engine.tool_safety_policies, roles=...)`,
    /// where a host that passed `None` (`tool_safety_policies_default`) gets
    /// the defaults and an empty sequence gets none.
    pub fn for_ports(
        ports: &crate::ports::Ports,
        roles: Arc<ToolRoleMap>,
        shell: DefaultShellSafetyPolicy,
    ) -> Self {
        let policies =
            (!ports.tool_safety_policies_default).then(|| ports.tool_safety_policies.to_vec());
        Self::new(policies, None, roles, shell)
    }

    /// `_default_policies(roles)`: the shell deny patterns only.
    pub fn default_policies(
        roles: &Arc<ToolRoleMap>,
        shell: DefaultShellSafetyPolicy,
    ) -> Vec<Arc<dyn ToolSafetyPolicy>> {
        vec![Arc::new(ShellSafetyPolicyAdapter::new(
            shell,
            roles.clone(),
        ))]
    }

    /// What the host's tools do.
    pub fn roles(&self) -> &Arc<ToolRoleMap> {
        &self.roles
    }

    /// The safety policies, in order.
    pub fn policies(&self) -> &[Arc<dyn ToolSafetyPolicy>] {
        &self.policies
    }

    /// Stack an additional policy. Evaluated after the defaults.
    pub fn register_policy(&mut self, policy: Arc<dyn ToolSafetyPolicy>) {
        self.policies.push(policy);
    }

    /// The side-effect class of each tool, by name.
    pub fn side_effect_map(&self) -> &HashMap<String, String> {
        &self.side_effect_map
    }

    /// Override the side-effect class for a tool name.
    pub fn set_side_effect_class(&mut self, tool_name: &str, side_effect_class: &str) {
        self.side_effect_map
            .insert(tool_name.to_owned(), side_effect_class.to_owned());
    }

    /// `classify(tool)` (`:454`) with the tool's own declaration read.
    pub fn classify(&self, declared: Option<&str>, tool_name: &str) -> String {
        classify_with(declared, &self.side_effect_map, &self.roles, tool_name)
    }

    /// The whitelist stage (`:522-562`); `None` when it lets the call on.
    pub fn whitelist(
        &self,
        tool_name: &str,
        visibility: &ToolVisibilityPolicy,
        subagent_whitelist: Option<&[String]>,
        child_run: bool,
        wording: &DisabledWording<'_>,
    ) -> Option<ToolPermissionDecision> {
        whitelist_stage(
            &self.roles,
            tool_name,
            visibility,
            subagent_whitelist,
            child_run,
            wording,
        )
    }

    /// `await check(...)` (`:477`) over the ports. A policy or the tool that
    /// raises propagates, as in the reference; only the hook stage's
    /// `Exception` is a decision.
    pub async fn check(
        &self,
        cx: &CallCx,
        tool: &Arc<dyn Tool>,
        arguments: &Map<String, Value>,
        ctx: &ToolContext,
        args: CheckArgs<'_>,
    ) -> Result<ToolPermissionDecision, PortError> {
        let name = tool.name(cx)?;
        let default_policy = ToolVisibilityPolicy::default();
        let visibility = args.visibility_policy.unwrap_or(&default_policy);
        if let Some(decision) = self.whitelist(
            &name,
            visibility,
            args.subagent_whitelist,
            args.child_run,
            &args.disabled_wording,
        ) {
            return Ok(decision);
        }
        let side_effect = self.classify(args.declared_side_effect_class, &name);
        for policy in &self.policies {
            if !policy.applies_to(cx, &side_effect)? {
                continue;
            }
            let decision = policy.evaluate(cx, tool, arguments, ctx)?;
            if decision.outcome != ToolPermissionOutcome::Allow {
                return Ok(decision);
            }
        }
        let Some(hooks) = args.hook_manager else {
            return Ok(ToolPermissionDecision::allow());
        };
        let payload = hook_payload(ctx, &name, arguments, &side_effect);
        let result = hooks
            .invoke(cx, HookEvent::PreToolUse, payload, &ctx.tenant_id)
            .await;
        let hook_result = match result {
            Ok(result) => result,
            Err(PortError::Exception(raised))
                if !raised.is_instance("protocore._rs.UnbuiltError") =>
            {
                tracing::warn!(
                    target: LOGGER,
                    exc = %raised,
                    "PreToolUse hook raised for tool={name}; denying"
                );
                return Ok(hook_failed());
            }
            Err(other) => return Err(other),
        };
        let decision = project_hook_result(&hook_result);
        settle_hook_decision(decision, args.skip_pre_tool_approval, || {
            session_grant_covers(ctx, arguments)
        })
    }
}

/// `_session_grant_covers(ctx, arguments)` (`:75`) over the crate's run
/// state: its grants are host values holding [`CommandGrant`]s.
pub fn session_grant_covers(
    ctx: &ToolContext,
    arguments: &Map<String, Value>,
) -> Result<bool, PortError> {
    let Some(command) = grant_command(arguments) else {
        return Ok(false);
    };
    let Some(state) = ctx.run_state.as_ref() else {
        return Ok(false);
    };
    let grants = state.with(|data| data.session_grants.clone());
    if grants.is_empty() {
        return Ok(false);
    }
    let mut read = Vec::with_capacity(grants.len());
    for grant in &grants {
        let Some(grant) = grant.downcast_ref::<CommandGrant>() else {
            return Err(PortError::exception(
                [
                    "builtins.AttributeError",
                    "builtins.Exception",
                    "builtins.BaseException",
                ],
                "a session grant is not a CommandGrant",
            ));
        };
        read.push(grant.clone());
    }
    grants_cover(&read, command).map_err(|e| {
        PortError::exception(
            [
                "builtins.IndexError",
                "builtins.LookupError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            e.to_string(),
        )
    })
}

/// `classify` as a function of its inputs.
pub fn classify_with(
    declared: Option<&str>,
    side_effect_map: &HashMap<String, String>,
    roles: &ToolRoleMap,
    tool_name: &str,
) -> String {
    if let Some(declared) = declared {
        return declared.to_owned();
    }
    if let Some(found) = side_effect_map.get(tool_name) {
        return found.clone();
    }
    side_effect_class_for_roles(&roles.roles_of(Some(tool_name)))
        .unwrap_or(SIDE_EFFECT_STATE_ONLY)
        .to_owned()
}

/// The wording of the refusal of a tool the repeated-error breaker disabled
/// (`tool_disabled_refusal_text` and `tool_disabled_refusal_text_no_count`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DisabledRefusalTexts {
    /// For a tool whose tripping streak length was recorded; `{tool}` and
    /// `{count}` are filled.
    pub with_count: String,
    /// For one whose length was not recorded; `{tool}` is filled.
    pub no_count: String,
}

impl DisabledRefusalTexts {
    /// The wording as it was read off a run's constants.
    pub fn new(with_count: String, no_count: String) -> Self {
        Self {
            with_count,
            no_count,
        }
    }

    /// The wording a run's constants give: each text its own, its default
    /// when blank.
    pub fn of(rc: &LoopConstants) -> Self {
        Self {
            with_count: override_text(rc, "tool_disabled_refusal_text"),
            no_count: override_text(rc, "tool_disabled_refusal_text_no_count"),
        }
    }

    /// The defaults: a run wired without constants.
    pub fn defaults() -> Self {
        Self::of(&LoopConstants::default())
    }
}

/// Where the refusal of a disabled tool reads its wording
/// (`ctx.run_state.rc`, read only once a call is refused).
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub enum DisabledWording<'a> {
    /// A run that carries no constants.
    #[default]
    Defaults,
    /// The constants of the run.
    Of(&'a LoopConstants),
    /// The wording as the caller read it off the constants it holds.
    Given(&'a DisabledRefusalTexts),
}

impl DisabledWording<'_> {
    fn texts(&self) -> DisabledRefusalTexts {
        match self {
            Self::Defaults => DisabledRefusalTexts::defaults(),
            Self::Of(rc) => DisabledRefusalTexts::of(rc),
            Self::Given(texts) => (*texts).clone(),
        }
    }
}

/// `_run_disabled_reason(tool_name, streak, ctx)` (`:99`): why a tool the
/// repeated-error breaker stopped is refused. The streak is the length that
/// tripped the breaker for the tool, recorded when it did; a tool whose
/// streak was not recorded is described without a number.
pub fn run_disabled_reason(
    tool_name: &str,
    streak: Option<i64>,
    wording: &DisabledWording<'_>,
) -> String {
    let texts = wording.texts();
    match streak {
        None => texts
            .no_count
            .replace("{tool}", tool_name)
            .replace("{count}", "None"),
        Some(streak) => texts
            .with_count
            .replace("{tool}", tool_name)
            .replace("{count}", &streak.to_string()),
    }
}

/// The whitelist stage as a function of its inputs.
pub fn whitelist_stage(
    roles: &ToolRoleMap,
    tool_name: &str,
    visibility: &ToolVisibilityPolicy,
    subagent_whitelist: Option<&[String]>,
    child_run: bool,
    wording: &DisabledWording<'_>,
) -> Option<ToolPermissionDecision> {
    let refused = whitelist_with(tool_name, visibility, subagent_whitelist, wording, || {
        Ok::<_, std::convert::Infallible>(
            child_run && roles.has_role(Some(tool_name), ToolRole::NeverDelegated),
        )
    });
    match refused {
        Ok(decision) => decision,
        Err(never) => match never {},
    }
}

/// The whitelist stage with the delegated-run refusal asked of
/// `refuse_delegated` (`child_run and never_delegated in roles_of(name)`),
/// which is asked only once the visibility checks let the call on.
pub fn whitelist_with<E>(
    tool_name: &str,
    visibility: &ToolVisibilityPolicy,
    subagent_whitelist: Option<&[String]>,
    wording: &DisabledWording<'_>,
    refuse_delegated: impl FnOnce() -> Result<bool, E>,
) -> Result<Option<ToolPermissionDecision>, E> {
    let name = str_repr(tool_name);
    if visibility.blocked.contains(tool_name) {
        if let Some(streak) = visibility.run_disabled.get(tool_name) {
            return Ok(Some(ToolPermissionDecision::new(
                ToolPermissionOutcome::Deny,
                run_disabled_reason(tool_name, *streak, wording),
                PermissionStage::Whitelist,
            )));
        }
        return Ok(Some(ToolPermissionDecision::new(
            ToolPermissionOutcome::Deny,
            format!("tool {name} is on the tenant blocked list"),
            PermissionStage::Whitelist,
        )));
    }
    if !visibility.visible.is_empty()
        && !(visibility.visible.contains(tool_name)
            || visibility.pinned.contains(tool_name)
            || visibility.forced_pinned.contains(tool_name))
    {
        return Ok(Some(ToolPermissionDecision::new(
            ToolPermissionOutcome::Deny,
            format!("tool {name} is not in the tenant visible set"),
            PermissionStage::Whitelist,
        )));
    }
    if refuse_delegated()? {
        return Ok(Some(ToolPermissionDecision::new(
            ToolPermissionOutcome::Deny,
            format!("tool {name} is never offered to a delegated run"),
            PermissionStage::Whitelist,
        )));
    }
    if let Some(allow) = subagent_whitelist
        && !allow.is_empty()
        && !allow.iter().any(|n| n == tool_name)
    {
        return Ok(Some(ToolPermissionDecision::new(
            ToolPermissionOutcome::Deny,
            format!("tool {name} not in subagent whitelist"),
            PermissionStage::Whitelist,
        )));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn hostnames() {
        let host = |u: &str| url_hostname(u).unwrap();
        assert_eq!(
            host("https://Api.Example.com/x"),
            UrlHost::Host(Some("api.example.com".into()))
        );
        assert_eq!(host("  http://u:p@H:80/"), UrlHost::Host(Some("h".into())));
        assert_eq!(host("ht\ttp://a\n.b/"), UrlHost::Host(Some("a.b".into())));
        assert_eq!(host("example.com/x"), UrlHost::Host(None));
        assert_eq!(host("https:///x"), UrlHost::Host(None));
        assert_eq!(host("//x.org?q"), UrlHost::Host(Some("x.org".into())));
        assert_eq!(host("1http://x"), UrlHost::Host(None));
        assert_eq!(host("http://A%ZONE/"), UrlHost::Host(Some("a%ZONE".into())));
        assert_eq!(host("http://[::1]/"), UrlHost::Deferred);
        assert_eq!(host("http://пример.рф/"), UrlHost::Deferred);
        assert_eq!(url_hostname("http://[::1/"), Err(INVALID_IPV6_URL.into()));
        assert_eq!(url_hostname("http://::1]/"), Err(INVALID_IPV6_URL.into()));
    }

    #[test]
    fn workspace_prefixes() {
        let set: BTreeSet<String> = ["/etc/".to_string()].into();
        assert!(WorkspacePathPolicy::decide_path(&set, Some("/etc/passwd")).denied());
        assert!(WorkspacePathPolicy::decide_path(&set, Some("/etc")).allowed());
        assert!(WorkspacePathPolicy::decide_path(&set, Some("/etc/")).denied());
        assert!(WorkspacePathPolicy::decide_path(&set, Some("/etcetera")).allowed());
        assert!(WorkspacePathPolicy::decide_path(&set, None).allowed());
    }

    #[test]
    fn hook_projection() {
        let result = HookResult {
            action: HookAction::Modify,
            modifications: obj(json!({"tool_input": {"v": 1}})),
            ..HookResult::default()
        };
        let d = project_hook_result(&result);
        assert_eq!(d.reason, "modified by hook");
        assert_eq!(d.modified_input, Some(obj(json!({"v": 1}))));
        let approval = HookResult {
            action: HookAction::Deny,
            modifications: obj(json!({"requires_approval": 1, "approval_token": 3})),
            ..HookResult::default()
        };
        let d = project_hook_result(&approval);
        assert!(d.requires_approval());
        assert_eq!(d.approval_token, None);
        let deny = HookResult {
            action: HookAction::Deny,
            ..HookResult::default()
        };
        assert_eq!(project_hook_result(&deny).reason, "blocked by policy");
        let settled =
            settle_hook_decision::<()>(project_hook_result(&approval), false, || Ok(true));
        assert_eq!(settled.unwrap().reason, "session_grant_covers");
    }

    const D: DisabledWording<'static> = DisabledWording::Defaults;

    #[test]
    fn a_tool_the_run_disabled_says_so_and_quotes_the_streak_that_tripped_it() {
        let roles = ToolRoleMap::declare(
            Vec::<(String, Vec<ToolRole>)>::new(),
            Vec::<(ToolArgumentSlot, Vec<String>)>::new(),
        );
        let mut policy = ToolVisibilityPolicy::default();
        policy.blocked.insert("PageReader".into());
        policy.run_disabled.insert("PageReader".into(), Some(5));
        let reason = |policy: &ToolVisibilityPolicy, wording: &DisabledWording<'_>| {
            whitelist_stage(&roles, "PageReader", policy, None, false, wording)
                .unwrap()
                .reason
        };
        // The run's own cap is not the number quoted: the breaker's is.
        let rc = LoopConstants {
            max_consecutive_tool_errors: 9,
            ..LoopConstants::default()
        };
        assert_eq!(
            reason(&policy, &DisabledWording::Of(&rc)),
            "tool 'PageReader' is disabled for the rest of this run after 5 consecutive failures"
        );
        policy.run_disabled.insert("PageReader".into(), None);
        assert_eq!(
            reason(&policy, &D),
            "tool 'PageReader' is disabled for the rest of this run after repeated failures"
        );
        let own = LoopConstants {
            tool_disabled_refusal_text: "{tool} is off ({count} failures in a row)".into(),
            tool_disabled_refusal_text_no_count: "  ".into(),
            ..LoopConstants::default()
        };
        policy.run_disabled.insert("PageReader".into(), Some(4));
        assert_eq!(
            reason(&policy, &DisabledWording::Of(&own)),
            "PageReader is off (4 failures in a row)"
        );
        // A blank text is the default, not silence.
        policy.run_disabled.insert("PageReader".into(), None);
        assert_eq!(
            reason(&policy, &DisabledWording::Of(&own)),
            "tool 'PageReader' is disabled for the rest of this run after repeated failures"
        );
        // A tool the host blocked keeps the host's wording.
        policy.run_disabled.clear();
        assert_eq!(
            reason(&policy, &D),
            "tool 'PageReader' is on the tenant blocked list"
        );
    }

    #[test]
    fn a_run_disabled_tool_that_is_not_blocked_is_refused() {
        use crate::contracts::types::ContractModel;
        let mut policy = ToolVisibilityPolicy::default();
        policy.run_disabled.insert("Sense".into(), Some(3));
        let refused = policy.validate().unwrap_err();
        assert!(refused.ends_with("run_disabled names tools that are not blocked: Sense"));
        policy.blocked.insert("Sense".into());
        assert!(policy.validate().is_ok());
    }

    #[test]
    fn whitelist_order() {
        let roles = ToolRoleMap::declare(
            [("Agent".to_string(), vec![ToolRole::NeverDelegated])],
            Vec::<(ToolArgumentSlot, Vec<String>)>::new(),
        );
        let mut policy = ToolVisibilityPolicy::default();
        assert!(whitelist_stage(&roles, "Agent", &policy, None, false, &D).is_none());
        let d = whitelist_stage(&roles, "Agent", &policy, None, true, &D).unwrap();
        assert_eq!(d.reason, "tool 'Agent' is never offered to a delegated run");
        policy.visible.insert("X".into());
        policy.forced_pinned.insert("Agent".into());
        assert!(whitelist_stage(&roles, "Agent", &policy, Some(&[]), false, &D).is_none());
        let only = ["Y".to_string()];
        assert!(whitelist_stage(&roles, "Agent", &policy, Some(&only), false, &D).is_some());
    }

    #[test]
    fn classification() {
        let roles = ToolRoleMap::declare(
            [
                ("Bash".to_string(), vec![ToolRole::RunsShell]),
                ("Write".to_string(), vec![ToolRole::WritesPath]),
            ],
            Vec::<(ToolArgumentSlot, Vec<String>)>::new(),
        );
        let map = HashMap::from([("Bash".to_string(), "http".to_string())]);
        assert_eq!(classify_with(None, &map, &roles, "Bash"), "http");
        assert_eq!(classify_with(Some("x"), &map, &roles, "Bash"), "x");
        assert_eq!(classify_with(None, &map, &roles, "Write"), "workspace");
        assert_eq!(classify_with(None, &map, &roles, "Read"), "state_only");
    }
}
