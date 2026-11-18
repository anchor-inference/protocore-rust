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
    ToolInvocationState {
        /// The call was dispatched and has not finished.
        Started = "started",
        /// The call finished; its outcome is recorded.
        Finished = "finished",
    }
);

fn started() -> ToolInvocationState {
    ToolInvocationState::Started
}

/// One tool call of one run, as the outcome store keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolInvocationRecord {
    /// The store's identity for the call.
    pub invocation_id: String,
    /// The run's tenant.
    pub tenant_id: String,
    /// The run that made the call.
    pub run_id: String,
    /// The provider's id for the call, used to find its `tool_use` again.
    pub tool_call_id: String,
    /// The tool called.
    pub tool_name: String,
    /// Digest of the tool name and arguments, so a record only ever answers the call it was written
    /// for and never a different call that happens to carry the same provider id.
    pub arguments_digest: String,
    /// The model step the call belongs to, for whoever reads the store.
    #[serde(default, deserialize_with = "lax::int")]
    pub step: i64,
    /// Whether repeating the call costs nothing but the repeat, as decided when the call was made.
    /// Carried so a reader on another process does not have to re-derive it from settings that may
    /// have changed.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub repeat_safe: bool,
    /// Whether the call is dispatched, finished or abandoned.
    #[serde(default = "started")]
    pub state: ToolInvocationState,
    /// The transcript's result block for the call, as JSON, once it finished.
    #[serde(default)]
    pub outcome: Option<Map<String, Value>>,
}

impl ContractModel for ToolInvocationRecord {}

/// Base of the outcome-store domain errors (`ToolOutcomeStoreError`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct ToolOutcomeStoreError(pub String);
