// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/outcome.py @ 0e80b0c: how a run ended,
//! and why, as the terminal event states it.

use serde::{Deserialize, Serialize};

use crate::contracts::llm::ProviderFailure;
use crate::contracts::types::{ContractModel, str_enum};

/// The terminal payload field naming the outcome.
pub const RUN_OUTCOME_FIELD: &str = "outcome";
/// The terminal payload field naming the cause.
pub const RUN_CAUSE_FIELD: &str = "cause";
/// The terminal payload field listing queued input the run never took.
pub const LEFTOVER_QUEUED_FIELD: &str = "leftover_queued";
/// The terminal payload field saying when a host may re-drive the run.
pub const RECOVERABLE_AFTER_FIELD: &str = "recoverable_after";

str_enum!(
    /// Whether the run did what it was asked, in one word.
    RunOutcome {
        /// The run finished on its own terms.
        Completed = "completed",
        /// The run did not get its job done: the provider failed it, the model made no progress, or
        /// the process crashed. A run wound down for either of the first two reasons is `failed`
        /// even when its closing turn wrote prose, because that prose is a report on why the work
        /// stopped, not the work.
        Failed = "failed",
        /// The run was cancelled.
        Stopped = "stopped",
        /// The run reached a bound it was given (turns, tool calls, output tokens, wall clock) and
        /// closed on the evidence it had.
        WoundDown = "wound_down",
    }
);

/// Why a run did not simply complete.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCause {
    /// What kind of cause it is (`provider_error`, `max_turns`, ...).
    pub kind: String,
    /// What the cause said in its own words, typically the provider's error text.
    #[serde(default)]
    pub detail: String,
    /// The provider's verdict, for a cause that is a provider failure.
    #[serde(default)]
    pub failure: Option<ProviderFailure>,
}

impl RunCause {
    /// A cause of `kind` without a provider verdict.
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            detail: String::new(),
            failure: None,
        }
    }
}

impl ContractModel for RunCause {
    fn validate(&self) -> Result<(), String> {
        match &self.failure {
            Some(failure) => failure.validate(),
            None => Ok(()),
        }
    }
}
