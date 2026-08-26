// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal-answer validation spec types.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const RULE_KIND_NO_DIRECTORY_REFS: &str = "no_directory_refs";
pub const RULE_KIND_NO_PSEUDO_REFS: &str = "no_pseudo_refs";
pub const RULE_KIND_REQUIRE_OBSERVED_ONLY: &str = "require_observed_only";
pub const RULE_KIND_OUTCOME_BLOCKED_REFS: &str = "outcome_blocked_refs";
pub const RULE_KIND_OUTCOME_REQUIRED_REFS: &str = "outcome_required_refs";
pub const RULE_KIND_OUTCOME_ALLOWED_OUTCOMES: &str = "outcome_allowed_outcomes";

pub const ALL_RULE_KINDS: [&str; 6] = [
    RULE_KIND_NO_DIRECTORY_REFS,
    RULE_KIND_NO_PSEUDO_REFS,
    RULE_KIND_REQUIRE_OBSERVED_ONLY,
    RULE_KIND_OUTCOME_BLOCKED_REFS,
    RULE_KIND_OUTCOME_REQUIRED_REFS,
    RULE_KIND_OUTCOME_ALLOWED_OUTCOMES,
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct TerminalAnswerValidationSpec {
    #[serde(default)]
    pub rules: Vec<TerminalAnswerRefRule>,
    #[serde(default)]
    pub applies_to_outcomes: Vec<String>,
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalAnswerValidationResult {
    pub valid: bool,
    #[serde(default)]
    pub violations: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_rule_kinds_are_six_neutral_strings() {
        assert_eq!(ALL_RULE_KINDS.len(), 6);
        for kind in ALL_RULE_KINDS {
            let lower = kind.to_ascii_lowercase();
            assert!(!lower.contains("pac"));
            assert!(!lower.contains("ecom"));
        }
    }

    #[test]
    fn applies_to_empty_filter_matches_any() {
        let rule = TerminalAnswerRefRule {
            name: "r1".into(),
            kind: RULE_KIND_NO_DIRECTORY_REFS.into(),
            ..Default::default()
        };
        assert!(rule.applies_to("OUTCOME_OK"));
        assert!(rule.applies_to("OUTCOME_UNRELATED"));
    }

    #[test]
    fn applies_to_non_empty_filter_is_membership() {
        let rule = TerminalAnswerRefRule {
            name: "r1".into(),
            kind: RULE_KIND_OUTCOME_BLOCKED_REFS.into(),
            applies_to_outcomes: vec!["OUTCOME_DENIED_SECURITY".into()],
            blocked_prefixes: vec!["/checkout/baskets/".into()],
            ..Default::default()
        };
        assert!(rule.applies_to("OUTCOME_DENIED_SECURITY"));
        assert!(!rule.applies_to("OUTCOME_OK"));
    }

    #[test]
    fn spec_round_trips_json() {
        let spec = TerminalAnswerValidationSpec {
            rules: vec![TerminalAnswerRefRule {
                name: "block-dirs".into(),
                kind: RULE_KIND_NO_DIRECTORY_REFS.into(),
                ..Default::default()
            }],
            applies_to_outcomes: vec!["OUTCOME_OK".into()],
            metadata: HashMap::from([("tenant".into(), Value::String("t".into()))]),
        };
        let blob = serde_json::to_string(&spec).unwrap();
        let restored: TerminalAnswerValidationSpec = serde_json::from_str(&blob).unwrap();
        assert_eq!(restored, spec);
    }

    #[test]
    fn rule_rejects_unknown_field() {
        let raw = serde_json::json!({
            "name": "x",
            "kind": RULE_KIND_NO_DIRECTORY_REFS,
            "unknown_field": "oops",
        });
        assert!(serde_json::from_value::<TerminalAnswerRefRule>(raw).is_err());
    }
}
