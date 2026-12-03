// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/execution_profile.py @ 0e80b0c.
//!
//! Published execution profiles as a tool-visibility mask, not a second loop.

use std::collections::BTreeSet;

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_registry::ToolVisibilityPolicy;
use crate::contracts::tool_roles::{STATE_CHANGING_ROLES, ToolRoleMap};

/// The logger of the reference module (`get_logger(__name__)`).
pub const LOGGER: &str = "protocore.runtime.execution_profile";

/// The names in a comma-separated list, each stripped, empty ones dropped.
pub fn parse_csv_names(raw: &str) -> BTreeSet<String> {
    raw.split(',')
        .map(crate::runtime::stale_result_trim::py_strip)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The host's tools that change state - the ones a plan-only run loses.
///
/// Derived from the role map, because which name is a writing tool is the
/// host's fact, not the core's. An empty answer means the host declared no
/// state-changing tool: the profile then masks nothing, which is reported by
/// [`apply_execution_profile`] rather than passed off as a plan.
pub fn write_class(roles: &ToolRoleMap) -> BTreeSet<String> {
    roles.names_with(&STATE_CHANGING_ROLES)
}

/// Intersect an existing policy with the published plan allowlist.
///
/// `deep|direct` stay orthogonal: this function never touches run_mode. When
/// the flag is off, or the profile is not plan, the policy is unchanged.
pub fn apply_execution_profile(
    policy: &ToolVisibilityPolicy,
    profile: &str,
    rc: &LoopConstants,
    roles: &ToolRoleMap,
) -> ToolVisibilityPolicy {
    if !rc.execution_profile_plan_enabled || profile != "plan" {
        return policy.clone();
    }
    let allowed = parse_csv_names(&rc.execution_profile_plan_tools);
    let writing = write_class(roles);
    if writing.is_empty() {
        // The mask still intersects the allowlist, but nothing is being held
        // back BY ROLE - the run is called a plan while its host has named no
        // tool that could break one. Say so; a silent plan profile that admits
        // every write is the failure this mask exists to prevent.
        tracing::warn!(
            target: LOGGER,
            "execution profile {} is masking a surface whose role map declares \
             no state-changing tool; nothing is withheld by role",
            crate::prompts::str_repr(profile),
        );
    }
    let visible: BTreeSet<String> = if policy.visible.is_empty() {
        allowed.clone()
    } else {
        policy.visible.intersection(&allowed).cloned().collect()
    };
    let blocked: BTreeSet<String> = policy
        .blocked
        .union(&writing.difference(&allowed).cloned().collect())
        .cloned()
        .collect();
    // `set(pinned) & (visible | set(pinned) - writing)`: `-` binds first.
    let pinned_minus_writing: BTreeSet<String> =
        policy.pinned.difference(&writing).cloned().collect();
    let reachable: BTreeSet<String> = visible.union(&pinned_minus_writing).cloned().collect();
    let pinned = policy.pinned.intersection(&reachable).cloned().collect();
    let forced_pinned = policy
        .forced_pinned
        .iter()
        .filter(|name| allowed.contains(*name) || !writing.contains(*name))
        .cloned()
        .collect();
    ToolVisibilityPolicy {
        visible,
        blocked,
        run_disabled: policy.run_disabled.clone(),
        pinned,
        forced_pinned,
    }
}

/// Whether the plan profile withholds `name`.
pub fn plan_forbids(name: &str, profile: &str, rc: &LoopConstants) -> bool {
    if !rc.execution_profile_plan_enabled || profile != "plan" {
        return false;
    }
    let allowed = parse_csv_names(&rc.execution_profile_plan_tools);
    !allowed.contains(name)
}
