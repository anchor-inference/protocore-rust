// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The wind-down causes of `protocore/runtime/soft_stop.py @ 0e80b0c` that the
//! turn policies name.
//!
//! The module itself belongs to the dispatch area; these are the string
//! constants of its `CAUSE_*` and `STOP_REASON`, the whole of what a policy
//! reads from it. The values are the pin's; when the module lands, this file
//! becomes a re-export of it.

/// The cumulative tool-call budget was reached.
pub const CAUSE_TOOL_CALL_BUDGET: &str = "tool_call_budget";
/// The cap on assistant messages in one turn was reached.
pub const CAUSE_MAX_TURNS: &str = "max_turns";
/// The cumulative output-token budget was exceeded.
pub const CAUSE_OUTPUT_TOKEN_BUDGET: &str = "output_token_budget";
/// The wall-clock deadline was reached.
pub const CAUSE_DEADLINE: &str = "deadline";
/// The provider failed.
pub const CAUSE_PROVIDER_ERROR: &str = "provider_error";
/// The model produced nothing the run could use.
pub const CAUSE_MODEL_NO_PROGRESS: &str = "model_no_progress";

/// `message_stop.stop_reason` for a run the wind-down closed.
pub const STOP_REASON: &str = "soft_stop";
