// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/tool_roles.py @ 0e80b0c.
//!
//! What a tool does, stated by the host that registered it. The runtime asks
//! a [`ToolRoleMap`] which names carry which [`ToolRole`] instead of comparing
//! tool names against strings of its own, and reads raw tool arguments under
//! the spellings the map gives for each [`ToolArgumentSlot`]. A role the map
//! does not mention is a capability this installation does not have.

use std::collections::BTreeSet;

use indexmap::IndexMap;

/// One capability a registered tool has (`ToolRole`, a `StrEnum`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum ToolRole {
    /// Returns the content of one file named by its path argument.
    ReadsPath,
    /// Creates or overwrites a whole file with the body it is given.
    WritesPath,
    /// Adds to the end of an existing file without rewriting it.
    AppendsPath,
    /// Replaces part of a file in place; carries no whole-file body.
    EditsPath,
    /// Seals an artifact that was written in pieces.
    FinalizesPath,
    /// Answers a question about the workspace without returning a whole file.
    SearchesWorkspace,
    /// Executes a command line.
    RunsShell,
    /// Reaches a network host named in its arguments.
    FetchesUrl,
    /// Starts a child run.
    DelegatesWork,
    /// Writes the run's own plan or task list, not the workspace.
    RecordsPlan,
    /// Widens the run's own tool surface.
    DiscoversTools,
    /// Suspends the run until a person answers.
    AsksUser,
    /// Never offered to a child run, whatever else the child is allowed.
    NeverDelegated,
}

impl ToolRole {
    /// Every role, in the order the reference declares them.
    pub const ALL: [ToolRole; 13] = [
        ToolRole::ReadsPath,
        ToolRole::WritesPath,
        ToolRole::AppendsPath,
        ToolRole::EditsPath,
        ToolRole::FinalizesPath,
        ToolRole::SearchesWorkspace,
        ToolRole::RunsShell,
        ToolRole::FetchesUrl,
        ToolRole::DelegatesWork,
        ToolRole::RecordsPlan,
        ToolRole::DiscoversTools,
        ToolRole::AsksUser,
        ToolRole::NeverDelegated,
    ];

    /// The member's value, as the reference spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            ToolRole::ReadsPath => "reads_path",
            ToolRole::WritesPath => "writes_path",
            ToolRole::AppendsPath => "appends_path",
            ToolRole::EditsPath => "edits_path",
            ToolRole::FinalizesPath => "finalizes_path",
            ToolRole::SearchesWorkspace => "searches_workspace",
            ToolRole::RunsShell => "runs_shell",
            ToolRole::FetchesUrl => "fetches_url",
            ToolRole::DelegatesWork => "delegates_work",
            ToolRole::RecordsPlan => "records_plan",
            ToolRole::DiscoversTools => "discovers_tools",
            ToolRole::AsksUser => "asks_user",
            ToolRole::NeverDelegated => "never_delegated",
        }
    }

    /// The member whose value is `value`.
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.as_str() == value)
    }
}

/// A value the runtime reads out of raw tool arguments (`ToolArgumentSlot`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum ToolArgumentSlot {
    /// A file path the call reads or writes.
    Path,
    /// The content the call writes.
    Content,
    /// A shell command the call runs.
    ShellCommand,
    /// A URL the call fetches.
    Url,
    /// The final answer a terminal tool carries.
    Answer,
}

impl ToolArgumentSlot {
    /// Every slot, in declaration order.
    pub const ALL: [ToolArgumentSlot; 5] = [
        ToolArgumentSlot::Path,
        ToolArgumentSlot::Content,
        ToolArgumentSlot::ShellCommand,
        ToolArgumentSlot::Url,
        ToolArgumentSlot::Answer,
    ];

    /// The slot's name as the host spells it (`path`, `content`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            ToolArgumentSlot::Path => "path",
            ToolArgumentSlot::Content => "content",
            ToolArgumentSlot::ShellCommand => "shell_command",
            ToolArgumentSlot::Url => "url",
            ToolArgumentSlot::Answer => "answer",
        }
    }

    /// The slot named `value`, if it is one.
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.as_str() == value)
    }
}

/// Roles whose calls change the workspace. A run held to a read-only profile
/// must not reach a tool carrying any of them.
pub const WORKSPACE_MUTATION_ROLES: [ToolRole; 4] = [
    ToolRole::WritesPath,
    ToolRole::AppendsPath,
    ToolRole::EditsPath,
    ToolRole::FinalizesPath,
];

/// Roles whose calls produce bytes at a path.
pub const BYTE_PRODUCING_ROLES: [ToolRole; 2] = [ToolRole::WritesPath, ToolRole::AppendsPath];

/// Roles whose calls look at the workspace without changing it.
pub const WORKSPACE_INSPECTION_ROLES: [ToolRole; 2] =
    [ToolRole::ReadsPath, ToolRole::SearchesWorkspace];

/// Roles whose calls only look at state, so an interrupted call may be
/// issued again.
pub const REPEAT_SAFE_ROLES: [ToolRole; 3] = [
    ToolRole::ReadsPath,
    ToolRole::SearchesWorkspace,
    ToolRole::DiscoversTools,
];

/// Roles that change something outside the model's own message stream.
pub const STATE_CHANGING_ROLES: [ToolRole; 6] = [
    ToolRole::WritesPath,
    ToolRole::AppendsPath,
    ToolRole::EditsPath,
    ToolRole::FinalizesPath,
    ToolRole::RunsShell,
    ToolRole::RecordsPlan,
];

/// The host's statement of what its tools do, as the runtime sees it.
///
/// Empty by construction: the core ships no names. Names keep the order they
/// were declared in; a name's roles are a set; a slot's spellings keep their
/// order, without repeats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolRoleMap {
    roles: IndexMap<String, BTreeSet<ToolRole>>,
    argument_aliases: IndexMap<ToolArgumentSlot, Vec<String>>,
}

impl ToolRoleMap {
    /// Build a map from a host's declarations (`ToolRoleMap.declare`): the
    /// roles of a name declared twice are the last declaration's, and a
    /// slot's spellings lose their repeats, the first one kept.
    pub fn declare<N, R, S, A>(roles: N, argument_aliases: S) -> Self
    where
        N: IntoIterator<Item = (String, R)>,
        R: IntoIterator<Item = ToolRole>,
        S: IntoIterator<Item = (ToolArgumentSlot, A)>,
        A: IntoIterator<Item = String>,
    {
        let roles = roles
            .into_iter()
            .map(|(name, held)| (name, held.into_iter().collect()))
            .collect();
        let argument_aliases = argument_aliases
            .into_iter()
            .map(|(slot, names)| {
                let mut seen: Vec<String> = Vec::new();
                for name in names {
                    if !seen.contains(&name) {
                        seen.push(name);
                    }
                }
                (slot, seen)
            })
            .collect();
        Self {
            roles,
            argument_aliases,
        }
    }

    /// The same map plus one more tool (`with_tool`): the name keeps its place
    /// when it is already declared, and its roles become the union.
    pub fn with_tool(&self, name: &str, roles: impl IntoIterator<Item = ToolRole>) -> Self {
        let mut merged = self.clone();
        merged
            .roles
            .entry(name.to_owned())
            .or_default()
            .extend(roles);
        merged
    }

    /// Every declared name and its roles, in declaration order.
    pub fn roles(&self) -> impl Iterator<Item = (&str, &BTreeSet<ToolRole>)> {
        self.roles.iter().map(|(name, held)| (name.as_str(), held))
    }

    /// Every slot and its spellings, in declaration order.
    pub fn argument_aliases(&self) -> impl Iterator<Item = (ToolArgumentSlot, &[String])> {
        self.argument_aliases
            .iter()
            .map(|(slot, names)| (*slot, names.as_slice()))
    }

    /// The roles of `name`; none for no name, an empty one, or one not declared.
    pub fn roles_of(&self, name: Option<&str>) -> BTreeSet<ToolRole> {
        match name {
            Some(name) if !name.is_empty() => self.roles.get(name).cloned().unwrap_or_default(),
            _ => BTreeSet::new(),
        }
    }

    /// Whether the tool `name` has `role`; `None` has none.
    pub fn has_role(&self, name: Option<&str>, role: ToolRole) -> bool {
        self.roles_of(name).contains(&role)
    }

    /// Whether the tool `name` has any of `roles`; `None` has none.
    pub fn has_any_role(&self, name: Option<&str>, roles: &[ToolRole]) -> bool {
        let held = self.roles_of(name);
        roles.iter().any(|role| held.contains(role))
    }

    /// Every declared name carrying at least one of `roles`.
    pub fn names_with(&self, roles: &[ToolRole]) -> BTreeSet<String> {
        self.roles
            .iter()
            .filter(|(_, held)| roles.iter().any(|role| held.contains(role)))
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The one name in `role`, or `None` when there is not exactly one.
    pub fn sole_name(&self, role: ToolRole) -> Option<String> {
        let names = self.names_with(&[role]);
        if names.len() == 1 {
            names.into_iter().next()
        } else {
            None
        }
    }

    /// Every spelling the host accepts for `slot`, in priority order.
    pub fn aliases(&self, slot: ToolArgumentSlot) -> &[String] {
        self.argument_aliases
            .get(&slot)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Whether any name is declared (`__bool__`).
    pub fn is_declared(&self) -> bool {
        !self.roles.is_empty()
    }
}

/// The subset of `offered` a narrower context may keep: every name carrying
/// one of `withhold` is taken away, and nothing is ever added.
pub fn narrow_tool_capabilities(
    offered: impl IntoIterator<Item = String>,
    roles: &ToolRoleMap,
    withhold: &[ToolRole],
) -> BTreeSet<String> {
    let mut kept: BTreeSet<String> = offered.into_iter().collect();
    for role in withhold {
        for name in roles.names_with(&[*role]) {
            kept.remove(&name);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conventional() -> ToolRoleMap {
        ToolRoleMap::declare(
            [
                ("Read".to_owned(), vec![ToolRole::ReadsPath]),
                ("Write".to_owned(), vec![ToolRole::WritesPath]),
                (
                    "Agent".to_owned(),
                    vec![ToolRole::DelegatesWork, ToolRole::NeverDelegated],
                ),
                ("Grep".to_owned(), vec![ToolRole::SearchesWorkspace]),
                ("Glob".to_owned(), vec![ToolRole::SearchesWorkspace]),
            ],
            [(
                ToolArgumentSlot::Path,
                vec!["path".to_owned(), "file_path".to_owned(), "path".to_owned()],
            )],
        )
    }

    #[test]
    fn values_are_the_references() {
        for role in ToolRole::ALL {
            assert_eq!(ToolRole::from_value(role.as_str()), Some(role));
        }
        assert_eq!(ToolRole::NeverDelegated.as_str(), "never_delegated");
        assert_eq!(ToolArgumentSlot::ShellCommand.as_str(), "shell_command");
        assert_eq!(ToolRole::from_value("bogus"), None);
    }

    #[test]
    fn answers_about_names_and_roles() {
        let map = conventional();
        assert!(map.is_declared());
        assert!(!ToolRoleMap::default().is_declared());
        assert!(map.has_role(Some("Read"), ToolRole::ReadsPath));
        assert!(!map.has_role(Some("Read"), ToolRole::WritesPath));
        assert!(map.roles_of(None).is_empty());
        assert!(map.roles_of(Some("")).is_empty());
        assert!(map.has_any_role(
            Some("Agent"),
            &[ToolRole::RunsShell, ToolRole::DelegatesWork]
        ));
        assert_eq!(
            map.names_with(&[ToolRole::SearchesWorkspace]),
            ["Glob".to_owned(), "Grep".to_owned()].into()
        );
        assert_eq!(map.sole_name(ToolRole::SearchesWorkspace), None);
        assert_eq!(map.sole_name(ToolRole::ReadsPath), Some("Read".to_owned()));
        assert_eq!(map.sole_name(ToolRole::RunsShell), None);
        assert_eq!(map.aliases(ToolArgumentSlot::Path), ["path", "file_path"]);
        assert!(map.aliases(ToolArgumentSlot::Url).is_empty());
    }

    #[test]
    fn with_tool_unions_and_keeps_the_place() {
        let map = conventional().with_tool("Read", [ToolRole::SearchesWorkspace]);
        let names: Vec<&str> = map.roles().map(|(name, _)| name).collect();
        assert_eq!(names, ["Read", "Write", "Agent", "Grep", "Glob"]);
        assert_eq!(
            map.roles_of(Some("Read")),
            [ToolRole::ReadsPath, ToolRole::SearchesWorkspace].into()
        );
        let added = map.with_tool("Bash", [ToolRole::RunsShell]);
        assert_eq!(added.roles().last().map(|(name, _)| name), Some("Bash"));
        assert_eq!(added.aliases(ToolArgumentSlot::Path), ["path", "file_path"]);
    }

    #[test]
    fn narrowing_only_takes_away() {
        let map = conventional();
        let kept = narrow_tool_capabilities(
            ["Read".to_owned(), "Agent".to_owned(), "Other".to_owned()],
            &map,
            &[ToolRole::NeverDelegated],
        );
        assert_eq!(kept, ["Other".to_owned(), "Read".to_owned()].into());
    }

    #[test]
    fn equality_ignores_declaration_order() {
        let a = ToolRoleMap::declare(
            [
                ("A".to_owned(), vec![ToolRole::ReadsPath]),
                ("B".to_owned(), vec![ToolRole::RunsShell]),
            ],
            Vec::<(ToolArgumentSlot, Vec<String>)>::new(),
        );
        let b = ToolRoleMap::declare(
            [
                ("B".to_owned(), vec![ToolRole::RunsShell]),
                ("A".to_owned(), vec![ToolRole::ReadsPath]),
            ],
            Vec::<(ToolArgumentSlot, Vec<String>)>::new(),
        );
        assert_eq!(a, b);
    }
}
