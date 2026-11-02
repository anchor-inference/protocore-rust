// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Directory-scoped instruction files, discovered once and activated on touch.
//!
//! A repository may carry instructions beside the code they are about. They
//! are found up front, and one becomes active when the run touches a file it
//! governs — so a run that never opens that directory never pays for its
//! instructions, and a run that does gets them at the moment they matter.
//!
//! Trust is the point of the origin field. An instruction file under an
//! explicit project root came with the code; one written into the workspace
//! came from whatever just ran there, and is only honoured where a tenant has
//! said so.

use crate::contracts::runtime_constants::RuntimeConstants;

/// A leading dot marks a directory the discovery walks past.
pub const HIDDEN_PREFIX: &str = ".";

/// The two spellings of the instruction file's name.
pub const RULE_FILE_NAMES: [&str; 2] = ["AGENTS.md", "AGENTS.MD"];

/// One discovered instruction file and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleFile {
    pub path: String,
    pub body: String,
    /// One of `project_mount`, `trusted_store` or `workspace`.
    pub origin: String,
}

/// Whether a directory component is skipped by discovery.
pub fn skip_dir(name: &str, rc: &RuntimeConstants) -> bool {
    if name.starts_with(HIDDEN_PREFIX) {
        return true;
    }
    rc.rules_skip_dir_names
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .any(|item| item == name)
}

/// The components of a forward-slash path, and whether it is rooted.
///
/// Empty and single-dot components are dropped, the way a pure path reader
/// drops them, so `./src/x` and `src/x` are the same path.
fn split_path(path: &str) -> (bool, Vec<&str>) {
    let rooted = path.starts_with('/');
    let parts = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    (rooted, parts)
}

/// The components of a forward-slash path, with empties dropped.
fn parts(path: &str) -> Vec<&str> {
    split_path(path).1
}

/// The last component of a path.
fn name_of(path: &str) -> &str {
    parts(path).last().copied().unwrap_or("")
}

/// Where this instruction file came from.
///
/// Session-writable by default: only a path under an explicit project root
/// counts as having come with the code.
pub fn classify_rule_origin(path: &str, project_roots: &[String]) -> String {
    let (rooted, components) = split_path(path);
    for raw in project_roots {
        // A root is read with its slashes stripped, so it is always relative
        // and a rooted path can never sit under one.
        let trimmed = raw.trim_matches('/');
        let root = parts(trimmed);
        if root.is_empty() {
            return "project_mount".to_string();
        }
        if rooted {
            continue;
        }
        if components.len() >= root.len() && components[..root.len()] == root[..] {
            return "project_mount".to_string();
        }
    }
    "workspace".to_string()
}

/// Find the instruction files among the paths and bodies the caller offers.
///
/// The origin is classified here rather than by the caller, so one rule about
/// where a file came from applies to every discovery.
pub fn discover_agents_md(
    files: &[(String, String)],
    rc: &RuntimeConstants,
    project_roots: &[String],
) -> Vec<RuleFile> {
    if !rc.rules_discovery_enabled {
        return Vec::new();
    }
    let limit = usize::try_from(rc.rules_max_body_bytes).unwrap_or(0);
    let mut found: Vec<RuleFile> = Vec::new();
    for (path, body) in files {
        if !RULE_FILE_NAMES.contains(&name_of(path)) {
            continue;
        }
        let components = parts(path);
        let directories = &components[..components.len().saturating_sub(1)];
        if directories.iter().any(|part| skip_dir(part, rc)) {
            continue;
        }
        found.push(RuleFile {
            path: path.clone(),
            body: body.chars().take(limit).collect(),
            origin: classify_rule_origin(path, project_roots),
        });
    }
    found
}

/// Every instruction file that could govern this path, outermost first.
pub fn ancestor_rule_paths(file_path: &str) -> Vec<String> {
    let (rooted, components) = split_path(file_path);
    // A path with no components names nothing, so nothing governs it.
    if components.is_empty() {
        return Vec::new();
    }
    let directories = &components[..components.len() - 1];
    let mut out: Vec<String> = Vec::with_capacity(directories.len() + 1);
    // The outermost ancestor renders as the bare name when the path is
    // relative, and carries the root itself when it is not.
    let mut prefix = if rooted {
        out.push("//AGENTS.md".to_string());
        "/".to_string()
    } else {
        out.push("AGENTS.md".to_string());
        String::new()
    };
    for part in directories {
        prefix = if prefix.is_empty() {
            (*part).to_string()
        } else if prefix == "/" {
            format!("/{part}")
        } else {
            format!("{prefix}/{part}")
        };
        out.push(format!("{prefix}/AGENTS.md"));
    }
    out
}

/// Whether this file's instructions may be honoured.
pub fn is_trusted(rule: &RuleFile, rc: &RuntimeConstants) -> bool {
    if rule.origin == "project_mount" || rule.origin == "trusted_store" {
        return true;
    }
    rc.rules_workspace_trust == "always"
}

/// Activate the instruction files that govern a path the run just touched.
///
/// A shell call activates nothing: what it touched is not knowable from the
/// call, so treating its argument as a path would activate on a guess.
pub fn activate_on_filesystem_touch(
    touched_path: &str,
    tool_name: &str,
    discovered: &[RuleFile],
    already_active: &[String],
    rc: &RuntimeConstants,
) -> Vec<String> {
    let mut active = already_active.to_vec();
    if !rc.rules_discovery_enabled {
        return active;
    }
    if tool_name == "Bash" || tool_name == "run_command" {
        return active;
    }
    let wanted = ancestor_rule_paths(touched_path);
    let cap = usize::try_from(rc.rules_max_active).unwrap_or(0);
    for rule in discovered {
        if !wanted.iter().any(|path| path == &rule.path) {
            continue;
        }
        if active.iter().any(|path| path == &rule.path) {
            continue;
        }
        if !is_trusted(rule, rc) {
            continue;
        }
        if active.len() >= cap {
            break;
        }
        active.push(rule.path.clone());
    }
    active
}

/// The bodies of the active instruction files, in activation order.
pub fn bodies_for_prompt(
    discovered: &[RuleFile],
    active_paths: &[String],
    rc: &RuntimeConstants,
) -> Vec<String> {
    let limit = usize::try_from(rc.rules_max_body_bytes).unwrap_or(0);
    active_paths
        .iter()
        .filter_map(|path| discovered.iter().find(|rule| &rule.path == path))
        .map(|rule| rule.body.chars().take(limit).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> RuntimeConstants {
        let mut rc = RuntimeConstants::default();
        rc.rules_discovery_enabled = true;
        rc.rules_max_body_bytes = 100;
        rc.rules_max_active = 3;
        rc.rules_workspace_trust = "never".to_string();
        rc.rules_skip_dir_names = "node_modules, target".to_string();
        rc
    }

    fn files() -> Vec<(String, String)> {
        vec![
            ("AGENTS.md".to_string(), "root rules".to_string()),
            ("src/AGENTS.md".to_string(), "src rules".to_string()),
            ("node_modules/AGENTS.md".to_string(), "vendor".to_string()),
            ("src/main.rs".to_string(), "code".to_string()),
        ]
    }

    #[test]
    fn discovery_off_finds_nothing() {
        let rc = RuntimeConstants::default();
        assert!(discover_agents_md(&files(), &rc, &[]).is_empty());
    }

    #[test]
    fn only_the_instruction_files_outside_a_skipped_directory_are_found() {
        let found = discover_agents_md(&files(), &armed(), &[]);
        let paths: Vec<&str> = found.iter().map(|rule| rule.path.as_str()).collect();
        assert_eq!(paths, vec!["AGENTS.md", "src/AGENTS.md"]);
    }

    #[test]
    fn a_hidden_directory_is_skipped_too() {
        let rc = armed();
        assert!(skip_dir(".git", &rc));
        assert!(skip_dir("node_modules", &rc));
        assert!(!skip_dir("src", &rc));
    }

    #[test]
    fn a_path_under_a_project_root_came_with_the_code() {
        let roots = vec!["src".to_string()];
        assert_eq!(
            classify_rule_origin("src/AGENTS.md", &roots),
            "project_mount"
        );
        assert_eq!(classify_rule_origin("docs/AGENTS.md", &roots), "workspace");
        assert_eq!(
            classify_rule_origin("a/AGENTS.md", &["/".to_string()]),
            "project_mount"
        );
    }

    #[test]
    fn every_ancestor_could_govern_a_path() {
        assert_eq!(
            ancestor_rule_paths("src/deep/main.rs"),
            vec![
                "AGENTS.md".to_string(),
                "src/AGENTS.md".to_string(),
                "src/deep/AGENTS.md".to_string()
            ]
        );
        assert_eq!(
            ancestor_rule_paths("main.rs"),
            vec!["AGENTS.md".to_string()]
        );
        assert!(ancestor_rule_paths("").is_empty());
        assert!(ancestor_rule_paths("/").is_empty());
        assert_eq!(
            ancestor_rule_paths("./src/main.rs"),
            vec!["AGENTS.md".to_string(), "src/AGENTS.md".to_string()]
        );
    }

    #[test]
    fn a_rooted_path_carries_its_root_through_the_ancestors() {
        assert_eq!(
            ancestor_rule_paths("/a/b.rs"),
            vec!["//AGENTS.md".to_string(), "/a/AGENTS.md".to_string()]
        );
    }

    #[test]
    fn a_rooted_path_is_never_under_a_relative_project_root() {
        let roots = vec!["src".to_string()];
        assert_eq!(classify_rule_origin("/src/AGENTS.md", &roots), "workspace");
    }

    #[test]
    fn a_shell_call_activates_nothing() {
        let rc = armed();
        let discovered = discover_agents_md(&files(), &rc, &["src".to_string()]);
        let active = activate_on_filesystem_touch("src/main.rs", "Bash", &discovered, &[], &rc);
        assert!(active.is_empty());
    }

    #[test]
    fn an_untrusted_workspace_file_is_not_activated() {
        let rc = armed();
        let discovered = discover_agents_md(&files(), &rc, &[]);
        let active = activate_on_filesystem_touch("src/main.rs", "Read", &discovered, &[], &rc);
        assert!(active.is_empty());
    }

    #[test]
    fn a_project_file_is_activated_on_touch() {
        let rc = armed();
        let discovered = discover_agents_md(&files(), &rc, &["src".to_string()]);
        let active = activate_on_filesystem_touch("src/main.rs", "Read", &discovered, &[], &rc);
        assert_eq!(active, vec!["src/AGENTS.md".to_string()]);
    }

    #[test]
    fn trusting_the_workspace_activates_what_it_holds() {
        let mut rc = armed();
        rc.rules_workspace_trust = "always".to_string();
        let discovered = discover_agents_md(&files(), &rc, &[]);
        let active = activate_on_filesystem_touch("src/main.rs", "Read", &discovered, &[], &rc);
        assert_eq!(
            active,
            vec!["AGENTS.md".to_string(), "src/AGENTS.md".to_string()]
        );
    }

    #[test]
    fn the_active_set_is_capped() {
        let mut rc = armed();
        rc.rules_workspace_trust = "always".to_string();
        rc.rules_max_active = 1;
        let discovered = discover_agents_md(&files(), &rc, &[]);
        let active = activate_on_filesystem_touch("src/main.rs", "Read", &discovered, &[], &rc);
        assert_eq!(active.len(), 1);
    }

    #[test]
    fn the_bodies_come_back_in_activation_order() {
        let rc = armed();
        let discovered = discover_agents_md(&files(), &rc, &[]);
        let bodies = bodies_for_prompt(
            &discovered,
            &["src/AGENTS.md".to_string(), "missing".to_string()],
            &rc,
        );
        assert_eq!(bodies, vec!["src rules".to_string()]);
    }
}
