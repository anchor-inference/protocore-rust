// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Verification contract types (shape only for this unit).
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationState { Idle, Collecting, Checking, Passed, Failed, Skipped }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EvidenceRecord { #[serde(default)] pub id: String }
#[derive(Debug, thiserror::Error)]
pub enum InvalidVerificationTransitionError { #[error("{0}")] Message(String) }
pub fn is_terminal_verification_state(state: VerificationState) -> bool {
    matches!(state, VerificationState::Passed | VerificationState::Failed | VerificationState::Skipped)
}
