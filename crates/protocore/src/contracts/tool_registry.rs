// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/tool_registry.py @ 0e80b0c: the tool
//! visibility policy and tool groups. `IToolRegistry` is a port trait.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::contracts::types::{ContractModel, lax, str_enum};

/// `ToolContext.metadata` key under which the dispatcher stamps the live per-run
/// :class:`ToolVisibilityPolicy` so policy-aware tools (ToolSearch) can honour the same
/// visible/blocked contract the dispatch gate enforces, and so a blocked tool's schema never leaks
/// through a search. The value is the policy MODEL instance — a live object, never a serialised
/// copy. Namespaced and assigned on every dispatch: under a bare name set only when absent, a host
/// key of the same spelling, or a stale policy carried in the bag, won over the one the gate was
/// about to enforce.
pub const TOOL_VISIBILITY_POLICY_METADATA_KEY: &str = "protocore.tool_visibility_policy";
/// `ToolContext.metadata` key under which the dispatcher stamps a child run's declared tool set,
/// as a frozenset, beside the policy. The gate refuses a name outside it, so a search must neither
/// load nor report one. Absent when the run declared none.
pub const TOOL_ALLOWLIST_METADATA_KEY: &str = "protocore.tool_allowlist";
/// `ToolResult.metadata` key under which a discovery tool (role `discovers_tools`) lists the
/// tool names it loaded. The loop reads it from discovery tools only and keeps only names the live
/// policy admits, so a tool cannot widen the surface by writing this key into its result.
pub const TOOLS_LOADED_METADATA_KEY: &str = "protocore.tools_loaded";
/// `ToolContext.metadata` key under which the loop stamps the names of the tools the current
/// request advertised, as a frozenset. A tool the model called from outside that list was called
/// blind — its schema never shown — and `ToolSearch` must not report a tool the model can already
/// see as newly loaded: a model told "Loaded: WebSearch" of a tool it had all along reads it as
/// having loaded something else it asked for, such as a skill. Absent when the tool runs outside a
/// loop, which then reads as "nothing is known to be advertised".
pub const ADVERTISED_TOOLS_METADATA_KEY: &str = "protocore.advertised_tools";
/// `ToolContext.metadata` key under which the loop stamps, beside
/// :data:`ADVERTISED_TOOLS_METADATA_KEY`, the names loaded since the current request was built — by
/// an earlier call of the same model message — as a frozenset. They are not in the list the model
/// sees yet, but the next request carries them, so a discovery tool that loads a group whole must
/// judge whether it fits beside them too: judged against the advertised names alone, two groups
/// loaded in one message that each fit on their own went over the limit together, and one of them
/// was cut from the next request after the model had been told it was loaded. Absent outside a
/// loop.
pub const TOOLS_LOADED_THIS_STEP_METADATA_KEY: &str = "protocore.tools_loaded_this_step";
/// `ToolContext.metadata` key under which the loop stamps the names of the tool groups whose
/// rules (:attr:`ToolGroup.instructions`) the run has already been given, as a frozenset. A
/// discovery tool gives a group's rules with the first tools of it that it loads, and gives them
/// once: repeated on every load they are only tokens. Absent outside a loop, which reads as "none
/// given yet".
pub const TOOL_GROUP_RULES_GIVEN_METADATA_KEY: &str = "protocore.tool_group_rules_given";
/// `ToolContext.metadata` key under which the loop stamps the run's rules mark, a string. Genuine
/// group rules carry it in their heading, and the catalogue in the system prompt names it, so rules
/// imitated by a web page or a file (which cannot know it) read as the content they are. A
/// discovery tool writes it into the heading of the rules it gives. Stamped for a discovery tool
/// only, so no other tool can forward or log it; absent outside a loop, where rules go out
/// unmarked.
pub const TOOL_GROUP_RULES_MARK_METADATA_KEY: &str = "protocore.tool_group_rules_mark";
/// `ToolResult.metadata` key under which a discovery tool names the groups it loaded whole
/// (`ToolSearch(group=...)`). The loop keeps the tools of such a group as one entry under the
/// loaded-tool cap, so it is never left holding half a group the model asked for as a unit.
pub const TOOL_GROUPS_LOADED_METADATA_KEY: &str = "protocore.tool_groups_loaded";
/// `ToolResult.metadata` key under which a discovery tool names the groups whose rules its result
/// carries. The loop counts those rules as given and does not hold back a later call of the group's
/// tools to give them again.
pub const TOOL_GROUP_RULES_METADATA_KEY: &str = "protocore.tool_group_rules";
/// The longest a group's rules may run, in characters.
pub const TOOL_GROUP_INSTRUCTIONS_MAX_CHARS: usize = 8000;

str_enum!(
    /// When a group's tools are advertised (`ToolGroupLoad`).
    ToolGroupLoad {
        /// The group's tools are advertised from the start.
        Eager = "eager",
        /// The group loads when retrieval finds one of its tools.
        Auto = "auto",
        /// The group loads only when the model asks for it.
        Lazy = "lazy",
    }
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
    /// Tools the run itself stopped offering after repeated failures: each
    /// maps to the length of the failure streak that tripped the
    /// repeated-error breaker for it, or `None` when that length was not
    /// recorded. Every key is also in `blocked` (a key outside it is refused
    /// when the policy is built; the check runs at construction only). It
    /// only says why, so the refusal the model reads names the real cause; a
    /// tool the operator blocked as well stays out of it.
    #[serde(default, deserialize_with = "lax::opt_int_map")]
    pub run_disabled: BTreeMap<String, Option<i64>>,
    /// Always in the surface, even with clipping.
    #[serde(default)]
    pub pinned: BTreeSet<String>,
    /// The core's surface floor, beyond the retrieval clip.
    #[serde(default)]
    pub forced_pinned: BTreeSet<String>,
}

impl ContractModel for ToolVisibilityPolicy {
    /// `_run_disabled_is_blocked`: a tool the run disabled is one the policy
    /// blocks.
    fn validate(&self) -> Result<(), String> {
        let stray: Vec<&str> = self
            .run_disabled
            .keys()
            .filter(|name| !self.blocked.contains(*name))
            .map(String::as_str)
            .collect();
        if stray.is_empty() {
            return Ok(());
        }
        Err(format!(
            "Value error, run_disabled names tools that are not blocked: {}",
            stray.join(", ")
        ))
    }
}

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
    /// The group's name.
    pub name: String,
    /// One line the system prompt shows for the group when it is held back.
    #[serde(default)]
    pub description: String,
    /// The group's membership is not the host's own code — an MCP server's tools.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub dynamic: bool,
    /// Tools whose name starts with this join the group; empty joins none this way.
    #[serde(default)]
    pub prefix: String,
    /// When the group is advertised; see `ToolGroupLoad`.
    #[serde(default = "auto_load")]
    pub load: ToolGroupLoad,
    /// Rules for using the group's tools, given once, when they are first loaded.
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
