// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tool ABC as a trait.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
pub const SUBAGENT_DISPATCH_ORDER_METADATA_KEY: &str = "protocore.subagent_dispatch_order";
pub const SUBAGENT_DISPATCH_GROUP_METADATA_KEY: &str = "protocore.subagent_dispatch_group";
pub const SUBAGENT_TREE_PERMIT_METADATA_KEY: &str = "protocore.subagent_tree_permit";
#[derive(Debug, thiserror::Error)]
pub enum ToolError { #[error("{0}")] Message(String) }
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ToolInvocationError(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ToolPolicyDenied(pub String);
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolContext {
    pub tenant_id: String,
    #[serde(default)] pub account_id: String,
    pub run_id: String,
    pub session_id: String,
    #[serde(default)] pub workspace_id: Option<String>,
    #[serde(default)] pub metadata: HashMap<String, Value>,
}
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
}
