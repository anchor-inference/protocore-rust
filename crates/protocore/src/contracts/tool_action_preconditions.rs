// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tool-action precondition spec types.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PREDICATE_KIND_ARGS_MATCH: &str = "args_match";
pub const PREDICATE_KIND_REF_OBSERVED: &str = "ref_observed";
pub const PREDICATE_KIND_DOC_OBSERVED: &str = "doc_observed";

pub const ALL_PREDICATE_KINDS: [&str; 3] = [
    PREDICATE_KIND_ARGS_MATCH,
    PREDICATE_KIND_REF_OBSERVED,
    PREDICATE_KIND_DOC_OBSERVED,
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ToolActionPreconditionPredicate {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub kind: String,
    #[serde(default)]
    pub args_match_patterns: Vec<String>,
    #[serde(default)]
    pub required_observed_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ToolActionPreconditionRule {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub tool_name: String,
    #[serde(default)]
    pub args_pattern: String,
    #[serde(default)]
    pub predicates: Vec<ToolActionPreconditionPredicate>,
    #[serde(default)]
    pub repair_message: String,
    #[serde(default)]
    pub mode_override: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ToolActionPreconditionSpec {
    #[serde(default)]
    pub rules: Vec<ToolActionPreconditionRule>,
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}

fn default_effective_mode() -> String {
    "off".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolActionPreconditionResult {
    pub allowed: bool,
    #[serde(default)]
    pub violations: Vec<String>,
    #[serde(default)]
    pub rule_name: String,
    #[serde(default = "default_effective_mode")]
    pub effective_mode: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predicate_kinds_are_three_neutral_strings() {
        assert_eq!(ALL_PREDICATE_KINDS.len(), 3);
        for kind in ALL_PREDICATE_KINDS {
            let lower = kind.to_ascii_lowercase();
            assert!(!lower.contains("pac"));
            assert!(!lower.contains("bitgn"));
        }
    }

    #[test]
    fn spec_round_trips() {
        let spec = ToolActionPreconditionSpec {
            rules: vec![ToolActionPreconditionRule {
                name: "checkout-evidence".into(),
                tool_name: "remote_exec".into(),
                args_pattern: r"^/bin/checkout(\s.*)?$".into(),
                predicates: vec![ToolActionPreconditionPredicate {
                    name: "docs-read".into(),
                    kind: PREDICATE_KIND_DOC_OBSERVED.into(),
                    required_observed_refs: vec!["/docs/security.md".into()],
                    ..Default::default()
                }],
                repair_message: "Read both policy docs first.".into(),
                ..Default::default()
            }],
            metadata: HashMap::from([("owner".into(), Value::String("team-a".into()))]),
        };
        let payload = serde_json::to_value(&spec).unwrap();
        let restored: ToolActionPreconditionSpec = serde_json::from_value(payload).unwrap();
        assert_eq!(restored, spec);
    }

    #[test]
    fn spec_rejects_unknown_field() {
        let raw = serde_json::json!({"rules": [], "extra_field": "drift"});
        assert!(serde_json::from_value::<ToolActionPreconditionSpec>(raw).is_err());
    }

    #[test]
    fn result_defaults_mode_off() {
        let raw = serde_json::json!({"allowed": true});
        let result: ToolActionPreconditionResult = serde_json::from_value(raw).unwrap();
        assert!(result.allowed);
        assert!(result.violations.is_empty());
        assert_eq!(result.rule_name, "");
        assert_eq!(result.effective_mode, "off");
    }
}
