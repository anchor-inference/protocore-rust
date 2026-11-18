// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/hooks.py @ 5e0f073: the result of a
//! hook invocation and the registered hook descriptor. `IHookManager` is a
//! port trait (`crate::ports::hooks::HookManager`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::types::{ContractModel, HookEvent, lax, str_enum};

str_enum!(
    /// A hook's answer (`HookActionLiteral`; `HookActionKind` holds the same values).
    HookAction { Allow = "allow", Deny = "deny", Modify = "modify" }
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
    pub const ALLOW: HookAction = HookAction::Allow;
    pub const DENY: HookAction = HookAction::Deny;
    pub const MODIFY: HookAction = HookAction::Modify;
}

str_enum!(
    /// How a hook is executed (`HookExecutorKind`).
    HookExecutorKind { Http = "http", Prompt = "prompt", Judge = "judge" }
);

str_enum!(
    /// What a failing hook does to the run (`HookFailureMode`).
    HookFailureMode { Continue = "continue", FailRun = "fail_run" }
);

str_enum!(
    /// What happened when one hook fired.
    HookInvocationOutcome {
        Success = "success",
        Blocked = "blocked",
        Mutated = "mutated",
        Error = "error",
        Timeout = "timeout",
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
    #[serde(default)]
    pub action: HookAction,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub modifications: Map<String, Value>,
    #[serde(default)]
    pub raw_results: Vec<Map<String, Value>>,
}

impl ContractModel for HookResult {}

/// A registered hook descriptor (HTTP endpoint, LLM prompt or LLM judge).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HookSpec {
    pub id: String,
    pub tenant_id: String,
    pub event: HookEvent,
    pub executor: HookExecutorKind,
    #[serde(default)]
    pub config: Map<String, Value>,
    #[serde(default)]
    pub matchers: Map<String, Value>,
    #[serde(default = "default_priority", deserialize_with = "lax::int")]
    pub priority: i64,
    #[serde(default = "continue_mode")]
    pub failure_mode: HookFailureMode,
    #[serde(default = "default_true", deserialize_with = "lax::boolean")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub bundled: bool,
    #[serde(default)]
    pub name: Option<String>,
}

impl ContractModel for HookSpec {}

/// The audit record emitted on every hook fire.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HookInvocation {
    pub hook_id: String,
    pub hook_event: HookEvent,
    pub outcome: HookInvocationOutcome,
    #[serde(deserialize_with = "lax::int")]
    pub duration_ms: i64,
    #[serde(default)]
    pub error: Option<String>,
}

impl ContractModel for HookInvocation {}
