// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/turn_context.py @ 5e0f073: what a host
//! appends after the cache-stable prefix of each request.
//! `ITurnContextProvider` is a port trait.

/// The `LLMRequest.extra` key the volatile suffix messages travel under.
pub const VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY: &str = "volatile_suffix_messages";
/// The message metadata key marking the turn-context block.
pub const TURN_CONTEXT_METADATA_KEY: &str = "protocore.turn_context";

/// What the core tells a provider about the request it is building.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TurnContextRequest {
    /// The run's tenant.
    pub tenant_id: String,
    /// The run.
    pub run_id: String,
    /// The run's session.
    pub session_id: String,
    /// The turn this request belongs to (`QueryEngine.turn_id()`). A host that wants one context
    /// per turn rather than per request keys on it.
    pub turn_id: String,
    /// The model the request is addressed to: the live override when one is in force.
    pub model: String,
}
