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
        /// Sees the coordinate and changes nothing.
        Observe = "observe",
        /// Gives a verdict on the action.
        Decide = "decide",
        /// Changes what the coordinate carries.
        Transform = "transform",
        /// Runs around the action and may replace it.
        Around = "around",
        /// Is told after the fact, without waiting for it.
        Notify = "notify",
    }
);

str_enum!(
    /// The answer a coordinate carries back to the loop.
    LifecycleVerdict {
        /// Let the action go ahead.
        Allow = "allow",
        /// Refuse the action.
        Deny = "deny",
        /// Hold the action until a person approves it.
        RequireApproval = "require_approval",
        /// Fail the run.
        FailRun = "fail_run",
    }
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
    /// Whether the verdict stops the action (a denial or an ask).
    pub fn is_blocking(self) -> bool {
        BLOCKING_VERDICTS.contains(&self)
    }
}

/// Where a registration applies; an unset field means "any".
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LifecycleScope {
    /// The tenant it applies to; `None` is any.
    #[serde(default)]
    pub tenant_id: Option<String>,
    /// The session it applies to; `None` is any.
    #[serde(default)]
    pub session_id: Option<String>,
    /// The run it applies to; `None` is any.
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
    /// The coordinate being dispatched.
    pub point: HookEvent,
    /// The run's id.
    #[serde(default)]
    pub run_id: String,
    /// The run's session.
    #[serde(default)]
    pub session_id: String,
    /// The run's tenant.
    #[serde(default)]
    pub tenant_id: String,
    /// What the coordinate carries (the tool call, the message, ...).
    #[serde(default)]
    pub payload: Map<String, Value>,
}

impl LifecycleContext {
    /// A context of `point` with empty identity and payload.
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
    /// What the registration decided.
    #[serde(default)]
    pub verdict: LifecycleVerdict,
    /// Why, for the model and the logs.
    #[serde(default)]
    pub reason: String,
    /// The token an approver quotes, when the verdict asks for approval.
    #[serde(default)]
    pub approval_token: Option<String>,
    /// Payload that supersedes the one the handler was given.
    #[serde(default)]
    pub replacement: Option<Map<String, Value>>,
}

impl ContractModel for LifecycleDecision {}

/// A registration that could not answer, and what was done about it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LifecycleFailure {
    /// The owner of the registration that failed.
    pub owner: String,
    /// The coordinate it was on.
    pub point: HookEvent,
    /// Its kind (decide, transform, around, observe).
    pub kind: RegistrationKind,
    /// What went wrong.
    pub error: String,
    /// `True` when the failure was logged and the outcome left untouched.
    #[serde(deserialize_with = "lax::boolean")]
    pub isolated: bool,
}

impl ContractModel for LifecycleFailure {}

/// The aggregate the loop reads after a coordinate has been dispatched.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LifecycleOutcome {
    /// The verdict the coordinate came to.
    #[serde(default)]
    pub verdict: LifecycleVerdict,
    /// Why, from the registration that decided.
    #[serde(default)]
    pub reason: String,
    /// The token an approver quotes, when the verdict asks for approval.
    #[serde(default)]
    pub approval_token: Option<String>,
    /// The payload as it stands after every applied `transform`.
    #[serde(default)]
    pub payload: Map<String, Value>,
    /// Owner of the registration that produced a non-`allow` verdict.
    #[serde(default)]
    pub decided_by: String,
    /// The registrations that could not answer.
    #[serde(default)]
    pub failures: Vec<LifecycleFailure>,
}

impl LifecycleOutcome {
    /// Whether the action may go ahead.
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
    /// The owner of the registration it removes.
    pub owner: String,
    /// The coordinate of that registration.
    pub point: HookEvent,
}

impl LifecycleDisposer {
    /// A disposer that runs `remove` once.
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

    /// Whether it has run.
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
    /// The coordinate the handler is placed on.
    pub point: HookEvent,
    /// How the handler takes part (decide, transform, around, observe).
    pub kind: RegistrationKind,
    /// Who placed it; a disposer removes by owner.
    pub owner: String,
    /// The handler.
    pub handler: Handler,
    /// Where it applies.
    pub scope: LifecycleScope,
    /// The order among registrations of one coordinate; lower runs first.
    pub priority: i64,
    /// How long the handler may take, in seconds; `None` is no limit.
    pub timeout_s: Option<f64>,
    /// Registration order; breaks priority ties so the chain is deterministic.
    pub seq: i64,
}

impl LifecycleRegistration {
    /// Whether a failure of the handler refuses the action rather than letting it through.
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
