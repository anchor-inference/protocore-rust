// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/tool_outcome.py @ 5e0f073: a tool
//! call's outcome as the outcome store keeps it. `IToolOutcomeStore` is a
//! port trait.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::types::{ContractModel, lax, str_enum};

str_enum!(
    /// Whether a recorded call has its outcome yet (`ToolInvocationState`).
    ToolInvocationState { Started = "started", Finished = "finished" }
);

fn started() -> ToolInvocationState {
    ToolInvocationState::Started
}

/// One tool call of one run, as the outcome store keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolInvocationRecord {
    pub invocation_id: String,
    pub tenant_id: String,
    pub run_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub arguments_digest: String,
    #[serde(default, deserialize_with = "lax::int")]
    pub step: i64,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub repeat_safe: bool,
    #[serde(default = "started")]
    pub state: ToolInvocationState,
    #[serde(default)]
    pub outcome: Option<Map<String, Value>>,
}

impl ContractModel for ToolInvocationRecord {}

/// Base of the outcome-store domain errors (`ToolOutcomeStoreError`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct ToolOutcomeStoreError(pub String);
