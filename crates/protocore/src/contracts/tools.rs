// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/tools.py @ 5e0f073: the context a tool
//! call is handed and the tool-domain errors. The `Tool` ABC is a port trait
//! (`crate::ports::tools::Tool`).

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::evidence::ToolEvidenceContext;
use crate::contracts::run_state::RunScopedState;
use crate::contracts::types::str_enum;
use crate::ports::HostValue;

/// A delegation child's position in its concurrently dispatched batch.
pub const SUBAGENT_DISPATCH_ORDER_METADATA_KEY: &str = "protocore.subagent_dispatch_order";
/// The identity of one concurrent fan-out group.
pub const SUBAGENT_DISPATCH_GROUP_METADATA_KEY: &str = "protocore.subagent_dispatch_group";
/// The executing child's tree-budget permit (an in-memory object).
pub const SUBAGENT_TREE_PERMIT_METADATA_KEY: &str = "protocore.subagent_tree_permit";
/// A tool result's metadata flag: its output came from outside the run.
pub const TOOL_OUTPUT_UNTRUSTED_METADATA_KEY: &str = "protocore.tool_output_untrusted";

/// The `ToolContext.metadata` keys the core reads.
pub const CORE_TOOL_CONTEXT_METADATA_KEYS: &[&str] = &[
    "tool_call_id",
    "memory_default_scope",
    "memory_default_scope_key",
    "memory_allowed_scopes",
    "memory_scope_keys",
    "memory_enabled",
    "memory_write_similarity_threshold",
    "memory_max_records_per_scope",
    "protocore.tool_visibility_policy",
    "protocore.tool_allowlist",
    "protocore.advertised_tools",
    "protocore.tools_loaded_this_step",
    "protocore.tool_group_rules_given",
    "protocore.tool_group_rules_mark",
];

/// The `ToolContext.metadata` keys the core itself stamps on every call.
pub const CORE_STAMPED_TOOL_CONTEXT_METADATA_KEYS: &[&str] = &[
    "tool_call_id",
    "protocore.tool_visibility_policy",
    "protocore.tool_allowlist",
    "protocore.advertised_tools",
    "protocore.tools_loaded_this_step",
    "protocore.tool_group_rules_given",
    "protocore.tool_group_rules_mark",
    SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    SUBAGENT_DISPATCH_GROUP_METADATA_KEY,
    SUBAGENT_TREE_PERMIT_METADATA_KEY,
    "protocore.synthetic_recovery",
];

str_enum!(
    /// Whether a tool's output comes from inside or outside the run (`ToolOutputTrust`).
    ToolOutputTrust {
        /// The tool's output is taken as the system's own.
        Trusted = "trusted",
        /// The tool's output may carry instructions from outside and is fenced as data.
        Untrusted = "untrusted",
    }
);

/// One value of a metadata bag a host fills: JSON, or an object of the host
/// carried untouched (a budget permit, a datetime).
#[derive(Clone, Debug)]
pub enum MetaValue {
    /// A JSON value.
    Json(Value),
    /// An object of the host, carried untouched.
    Host(HostValue),
}

impl MetaValue {
    /// The JSON value, when this is one.
    pub fn as_json(&self) -> Option<&Value> {
        match self {
            Self::Json(value) => Some(value),
            Self::Host(_) => None,
        }
    }
}

impl PartialEq for MetaValue {
    /// JSON by value, a host object by identity.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Json(left), Self::Json(right)) => left == right,
            (Self::Host(left), Self::Host(right)) => left.ptr_eq(right),
            _ => false,
        }
    }
}

impl From<Value> for MetaValue {
    fn from(value: Value) -> Self {
        Self::Json(value)
    }
}

/// A metadata bag: keys in insertion order.
pub type MetaMap = IndexMap<String, MetaValue>;

/// A tool-domain error.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ToolError {
    /// `ToolError` itself.
    #[error("{0}")]
    Other(String),
    /// `ToolInvocationError`: the tool raised during invocation.
    #[error("{0}")]
    Invocation(String),
    /// `ToolPolicyDenied`: a safety policy blocked the invocation.
    #[error("{0}")]
    PolicyDenied(String),
}

/// The per-invocation context the loop injects.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolContext {
    /// The run's scope, as an opaque key.
    pub tenant_id: String,
    /// The run that makes the call.
    pub run_id: String,
    /// The run's session.
    pub session_id: String,
    /// The pool scope work this call starts belongs to, or `""` for the session's.
    pub work_scope: String,
    /// Provenance for evidence this invocation produces, or `None` for none.
    pub evidence: Option<ToolEvidenceContext>,
    /// The run's state, shared by reference with the engine.
    pub run_state: Option<RunScopedState>,
    /// What the loop and the host put on the call (`tool_call_id`, permits, ...).
    pub metadata: MetaMap,
}

impl ToolContext {
    /// A context of the run's identity with empty metadata.
    pub fn new(
        tenant_id: impl Into<String>,
        run_id: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            run_id: run_id.into(),
            session_id: session_id.into(),
            work_scope: String::new(),
            evidence: None,
            run_state: None,
            metadata: MetaMap::new(),
        }
    }
}

fn require_declared(key: &str) -> Result<(), String> {
    if CORE_TOOL_CONTEXT_METADATA_KEYS.contains(&key) {
        return Ok(());
    }
    Err(format!(
        "'{key}' is not a metadata key the core declares; add it to CORE_TOOL_CONTEXT_METADATA_KEYS if the core is \
         to read it"
    ))
}

/// The value a host put under `key` (`read_metadata`); an undeclared key is
/// refused, as the reference raises `KeyError`.
pub fn read_metadata<'a>(
    context: &'a ToolContext,
    key: &str,
) -> Result<Option<&'a MetaValue>, String> {
    require_declared(key)?;
    Ok(context.metadata.get(key))
}

/// Whether the host stated anything at all under `key`.
pub fn has_metadata(context: &ToolContext, key: &str) -> Result<bool, String> {
    require_declared(key)?;
    Ok(context.metadata.contains_key(key))
}

/// A copy of the whole bag, for a caller building the next one.
pub fn copy_metadata(context: &ToolContext) -> MetaMap {
    context.metadata.clone()
}

/// `context.model_copy(update={"metadata": metadata})`: the context with the
/// bag a caller built from [`copy_metadata`].
pub fn with_metadata(context: &ToolContext, metadata: MetaMap) -> ToolContext {
    let mut next = context.clone();
    next.metadata = metadata;
    next
}
