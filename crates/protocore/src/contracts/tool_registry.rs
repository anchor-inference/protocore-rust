// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/tool_registry.py @ 5e0f073: the tool
//! visibility policy and tool groups. `IToolRegistry` is a port trait.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::contracts::types::{ContractModel, lax, str_enum};

pub const TOOL_VISIBILITY_POLICY_METADATA_KEY: &str = "protocore.tool_visibility_policy";
pub const TOOL_ALLOWLIST_METADATA_KEY: &str = "protocore.tool_allowlist";
pub const TOOLS_LOADED_METADATA_KEY: &str = "protocore.tools_loaded";
pub const ADVERTISED_TOOLS_METADATA_KEY: &str = "protocore.advertised_tools";
pub const TOOLS_LOADED_THIS_STEP_METADATA_KEY: &str = "protocore.tools_loaded_this_step";
pub const TOOL_GROUP_RULES_GIVEN_METADATA_KEY: &str = "protocore.tool_group_rules_given";
pub const TOOL_GROUP_RULES_MARK_METADATA_KEY: &str = "protocore.tool_group_rules_mark";
pub const TOOL_GROUPS_LOADED_METADATA_KEY: &str = "protocore.tool_groups_loaded";
pub const TOOL_GROUP_RULES_METADATA_KEY: &str = "protocore.tool_group_rules";
/// The longest a group's rules may run, in characters.
pub const TOOL_GROUP_INSTRUCTIONS_MAX_CHARS: usize = 8000;

str_enum!(
    /// When a group's tools are advertised (`ToolGroupLoad`).
    ToolGroupLoad { Eager = "eager", Auto = "auto", Lazy = "lazy" }
);

/// The load values, in the reference's order (`TOOL_GROUP_LOADS`).
pub const TOOL_GROUP_LOADS: [&str; 3] = ["eager", "auto", "lazy"];

/// Per-tenant tool-visibility policy. The reference's sets are kept sorted
/// here; a set has no order to keep.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolVisibilityPolicy {
    /// Allowlist; empty means every tool is visible.
    #[serde(default)]
    pub visible: BTreeSet<String>,
    /// Explicit deny list; overrides `visible`.
    #[serde(default)]
    pub blocked: BTreeSet<String>,
    /// Always in the surface, even with clipping.
    #[serde(default)]
    pub pinned: BTreeSet<String>,
    /// The core's surface floor, beyond the retrieval clip.
    #[serde(default)]
    pub forced_pinned: BTreeSet<String>,
}

impl ContractModel for ToolVisibilityPolicy {}

/// Whether `name` may be dispatched under `policy` (`policy_admits`).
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

fn auto_load() -> ToolGroupLoad {
    ToolGroupLoad::Auto
}

/// A named set of tools advertised, or held back, as one unit.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolGroup {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub dynamic: bool,
    #[serde(default)]
    pub prefix: String,
    #[serde(default = "auto_load")]
    pub load: ToolGroupLoad,
    #[serde(default)]
    pub instructions: String,
}

impl ContractModel for ToolGroup {}

/// The group a `declare_group` call describes, checked (`make_tool_group`).
pub fn make_tool_group(
    name: &str,
    description: &str,
    dynamic: bool,
    prefix: Option<&str>,
    load: &str,
    instructions: &str,
) -> Result<ToolGroup, String> {
    if name.is_empty() {
        return Err("a tool group needs a name".into());
    }
    let Ok(load) = load.parse::<ToolGroupLoad>() else {
        return Err(format!(
            "tool group '{name}': load must be one of ('eager', 'auto', 'lazy'), got '{load}'"
        ));
    };
    let rules = instructions.trim();
    let length = rules.chars().count();
    if length > TOOL_GROUP_INSTRUCTIONS_MAX_CHARS {
        return Err(format!(
            "tool group '{name}': instructions run to {length} characters, over the \
             {TOOL_GROUP_INSTRUCTIONS_MAX_CHARS} allowed"
        ));
    }
    Ok(ToolGroup {
        name: name.to_owned(),
        description: description.to_owned(),
        dynamic,
        prefix: prefix.unwrap_or("").to_owned(),
        load,
        instructions: rules.to_owned(),
    })
}

/// The block a group's rules are given in.
pub fn group_rules_text(group: &str, instructions: &str, mark: &str) -> String {
    let heading = if mark.is_empty() {
        format!("Rules for the {group} tools:")
    } else {
        format!("Rules for the {group} tools [{mark}]:")
    };
    format!("{heading}\n{}", instructions.trim())
}

/// The group `tool_name` belongs to (`tool_group_of`): its own declared
/// group, else the group with the longest prefix it starts with, else `""`.
pub fn tool_group_of(
    tool_name: &str,
    explicit_group: Option<&str>,
    groups: &[ToolGroup],
) -> String {
    if let Some(explicit) = explicit_group.filter(|group| !group.is_empty()) {
        return explicit.to_owned();
    }
    let mut best = "";
    let mut best_length = 0;
    for group in groups {
        let length = group.prefix.chars().count();
        if length > 0 && tool_name.starts_with(&group.prefix) && length > best_length {
            best = &group.name;
            best_length = length;
        }
    }
    best.to_owned()
}
