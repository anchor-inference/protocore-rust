// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/reasoning_effort.py @ 5e0f073: what the
//! core tells a host's effort classifier. `IReasoningEffortClassifier` is a
//! port trait.

use crate::contracts::types::Message;

/// What the core tells a classifier about the turn it is about to run.
#[derive(Clone, Debug, PartialEq)]
pub struct EffortRequest {
    pub tenant_id: String,
    pub run_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub model: String,
    pub message: Option<Message>,
    pub base_effort: String,
}
