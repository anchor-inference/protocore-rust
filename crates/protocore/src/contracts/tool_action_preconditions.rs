// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tool-action precondition spec types.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PREDICATE_KIND_ARGS_MATCH: &str = "args_match";
pub const PREDICATE_KIND_REF_OBSERVED: &str = "ref_observed";
pub const PREDICATE_KIND_DOC_OBSERVED: &str = "doc_observed";

pub fn all_predicate_kinds() -> HashSet<&'static str> {
    HashSet::from([
        PREDICATE_KIND_ARGS_MATCH,
        PREDICATE_KIND_REF_OBSERVED,
        PREDICATE_KIND_DOC_OBSERVED,
    ])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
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
pub struct ToolActionPreconditionSpec {
    #[serde(default)]
    pub rules: Vec<ToolActionPreconditionRule>,
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolActionPreconditionResult {
    #[serde(default)]
    pub passed: bool,
    #[serde(default)]
    pub violations: Vec<String>,
    #[serde(default)]
    pub rule_name: Option<String>,
}
