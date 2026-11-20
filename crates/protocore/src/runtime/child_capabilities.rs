// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/child_capabilities.py @ 0e80b0c.
//!
//! What a child run is allowed to do, computed from its parent and nothing
//! else: narrowing only. The catalogue and the permission gate both ask it,
//! so the two cannot disagree.

use std::collections::BTreeSet;

use crate::contracts::tool_roles::{ToolRole, ToolRoleMap, narrow_tool_capabilities};
use crate::contracts::types::SubagentDef;

/// A depth ceiling of `0` is unbounded (`_UNBOUNDED_DEPTH`).
pub const UNBOUNDED_DEPTH: i64 = 0;

/// `ParentCapabilities`: the child's ceiling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParentCapabilities {
    /// The tools the parent may use.
    pub tools: BTreeSet<String>,
    /// The parent's permission mode.
    pub permission_mode: String,
    /// The parent's depth in the run tree.
    pub depth: i64,
}

/// `ChildCapabilities`: a subset of its parent's, always.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChildCapabilities {
    /// The tools the child may use.
    pub tools: BTreeSet<String>,
    /// The child's permission mode.
    pub permission_mode: String,
    /// The child's depth in the run tree.
    pub depth: i64,
    /// Whether the child may start children of its own.
    pub may_spawn: bool,
}

impl Default for ChildCapabilities {
    fn default() -> Self {
        Self {
            tools: BTreeSet::new(),
            permission_mode: String::new(),
            depth: 0,
            may_spawn: true,
        }
    }
}

/// `stricter_permission_mode(parent, child, *, order)` (`:58`): the stricter
/// of two modes by the host's ladder (loosest first), the parent's when
/// either cannot be ranked.
pub fn stricter_permission_mode(parent: &str, child: &str, order: &[String]) -> String {
    if child.is_empty() || child == parent {
        return parent.to_owned();
    }
    if parent.is_empty() {
        return child.to_owned();
    }
    let rank = |mode: &str| order.iter().position(|m| m == mode);
    match (rank(parent), rank(child)) {
        // `max` keeps the first of equal keys; two different modes never
        // share a first index.
        (Some(p), Some(c)) => {
            if c > p {
                child.to_owned()
            } else {
                parent.to_owned()
            }
        }
        _ => parent.to_owned(),
    }
}

/// `narrow_child_capabilities(parent, definition, *, roles, max_depth,
/// permission_mode_order)` (`:83`).
pub fn narrow_child_capabilities(
    parent: &ParentCapabilities,
    definition: &SubagentDef,
    roles: &ToolRoleMap,
    max_depth: i64,
    permission_mode_order: &[String],
) -> ChildCapabilities {
    narrow_declared(
        parent,
        &definition.tool_whitelist,
        &definition.blocked_tools,
        &definition.permission_mode,
        roles,
        max_depth,
        permission_mode_order,
    )
}

/// [`narrow_child_capabilities`] over the three fields of the definition it
/// reads: the declared tools (none declared inherits the parent's), the
/// blocked ones, the mode.
pub fn narrow_declared(
    parent: &ParentCapabilities,
    tool_whitelist: &[String],
    blocked_tools: &[String],
    permission_mode: &str,
    roles: &ToolRoleMap,
    max_depth: i64,
    permission_mode_order: &[String],
) -> ChildCapabilities {
    let declared: BTreeSet<&String> = tool_whitelist.iter().collect();
    let mut tools: BTreeSet<String> = if declared.is_empty() {
        parent.tools.clone()
    } else {
        parent
            .tools
            .iter()
            .filter(|t| declared.contains(t))
            .cloned()
            .collect()
    };
    for blocked in blocked_tools {
        tools.remove(blocked);
    }
    let mut tools = narrow_tool_capabilities(tools, roles, &[ToolRole::NeverDelegated]);
    let depth = parent.depth + 1;
    let may_spawn = max_depth <= UNBOUNDED_DEPTH || depth < max_depth;
    if !may_spawn {
        for name in roles.names_with(&[ToolRole::DelegatesWork]) {
            tools.remove(&name);
        }
    }
    ChildCapabilities {
        tools,
        permission_mode: stricter_permission_mode(
            &parent.permission_mode,
            permission_mode,
            permission_mode_order,
        ),
        depth,
        may_spawn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes() -> Vec<String> {
        ["ask", "plan", "locked"].map(String::from).to_vec()
    }

    #[test]
    fn the_stricter_mode_wins_and_an_unranked_one_keeps_the_parents() {
        assert_eq!(stricter_permission_mode("ask", "", &modes()), "ask");
        assert_eq!(stricter_permission_mode("", "plan", &modes()), "plan");
        assert_eq!(
            stricter_permission_mode("ask", "locked", &modes()),
            "locked"
        );
        assert_eq!(
            stricter_permission_mode("locked", "ask", &modes()),
            "locked"
        );
        assert_eq!(stricter_permission_mode("ask", "yolo", &modes()), "ask");
        assert_eq!(stricter_permission_mode("ask", "plan", &[]), "ask");
    }

    #[test]
    fn a_child_gets_the_intersection_and_loses_delegation_at_the_ceiling() {
        let roles = ToolRoleMap::declare(
            [
                ("Agent".to_string(), vec![ToolRole::DelegatesWork]),
                ("Secret".to_string(), vec![ToolRole::NeverDelegated]),
            ],
            Vec::<(crate::contracts::tool_roles::ToolArgumentSlot, Vec<String>)>::new(),
        );
        let parent = ParentCapabilities {
            tools: ["Read", "Agent", "Secret", "Bash"].map(String::from).into(),
            permission_mode: "ask".into(),
            depth: 1,
        };
        let open = narrow_declared(&parent, &[], &["Bash".into()], "", &roles, 0, &modes());
        assert_eq!(open.tools, ["Agent", "Read"].map(String::from).into());
        assert!(open.may_spawn);
        let capped = narrow_declared(
            &parent,
            &["Read".into(), "Agent".into(), "Write".into()],
            &[],
            "locked",
            &roles,
            2,
            &modes(),
        );
        assert_eq!(capped.tools, ["Read"].map(String::from).into());
        assert_eq!((capped.depth, capped.may_spawn), (2, false));
        assert_eq!(capped.permission_mode, "locked");
    }
}
