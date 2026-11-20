// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/hooks.py @ 0e80b0c: the result of a
//! hook invocation and the registered hook descriptor. `IHookManager` is a
//! port trait (`crate::ports::hooks::HookManager`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::types::{ContractModel, HookEvent, lax, str_enum};

str_enum!(
    /// A hook's answer (`HookActionLiteral`; `HookActionKind` holds the same values).
    HookAction {
        /// Let the action go ahead.
        Allow = "allow",
        /// Refuse the action.
        Deny = "deny",
        /// Let it go ahead with the hook's changes.
        Modify = "modify",
    }
);

#[allow(clippy::derivable_impls)] // the enum is declared by str_enum!, which takes no #[default]
impl Default for HookAction {
    fn default() -> Self {
        Self::Allow
    }
}

/// `HookActionKind`: the action constants.
pub struct HookActionKind;

impl HookActionKind {
    /// Let the action go ahead.
    pub const ALLOW: HookAction = HookAction::Allow;
    /// Refuse the action.
    pub const DENY: HookAction = HookAction::Deny;
    /// Let it go ahead with the hook's changes.
    pub const MODIFY: HookAction = HookAction::Modify;
}

str_enum!(
    /// How a hook is executed (`HookExecutorKind`).
    HookExecutorKind {
        /// The hook calls an HTTP endpoint.
        Http = "http",
        /// The hook asks a model with a prompt.
        Prompt = "prompt",
        /// The hook asks a model to judge the action.
        Judge = "judge",
    }
);

str_enum!(
    /// What a failing hook does to the run (`HookFailureMode`).
    HookFailureMode {
        /// A failure of the hook lets the action through.
        Continue = "continue",
        /// A failure of the hook fails the run.
        FailRun = "fail_run",
    }
);

str_enum!(
    /// What happened when one hook fired.
    HookInvocationOutcome {
        /// The hook ran and let the action through unchanged.
        Success = "success",
        /// The hook refused the action.
        Blocked = "blocked",
        /// The hook changed the action.
        Mutated = "mutated",
        /// The hook failed.
        Error = "error",
        /// The hook ran out of time.
        Timeout = "timeout",
        /// The hook did not apply.
        Skipped = "skipped",
    }
);

/// `HookSpec.priority` when none is given.
pub const DEFAULT_HOOK_PRIORITY: i64 = 100;

fn default_priority() -> i64 {
    DEFAULT_HOOK_PRIORITY
}

fn default_true() -> bool {
    true
}

fn continue_mode() -> HookFailureMode {
    HookFailureMode::Continue
}

/// The result of invoking hooks for one event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HookResult {
    /// What the hooks decided.
    #[serde(default)]
    pub action: HookAction,
    /// Human-readable explanation (logged + surfaced in audit).
    #[serde(default)]
    pub reason: String,
    /// Optional payload patches (only honored for `action='modify'`).
    #[serde(default)]
    pub modifications: Map<String, Value>,
    /// Per-hook raw results (for telemetry; not interpreted by loop).
    #[serde(default)]
    pub raw_results: Vec<Map<String, Value>>,
}

impl ContractModel for HookResult {}

/// A registered hook descriptor (HTTP endpoint, LLM prompt or LLM judge).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HookSpec {
    /// The hook's id.
    pub id: String,
    /// The tenant it is registered for.
    pub tenant_id: String,
    /// The event it fires on.
    pub event: HookEvent,
    /// How it runs: an HTTP call, an LLM prompt or an LLM judge.
    pub executor: HookExecutorKind,
    /// The executor's settings (URL, prompt, model, ...).
    #[serde(default)]
    pub config: Map<String, Value>,
    /// JSONB filter expression — `{tool_name: {$in: [...]}, ...}`.
    #[serde(default)]
    pub matchers: Map<String, Value>,
    /// The order among hooks of one event; lower runs first.
    #[serde(default = "default_priority", deserialize_with = "lax::int")]
    pub priority: i64,
    /// What a failure of the hook does to the action: allow it or refuse it.
    #[serde(default = "continue_mode")]
    pub failure_mode: HookFailureMode,
    /// Whether the hook fires.
    #[serde(default = "default_true", deserialize_with = "lax::boolean")]
    pub enabled: bool,
    /// Whether the hook ships with the runtime rather than being the tenant's.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub bundled: bool,
    /// Human-readable label — surfaces in dashboard + audit.
    #[serde(default)]
    pub name: Option<String>,
}

impl ContractModel for HookSpec {}

/// The audit record emitted on every hook fire.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HookInvocation {
    /// The hook that fired.
    pub hook_id: String,
    /// The event it fired on.
    pub hook_event: HookEvent,
    /// How the invocation ended.
    pub outcome: HookInvocationOutcome,
    /// How long it took, in milliseconds.
    #[serde(deserialize_with = "lax::int")]
    pub duration_ms: i64,
    /// Why it failed, when it did.
    #[serde(default)]
    pub error: Option<String>,
}

impl ContractModel for HookInvocation {}
