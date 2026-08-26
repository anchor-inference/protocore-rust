// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hook contracts.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const HOOK_ACTION_ALLOW: &str = "allow";
pub const HOOK_ACTION_DENY: &str = "deny";
pub const HOOK_ACTION_MODIFY: &str = "modify";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookResult {
    #[serde(default = "allow")]
    pub action: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub modifications: HashMap<String, Value>,
    #[serde(default)]
    pub raw_results: Vec<HashMap<String, Value>>,
}

fn allow() -> String {
    HOOK_ACTION_ALLOW.into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookSpec {
    pub id: String,
    pub tenant_id: String,
    pub event: String,
    pub executor: String,
    #[serde(default)]
    pub config: HashMap<String, Value>,
    #[serde(default)]
    pub matchers: HashMap<String, Value>,
    #[serde(default = "priority_default")]
    pub priority: i64,
    #[serde(default = "continue_default")]
    pub failure_mode: String,
    #[serde(default = "true_default")]
    pub enabled: bool,
    #[serde(default)]
    pub bundled: bool,
    #[serde(default)]
    pub name: Option<String>,
}

fn priority_default() -> i64 {
    100
}
fn continue_default() -> String {
    "continue".into()
}
fn true_default() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookInvocation {
    pub hook_id: String,
    pub hook_event: String,
    pub outcome: String,
    pub duration_ms: i64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("{0}")]
    Message(String),
}

#[async_trait::async_trait]
pub trait IHookManager: Send + Sync {
    async fn invoke(
        &self,
        event: &str,
        payload: Value,
        tenant_id: &str,
    ) -> Result<HookResult, HookError>;
    async fn register(&self, spec: HookSpec) -> Result<(), HookError>;
    async fn unregister(&self, hook_id: &str, tenant_id: &str) -> Result<(), HookError>;
    async fn list(
        &self,
        tenant_id: &str,
        event: Option<&str>,
    ) -> Result<Vec<HookSpec>, HookError>;
}
