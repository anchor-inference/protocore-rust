// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/middleware.py @ 5e0f073: the lifecycle
//! contract - one extension seam for the whole run. The handler types and
//! `ILifecycleRegistry` are the ports area's (`crate::ports::hooks`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::types::{ContractModel, HookEvent, lax, str_enum};
use crate::ports::hooks::Handler;

str_enum!(
    /// What a registration is allowed to do at its coordinate.
    RegistrationKind {
        Observe = "observe",
        Decide = "decide",
        Transform = "transform",
        Around = "around",
        Notify = "notify",
    }
);

str_enum!(
    /// The answer a coordinate carries back to the loop.
    LifecycleVerdict { Allow = "allow", Deny = "deny", RequireApproval = "require_approval", FailRun = "fail_run" }
);

#[allow(clippy::derivable_impls)] // the enum is declared by str_enum!, which takes no #[default]
impl Default for LifecycleVerdict {
    fn default() -> Self {
        Self::Allow
    }
}

/// Verdicts that stop the guarded action.
pub const BLOCKING_VERDICTS: &[LifecycleVerdict] = &[
    LifecycleVerdict::Deny,
    LifecycleVerdict::RequireApproval,
    LifecycleVerdict::FailRun,
];
/// Kinds whose failure fails the coordinate closed.
pub const FAIL_CLOSED_KINDS: &[RegistrationKind] = &[
    RegistrationKind::Decide,
    RegistrationKind::Transform,
    RegistrationKind::Around,
];
/// Kinds whose failure is isolated and logged.
pub const FAIL_ISOLATED_KINDS: &[RegistrationKind] =
    &[RegistrationKind::Observe, RegistrationKind::Notify];

impl LifecycleVerdict {
    pub fn is_blocking(self) -> bool {
        BLOCKING_VERDICTS.contains(&self)
    }
}

/// Where a registration applies; an unset field means "any".
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LifecycleScope {
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
}

/// The scope that admits every context (`ANY_SCOPE`).
pub const ANY_SCOPE: LifecycleScope = LifecycleScope {
    tenant_id: None,
    session_id: None,
    run_id: None,
};

impl LifecycleScope {
    /// Whether this scope admits `context`.
    pub fn matches(&self, context: &LifecycleContext) -> bool {
        let admits = |wanted: &Option<String>, actual: &str| {
            wanted.as_deref().is_none_or(|wanted| wanted == actual)
        };
        admits(&self.tenant_id, &context.tenant_id)
            && admits(&self.session_id, &context.session_id)
            && admits(&self.run_id, &context.run_id)
    }
}

impl ContractModel for LifecycleScope {}

/// What a registration is handed: the coordinate plus the run's identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LifecycleContext {
    pub point: HookEvent,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub tenant_id: String,
    #[serde(default)]
    pub payload: Map<String, Value>,
}

impl LifecycleContext {
    pub fn new(point: HookEvent) -> Self {
        Self {
            point,
            run_id: String::new(),
            session_id: String::new(),
            tenant_id: String::new(),
            payload: Map::new(),
        }
    }

    /// The same coordinate and identity with a different payload.
    pub fn with_payload(&self, payload: Map<String, Value>) -> Self {
        Self {
            payload,
            ..self.clone()
        }
    }
}

impl ContractModel for LifecycleContext {}

/// What a `decide`, `transform` or `around` registration returns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LifecycleDecision {
    #[serde(default)]
    pub verdict: LifecycleVerdict,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub approval_token: Option<String>,
    #[serde(default)]
    pub replacement: Option<Map<String, Value>>,
}

impl ContractModel for LifecycleDecision {}

/// A registration that could not answer, and what was done about it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LifecycleFailure {
    pub owner: String,
    pub point: HookEvent,
    pub kind: RegistrationKind,
    pub error: String,
    #[serde(deserialize_with = "lax::boolean")]
    pub isolated: bool,
}

impl ContractModel for LifecycleFailure {}

/// The aggregate the loop reads after a coordinate has been dispatched.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LifecycleOutcome {
    #[serde(default)]
    pub verdict: LifecycleVerdict,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub approval_token: Option<String>,
    #[serde(default)]
    pub payload: Map<String, Value>,
    #[serde(default)]
    pub decided_by: String,
    #[serde(default)]
    pub failures: Vec<LifecycleFailure>,
}

impl LifecycleOutcome {
    pub fn allowed(&self) -> bool {
        self.verdict == LifecycleVerdict::Allow
    }
}

impl ContractModel for LifecycleOutcome {}

/// Removes one registration; calling it twice is not an error.
#[non_exhaustive]
pub struct LifecycleDisposer {
    remove: Box<dyn Fn() -> bool + Send + Sync>,
    disposed: AtomicBool,
    pub owner: String,
    pub point: HookEvent,
}

impl LifecycleDisposer {
    pub fn new(
        remove: impl Fn() -> bool + Send + Sync + 'static,
        owner: impl Into<String>,
        point: HookEvent,
    ) -> Self {
        Self {
            remove: Box::new(remove),
            disposed: AtomicBool::new(false),
            owner: owner.into(),
            point,
        }
    }

    pub fn disposed(&self) -> bool {
        self.disposed.load(Ordering::SeqCst)
    }

    /// Remove the registration; `true` only on the first call that removed it.
    pub fn dispose(&self) -> bool {
        if self.disposed.swap(true, Ordering::SeqCst) {
            return false;
        }
        (self.remove)()
    }
}

impl std::fmt::Debug for LifecycleDisposer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = if self.disposed() { "disposed" } else { "live" };
        write!(
            f,
            "<LifecycleDisposer {}@{} {state}>",
            self.owner, self.point
        )
    }
}

/// `LifecycleRegistration.priority` when none is given.
pub const DEFAULT_REGISTRATION_PRIORITY: i64 = 100;

/// One handler placed on one coordinate by one owner. Equality ignores
/// `seq` and compares the handler by identity, as the reference's dataclass
/// does (`compare=False` on `seq`; functions compare by identity).
#[derive(Clone)]
pub struct LifecycleRegistration {
    pub point: HookEvent,
    pub kind: RegistrationKind,
    pub owner: String,
    pub handler: Handler,
    pub scope: LifecycleScope,
    pub priority: i64,
    pub timeout_s: Option<f64>,
    pub seq: i64,
}

impl LifecycleRegistration {
    pub fn fail_closed(&self) -> bool {
        FAIL_CLOSED_KINDS.contains(&self.kind)
    }
}

fn same_handler(left: &Handler, right: &Handler) -> bool {
    match (left, right) {
        (Handler::Lifecycle(left), Handler::Lifecycle(right)) => Arc::ptr_eq(left, right),
        (Handler::Around(left), Handler::Around(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

impl PartialEq for LifecycleRegistration {
    fn eq(&self, other: &Self) -> bool {
        self.point == other.point
            && self.kind == other.kind
            && self.owner == other.owner
            && same_handler(&self.handler, &other.handler)
            && self.scope == other.scope
            && self.priority == other.priority
            && self.timeout_s == other.timeout_s
    }
}

impl std::fmt::Debug for LifecycleRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LifecycleRegistration")
            .field("point", &self.point)
            .field("kind", &self.kind)
            .field("owner", &self.owner)
            .field("scope", &self.scope)
            .field("priority", &self.priority)
            .field("timeout_s", &self.timeout_s)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}
