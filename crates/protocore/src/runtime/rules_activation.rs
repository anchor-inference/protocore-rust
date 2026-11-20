// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/rules_activation.py @ 0e80b0c.
//!
//! Directory-scoped `AGENTS.md` discovery and on-touch activation. Paths are
//! read as `PurePosixPath` reads them ([`PosixPath`]): empty and `.`
//! components dropped, `..` kept, a leading `//` (exactly two slashes) is
//! its own root, three or more collapse to `/`. Bodies are cut as the
//! reference slices a `str` (`body[: rc.rules_max_body_bytes]`): by code
//! point, despite the constant's name, and a negative bound counts from the
//! end ([`py_head`]).

use std::collections::HashSet;

use crate::contracts::runtime_constants::{LoopConstants, WorkspaceTrust};
use crate::contracts::tool_roles::{ToolRole, ToolRoleMap};

/// `HIDDEN_PREFIX`: a leading dot marks a directory discovery walks past.
pub const HIDDEN_PREFIX: &str = ".";

/// The two spellings of the rule file's name (`rules_activation.py:66`).
pub const RULE_FILE_NAMES: [&str; 2] = ["AGENTS.md", "AGENTS.MD"];

/// The name every ancestor's rule file has (`rules_activation.py:80-84`).
pub const RULE_FILE_NAME: &str = "AGENTS.md";

/// `origin` of a rule under an explicit project root.
pub const ORIGIN_PROJECT_MOUNT: &str = "project_mount";
/// `origin` of a rule a trusted store supplied.
pub const ORIGIN_TRUSTED_STORE: &str = "trusted_store";
/// `origin` of a session-writable rule.
pub const ORIGIN_WORKSPACE: &str = "workspace";

/// `RuleFile` (frozen, slots): one discovered rule file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RuleFile {
    /// Where the rule file is.
    pub path: String,
    /// Its text.
    pub body: String,
    /// `project_mount` | `trusted_store` | `workspace`.
    pub origin: String,
}

/// A path as `PurePosixPath` parses it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PosixPath<'a> {
    /// `""`, `"/"` or `"//"`.
    pub root: &'static str,
    /// The components after the root, `.` and empties dropped.
    pub names: Vec<&'a str>,
}

impl<'a> PosixPath<'a> {
    /// `path` as `PurePosixPath` reads it.
    pub fn parse(path: &'a str) -> Self {
        let root = if path.starts_with("//") && !path.starts_with("///") {
            "//"
        } else if path.starts_with('/') {
            "/"
        } else {
            ""
        };
        let names = path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        Self { root, names }
    }

    /// `.parts`: the root (when there is one) and the names.
    pub fn parts(&self) -> Vec<&str> {
        let mut parts = Vec::with_capacity(self.names.len() + 1);
        if !self.root.is_empty() {
            parts.push(self.root);
        }
        parts.extend(self.names.iter().copied());
        parts
    }

    /// `.name`: the last name, `""` for a bare root or `.`.
    pub fn name(&self) -> &str {
        self.names.last().copied().unwrap_or("")
    }

    /// `str(path)`.
    pub fn render(&self) -> String {
        if self.root.is_empty() && self.names.is_empty() {
            return ".".to_string();
        }
        format!("{}{}", self.root, self.names.join("/"))
    }

    /// `str(p) for p in path.parents`, nearest first.
    pub fn parents(&self) -> Vec<String> {
        (0..self.names.len())
            .rev()
            .map(|keep| {
                PosixPath {
                    root: self.root,
                    names: self.names[..keep].to_vec(),
                }
                .render()
            })
            .collect()
    }

    /// Whether `path.relative_to(other)` succeeds: `other` is the path or
    /// one of its parents.
    pub fn is_under(&self, other: &PosixPath<'_>) -> bool {
        self.root == other.root
            && self.names.len() >= other.names.len()
            && self.names[..other.names.len()] == other.names[..]
    }
}

/// `text[:bound]` on a Python `str`: by code point, a negative bound counts
/// from the end, and a bound past either end clips.
pub fn py_head(text: &str, bound: i64) -> &str {
    let length = text.chars().count() as i64;
    let keep = if bound < 0 {
        (length + bound).max(0)
    } else {
        bound.min(length)
    };
    match text.char_indices().nth(keep as usize) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

/// The names of `rc.rules_skip_dir_names` (`rules_activation.py:27`).
fn skipped_names(rc: &LoopConstants) -> HashSet<&str> {
    rc.rules_skip_dir_names
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

/// `skip_dir(name, rc)` (`rules_activation.py:24-28`).
pub fn skip_dir(name: &str, rc: &LoopConstants) -> bool {
    if name.starts_with(HIDDEN_PREFIX) {
        return true;
    }
    skipped_names(rc).contains(name)
}

/// `str.strip("/")`.
fn strip_slashes(text: &str) -> &str {
    text.trim_matches('/')
}

/// `classify_rule_origin(path, project_roots=...)` (`rules_activation.py:31-43`):
/// `project_mount` only under an explicit root, `workspace` otherwise.
pub fn classify_rule_origin<S: AsRef<str>>(path: &str, project_roots: &[S]) -> &'static str {
    let posix = PosixPath::parse(path);
    for raw in project_roots {
        let stripped = strip_slashes(raw.as_ref());
        let root = PosixPath::parse(if stripped.is_empty() { "." } else { stripped });
        if root.render() == "." {
            return ORIGIN_PROJECT_MOUNT;
        }
        if posix.is_under(&root) {
            return ORIGIN_PROJECT_MOUNT;
        }
    }
    ORIGIN_WORKSPACE
}

/// `discover_agents_md(files, rc, project_roots=...)`
/// (`rules_activation.py:52-71`); `files` are the `(path, body)` pairs the
/// caller has already read out of its tuples (`_as_path_body`).
pub fn discover_agents_md<S: AsRef<str>>(
    files: &[(String, String)],
    rc: &LoopConstants,
    project_roots: &[S],
) -> Vec<RuleFile> {
    if !rc.rules_discovery_enabled {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (path, body) in files {
        let posix = PosixPath::parse(path);
        if !RULE_FILE_NAMES.contains(&posix.name()) {
            continue;
        }
        let parts = posix.parts();
        if parts[..parts.len() - 1]
            .iter()
            .any(|part| skip_dir(part, rc))
        {
            continue;
        }
        found.push(RuleFile {
            path: path.clone(),
            body: py_head(body, rc.rules_max_body_bytes).to_string(),
            origin: classify_rule_origin(path, project_roots).to_string(),
        });
    }
    found
}

/// `ancestor_rule_paths(file_path)` (`rules_activation.py:74-84`): every
/// rule file that could govern the path, outermost first.
pub fn ancestor_rule_paths(file_path: &str) -> Vec<String> {
    PosixPath::parse(file_path)
        .parents()
        .into_iter()
        .rev()
        .map(|parent| {
            if parent == "." || parent.is_empty() {
                RULE_FILE_NAME.to_string()
            } else {
                format!("{parent}/{RULE_FILE_NAME}")
            }
        })
        .collect()
}

/// `is_trusted(rule, rc)` (`rules_activation.py:87-94`).
pub fn is_trusted(rule: &RuleFile, rc: &LoopConstants) -> bool {
    if rule.origin == ORIGIN_PROJECT_MOUNT || rule.origin == ORIGIN_TRUSTED_STORE {
        return true;
    }
    match rc.rules_workspace_trust {
        WorkspaceTrust::Always => true,
        WorkspaceTrust::Never | WorkspaceTrust::Allowlist => false,
    }
}

/// `activate_on_filesystem_touch(...)` (`rules_activation.py:97-128`).
pub fn activate_on_filesystem_touch(
    touched_path: &str,
    tool_name: &str,
    discovered: &[RuleFile],
    already_active: &[String],
    rc: &LoopConstants,
    roles: &ToolRoleMap,
) -> Vec<String> {
    let shell = rc.rules_discovery_enabled && roles.has_role(Some(tool_name), ToolRole::RunsShell);
    activate_on_filesystem_touch_with(touched_path, shell, discovered, already_active, rc)
}

/// [`activate_on_filesystem_touch`] with the role question already
/// answered: `runs_shell` is `roles.has_role(tool_name, ToolRole.runs_shell)`
/// (asked only when discovery is on, as the reference asks it).
pub fn activate_on_filesystem_touch_with(
    touched_path: &str,
    runs_shell: bool,
    discovered: &[RuleFile],
    already_active: &[String],
    rc: &LoopConstants,
) -> Vec<String> {
    let mut active = already_active.to_vec();
    if !rc.rules_discovery_enabled {
        return active;
    }
    if runs_shell {
        return active;
    }
    let wanted: HashSet<String> = ancestor_rule_paths(touched_path).into_iter().collect();
    for rule in discovered {
        if !wanted.contains(&rule.path) {
            continue;
        }
        if active.contains(&rule.path) {
            continue;
        }
        if !is_trusted(rule, rc) {
            continue;
        }
        if active.len() as i64 >= rc.rules_max_active {
            break;
        }
        active.push(rule.path.clone());
    }
    active
}

/// `bodies_for_prompt(discovered, active_paths, rc)`
/// (`rules_activation.py:131-143`): `by_path` keeps the last rule of a path.
pub fn bodies_for_prompt<S: AsRef<str>>(
    discovered: &[RuleFile],
    active_paths: &[S],
    rc: &LoopConstants,
) -> Vec<String> {
    active_paths
        .iter()
        .filter_map(|path| {
            discovered
                .iter()
                .rev()
                .find(|rule| rule.path == path.as_ref())
        })
        .map(|rule| py_head(&rule.body, rc.rules_max_body_bytes).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> LoopConstants {
        LoopConstants {
            rules_discovery_enabled: true,
            rules_max_body_bytes: 5,
            rules_max_active: 2,
            rules_skip_dir_names: " node_modules , ,target".to_string(),
            ..LoopConstants::default()
        }
    }

    fn files(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(p, b)| (p.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn paths_parse_as_pure_posix_paths() {
        assert_eq!(PosixPath::parse("./a//b/./c/").render(), "a/b/c");
        assert_eq!(PosixPath::parse("//a").render(), "//a");
        assert_eq!(PosixPath::parse("///a").render(), "/a");
        assert_eq!(PosixPath::parse("").render(), ".");
        assert_eq!(PosixPath::parse("/a/b").parents(), vec!["/a", "/"]);
        assert_eq!(PosixPath::parse("a/b").parents(), vec!["a", "."]);
        assert_eq!(PosixPath::parse("/").name(), "");
    }

    #[test]
    fn ancestors_are_outermost_first_and_a_root_doubles_its_slash() {
        assert_eq!(
            ancestor_rule_paths("src/lib/x.rs"),
            vec!["AGENTS.md", "src/AGENTS.md", "src/lib/AGENTS.md"]
        );
        assert_eq!(
            ancestor_rule_paths("/w/x"),
            vec!["//AGENTS.md", "/w/AGENTS.md"]
        );
        assert_eq!(ancestor_rule_paths("."), Vec::<String>::new());
        assert_eq!(ancestor_rule_paths("x"), vec!["AGENTS.md"]);
    }

    #[test]
    fn an_origin_is_a_project_mount_only_under_an_explicit_root() {
        assert_eq!(
            classify_rule_origin::<&str>("a/AGENTS.md", &[]),
            ORIGIN_WORKSPACE
        );
        assert_eq!(
            classify_rule_origin("a/AGENTS.md", &["/a/"]),
            ORIGIN_PROJECT_MOUNT
        );
        assert_eq!(
            classify_rule_origin("ab/AGENTS.md", &["a"]),
            ORIGIN_WORKSPACE
        );
        assert_eq!(
            classify_rule_origin("/a/AGENTS.md", &["a"]),
            ORIGIN_WORKSPACE
        );
        assert_eq!(
            classify_rule_origin("/x/AGENTS.md", &["//"]),
            ORIGIN_PROJECT_MOUNT
        );
        assert_eq!(
            classify_rule_origin("x/AGENTS.md", &["./"]),
            ORIGIN_PROJECT_MOUNT
        );
    }

    #[test]
    fn discovery_skips_hidden_and_listed_directories_and_cuts_by_code_point() {
        let found = discover_agents_md::<&str>(
            &files(&[
                ("AGENTS.md", "привет мир"),
                ("src/AGENTS.MD", "ok"),
                ("node_modules/AGENTS.md", "no"),
                (".git/AGENTS.md", "no"),
                ("src/main.rs", "no"),
            ]),
            &armed(),
            &[],
        );
        assert_eq!(
            found,
            vec![
                RuleFile {
                    path: "AGENTS.md".into(),
                    body: "приве".into(),
                    origin: ORIGIN_WORKSPACE.into()
                },
                RuleFile {
                    path: "src/AGENTS.MD".into(),
                    body: "ok".into(),
                    origin: ORIGIN_WORKSPACE.into()
                },
            ]
        );
        let off = LoopConstants::default();
        assert!(discover_agents_md::<&str>(&files(&[("AGENTS.md", "x")]), &off, &[]).is_empty());
    }

    #[test]
    fn a_negative_bound_cuts_from_the_end_as_a_slice_does() {
        assert_eq!(py_head("abcdef", -2), "abcd");
        assert_eq!(py_head("ab", -5), "");
        assert_eq!(py_head("ab", 9), "ab");
    }

    #[test]
    fn activation_needs_trust_stops_at_the_cap_and_ignores_the_shell() {
        let rc = armed();
        let rule = |path: &str, origin: &str| RuleFile {
            path: path.into(),
            body: "b".into(),
            origin: origin.into(),
        };
        let discovered = vec![
            rule("AGENTS.md", ORIGIN_WORKSPACE),
            rule("src/AGENTS.md", ORIGIN_PROJECT_MOUNT),
            rule("src/a/AGENTS.md", ORIGIN_TRUSTED_STORE),
            rule("src/a/b/AGENTS.md", ORIGIN_PROJECT_MOUNT),
        ];
        let roles = ToolRoleMap::default();
        let active =
            activate_on_filesystem_touch("src/a/b/x.rs", "Read", &discovered, &[], &rc, &roles);
        assert_eq!(active, vec!["src/AGENTS.md", "src/a/AGENTS.md"]);
        let always = LoopConstants {
            rules_workspace_trust: WorkspaceTrust::Always,
            rules_max_active: 9,
            ..armed()
        };
        let active =
            activate_on_filesystem_touch("x.rs", "Read", &discovered, &[], &always, &roles);
        assert_eq!(active, vec!["AGENTS.md"]);
    }

    #[test]
    fn bodies_follow_the_active_order_and_the_last_rule_of_a_path() {
        let rc = armed();
        let discovered = vec![
            RuleFile {
                path: "a".into(),
                body: "first".into(),
                origin: ORIGIN_WORKSPACE.into(),
            },
            RuleFile {
                path: "b".into(),
                body: "bbbbbbbb".into(),
                origin: ORIGIN_WORKSPACE.into(),
            },
            RuleFile {
                path: "a".into(),
                body: "second".into(),
                origin: ORIGIN_WORKSPACE.into(),
            },
        ];
        assert_eq!(
            bodies_for_prompt(&discovered, &["b", "missing", "a"], &rc),
            vec!["bbbbb", "secon"]
        );
    }
}
