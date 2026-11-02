// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IToolRegistry trait and visibility policy.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::contracts::types::ToolDefinition;

pub const TOOL_VISIBILITY_POLICY_METADATA_KEY: &str = "tool_visibility_policy";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolVisibilityPolicy {
    #[serde(default)]
    pub visible: HashSet<String>,
    #[serde(default)]
    pub blocked: HashSet<String>,
    #[serde(default)]
    pub pinned: HashSet<String>,
    #[serde(default)]
    pub forced_pinned: HashSet<String>,
}

pub fn policy_admits(policy: Option<&ToolVisibilityPolicy>, name: &str) -> bool {
    let Some(policy) = policy else {
        return true;
    };
    if policy.blocked.contains(name) {
        return false;
    }
    if !policy.visible.is_empty() {
        return policy.visible.contains(name)
            || policy.pinned.contains(name)
            || policy.forced_pinned.contains(name);
    }
    true
}

pub trait IToolRegistry: Send + Sync {
    fn register_definition(&mut self, def: ToolDefinition);
    fn unregister(&mut self, name: &str);
    fn get(&self, name: &str) -> Option<ToolDefinition>;
    fn list_all(&self) -> Vec<ToolDefinition>;
    fn list_for_tenant(
        &self,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
    ) -> Vec<ToolDefinition>;
    fn filter_by_whitelist(&self, names: &[String]) -> Vec<ToolDefinition>;
    fn search(
        &self,
        query: &str,
        top_k: i64,
        tenant_id: &str,
        whitelist: Option<&[String]>,
        policy: Option<&ToolVisibilityPolicy>,
    ) -> Vec<ToolDefinition>;
    fn compute_effective_surface(
        &self,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
        query: &str,
        top_k: Option<i64>,
    ) -> Vec<ToolDefinition>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_none_admits() {
        assert!(policy_admits(None, "Read"));
    }

    #[test]
    fn blocked_denies() {
        let p = ToolVisibilityPolicy {
            blocked: HashSet::from(["Bash".into()]),
            ..Default::default()
        };
        assert!(!policy_admits(Some(&p), "Bash"));
        assert!(policy_admits(Some(&p), "Read"));
    }

    #[test]
    fn policy_round_trip_keeps_every_field() {
        let policy = ToolVisibilityPolicy {
            visible: HashSet::from(["Read".to_string()]),
            blocked: HashSet::from(["Bash".to_string()]),
            pinned: HashSet::from(["Grep".to_string()]),
            forced_pinned: HashSet::from(["Agent".to_string()]),
        };
        let dump = serde_json::to_value(&policy).unwrap();
        assert_eq!(dump["visible"], serde_json::json!(["Read"]));
        assert_eq!(dump["blocked"], serde_json::json!(["Bash"]));
        assert_eq!(dump["pinned"], serde_json::json!(["Grep"]));
        assert_eq!(dump["forced_pinned"], serde_json::json!(["Agent"]));
        let rebuilt: ToolVisibilityPolicy = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, policy);
    }

    #[test]
    fn policy_defaults_to_empty_sets() {
        let policy: ToolVisibilityPolicy = serde_json::from_str("{}").unwrap();
        assert_eq!(policy, ToolVisibilityPolicy::default());
        assert!(policy.visible.is_empty());
    }

    #[test]
    fn visible_whitelist_unions_pins() {
        let p = ToolVisibilityPolicy {
            visible: HashSet::from(["Read".into()]),
            pinned: HashSet::from(["Grep".into()]),
            forced_pinned: HashSet::from(["Agent".into()]),
            ..Default::default()
        };
        assert!(policy_admits(Some(&p), "Read"));
        assert!(policy_admits(Some(&p), "Grep"));
        assert!(policy_admits(Some(&p), "Agent"));
        assert!(!policy_admits(Some(&p), "Write"));
    }
}
