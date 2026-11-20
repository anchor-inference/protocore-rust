// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/reasoning_effort.py @ 0e80b0c: what the
//! core tells a host's effort classifier. `IReasoningEffortClassifier` is a
//! port trait.

use crate::contracts::types::Message;

/// What the core tells a classifier about the turn it is about to run.
#[derive(Clone, Debug, PartialEq)]
pub struct EffortRequest {
    /// The run's tenant.
    pub tenant_id: String,
    /// The run.
    pub run_id: String,
    /// The run's session.
    pub session_id: String,
    /// The turn about to run.
    pub turn_id: String,
    /// The model the turn will ask: the live override when one is in force.
    pub model: String,
    /// The newest user message, the one the turn answers; `None` for a turn that continues
    /// without one.
    pub message: Option<Message>,
    /// The effort the turn would run at without a choice.
    pub base_effort: String,
}
