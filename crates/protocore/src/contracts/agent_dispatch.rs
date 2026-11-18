// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/agent_dispatch.py @ 5e0f073.
//!
//! The error hierarchy of the subagent registry and dispatch. The registry
//! (`IAgentDispatch`), the delegation tool contract (`IDelegationTool`) and
//! `SubagentHandle` - the work pool's `WorkHandle` over a subagent result,
//! deliberately an alias and not a type of its own - are ports
//! (`crate::ports`); `SubagentDef`, `SubagentTask` and `SubagentResult` are
//! contracts of `contracts::types`.

/// A subagent id that is not registered for the tenant
/// (`SubagentNotFoundError`), with what a caller needs to render a
/// self-healing message without parsing it: what was asked for, what is
/// available, and the closest match.
#[derive(Clone, Debug, Default, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SubagentNotFoundError {
    /// The error text, naming the id that was asked for.
    pub message: String,
    /// The subagent id the caller asked for, when it named one.
    pub requested: Option<String>,
    /// The subagent ids registered for the tenant, which the caller may use instead.
    pub available: Vec<String>,
    /// The registered id closest to the requested one, offered as the likely intended name.
    pub suggestion: Option<String>,
}

impl SubagentNotFoundError {
    /// An error carrying only its message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }
}

/// The dispatch's errors (`AgentDispatchError` and its subclasses).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AgentDispatchError {
    /// `AgentDispatchError` itself.
    #[error("{0}")]
    Other(String),
    /// `SubagentNotFoundError`.
    #[error(transparent)]
    SubagentNotFound(SubagentNotFoundError),
}

impl AgentDispatchError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        match self {
            AgentDispatchError::Other(_) => &["AgentDispatchError"],
            AgentDispatchError::SubagentNotFound(_) => {
                &["SubagentNotFoundError", "AgentDispatchError"]
            }
        }
    }

    /// The reference's class name of this error.
    pub fn class_name(&self) -> &'static str {
        self.lineage()[0]
    }
}

impl From<SubagentNotFoundError> for AgentDispatchError {
    fn from(error: SubagentNotFoundError) -> Self {
        AgentDispatchError::SubagentNotFound(error)
    }
}
