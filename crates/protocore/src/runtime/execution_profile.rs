// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Published execution profiles as a tool-visibility mask, not a second loop.

use std::collections::HashSet;

use crate::contracts::runtime_constants::RuntimeConstants;
use crate::contracts::tool_registry::ToolVisibilityPolicy;

/// The tools a plan profile withdraws unless it names them explicitly.
pub const WRITE_CLASS: [&str; 6] = [
    "Write",
    "Edit",
    "Bash",
    "AppendFile",
    "TodoWrite",
    "FinalizeFile",
];

fn write_class() -> HashSet<String> {
    WRITE_CLASS.iter().map(|s| s.to_string()).collect()
}

/// Split a comma-separated list into the names it carries.
pub fn parse_csv_names(raw: &str) -> HashSet<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// Intersect an existing policy with the published plan allowlist.
///
/// `deep` and `direct` stay orthogonal: this never touches the run mode. When
/// the flag is off, or the profile is not `plan`, the policy is unchanged.
pub fn apply_execution_profile(
    policy: &ToolVisibilityPolicy,
    profile: &str,
    rc: &RuntimeConstants,
) -> ToolVisibilityPolicy {
    if !rc.execution_profile_plan_enabled || profile != "plan" {
        return policy.clone();
    }
    let allowed = parse_csv_names(&rc.execution_profile_plan_tools);
    let writes = write_class();
    let visible: HashSet<String> = if policy.visible.is_empty() {
        allowed.clone()
    } else {
        policy.visible.intersection(&allowed).cloned().collect()
    };
    let blocked: HashSet<String> = policy
        .blocked
        .union(&writes.difference(&allowed).cloned().collect())
        .cloned()
        .collect();
    // The reference keeps a pin that survives the mask, plus any pin that is
    // not a write in the first place.
    let pinned_non_write: HashSet<String> = policy.pinned.difference(&writes).cloned().collect();
    let keep: HashSet<String> = visible.union(&pinned_non_write).cloned().collect();
    let pinned: HashSet<String> = policy.pinned.intersection(&keep).cloned().collect();
    let forced_pinned: HashSet<String> = policy
        .forced_pinned
        .iter()
        .filter(|name| allowed.contains(*name) || !writes.contains(*name))
        .cloned()
        .collect();
    ToolVisibilityPolicy {
        visible,
        blocked,
        pinned,
        forced_pinned,
    }
}

/// Whether a plan profile refuses this tool outright.
pub fn plan_forbids(name: &str, profile: &str, rc: &RuntimeConstants) -> bool {
    if !rc.execution_profile_plan_enabled || profile != "plan" {
        return false;
    }
    !parse_csv_names(&rc.execution_profile_plan_tools).contains(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_disabled_flag_leaves_the_policy_alone() {
        let mut rc = RuntimeConstants::default();
        rc.execution_profile_plan_enabled = false;
        let policy = ToolVisibilityPolicy {
            visible: names(&["Read", "Write"]),
            ..Default::default()
        };
        assert_eq!(apply_execution_profile(&policy, "plan", &rc), policy);
        assert!(!plan_forbids("Write", "plan", &rc));
    }

    #[test]
    fn a_plan_profile_intersects_and_blocks_the_write_class() {
        let mut rc = RuntimeConstants::default();
        rc.execution_profile_plan_enabled = true;
        rc.execution_profile_plan_tools = "Read, Grep".into();
        let policy = ToolVisibilityPolicy {
            visible: names(&["Read", "Write", "Grep"]),
            pinned: names(&["Read", "Bash"]),
            forced_pinned: names(&["Read", "Edit"]),
            ..Default::default()
        };
        let masked = apply_execution_profile(&policy, "plan", &rc);
        assert_eq!(masked.visible, names(&["Read", "Grep"]));
        assert!(masked.blocked.contains("Write"));
        assert!(masked.blocked.contains("Edit"));
        assert_eq!(masked.pinned, names(&["Read"]));
        assert_eq!(masked.forced_pinned, names(&["Read"]));
        assert!(plan_forbids("Write", "plan", &rc));
        assert!(!plan_forbids("Read", "plan", &rc));
    }

    #[test]
    fn an_empty_visible_set_takes_the_whole_allowlist() {
        let mut rc = RuntimeConstants::default();
        rc.execution_profile_plan_enabled = true;
        rc.execution_profile_plan_tools = "Read".into();
        let masked = apply_execution_profile(&ToolVisibilityPolicy::default(), "plan", &rc);
        assert_eq!(masked.visible, names(&["Read"]));
    }
}
