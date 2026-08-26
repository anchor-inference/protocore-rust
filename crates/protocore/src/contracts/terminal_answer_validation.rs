// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal-answer validation spec types.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const RULE_KIND_NO_DIRECTORY_REFS: &str = "no_directory_refs";
pub const RULE_KIND_NO_PSEUDO_REFS: &str = "no_pseudo_refs";
pub const RULE_KIND_REQUIRE_OBSERVED_ONLY: &str = "require_observed_only";
pub const RULE_KIND_OUTCOME_BLOCKED_REFS: &str = "outcome_blocked_refs";
pub const RULE_KIND_OUTCOME_REQUIRED_REFS: &str = "outcome_required_refs";
pub const RULE_KIND_OUTCOME_ALLOWED_OUTCOMES: &str = "outcome_allowed_outcomes";

pub fn all_rule_kinds() -> HashSet<&'static str> {
    HashSet::from([
        RULE_KIND_NO_DIRECTORY_REFS,
        RULE_KIND_NO_PSEUDO_REFS,
        RULE_KIND_REQUIRE_OBSERVED_ONLY,
        RULE_KIND_OUTCOME_BLOCKED_REFS,
        RULE_KIND_OUTCOME_REQUIRED_REFS,
        RULE_KIND_OUTCOME_ALLOWED_OUTCOMES,
    ])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TerminalAnswerRefRule {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub kind: String,
    #[serde(default)]
    pub applies_to_outcomes: Vec<String>,
    #[serde(default)]
    pub blocked_prefixes: Vec<String>,
    #[serde(default)]
    pub required_prefixes: Vec<String>,
    #[serde(default)]
    pub blocked_substrings: Vec<String>,
    #[serde(default)]
    pub allowed_outcomes: Vec<String>,
}

impl TerminalAnswerRefRule {
    pub fn applies_to(&self, outcome: &str) -> bool {
        self.applies_to_outcomes.is_empty() || self.applies_to_outcomes.iter().any(|o| o == outcome)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TerminalAnswerValidationSpec {
    #[serde(default)]
    pub rules: Vec<TerminalAnswerRefRule>,
    #[serde(default)]
    pub applies_to_outcomes: Vec<String>,
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalAnswerValidationResult {
    pub valid: bool,
    #[serde(default)]
    pub violations: Vec<String>,
}
