// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IAgentDispatch trait.

use crate::contracts::types::{SubagentDef, SubagentResult, SubagentTask};

#[derive(Debug, thiserror::Error)]
pub enum AgentDispatchError {
    #[error("{0}")]
    Message(String),
}
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SubagentNotFoundError(pub String);

#[async_trait::async_trait]
pub trait IAgentDispatch: Send + Sync {
    async fn list_subagents(&self, tenant_id: &str)
    -> Result<Vec<SubagentDef>, AgentDispatchError>;
    async fn get(
        &self,
        tenant_id: &str,
        subagent_id: &str,
    ) -> Result<SubagentDef, SubagentNotFoundError>;
    async fn dispatch(&self, task: SubagentTask) -> Result<SubagentResult, AgentDispatchError>;
}
