// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Published path protection for Write/Edit/Bash. Deny is a tool error, not a crash.
//!
//! Two readings sit here, and they are deliberately different shapes. A write
//! names one path and is judged against the workspace rules and the deny
//! globs; a shell command names any number of paths and has to have them
//! picked out of its text first, so the same judgement can be applied to each.

use crate::contracts::runtime_constants::RuntimeConstants;

/// The reasons a path is refused, spelled the way the reference spells them.
pub const REASON_EMPTY_PATH: &str = "empty_path";
pub const REASON_OUTSIDE_WORKSPACE: &str = "outside_workspace";
pub const REASON_FOREIGN_WORKSPACE: &str = "foreign_workspace";
pub const REASON_PROTECTED_PATH: &str = "protected_path";

/// A pure forward-slash path, read the way a pure path reader reads one.
///
/// Empty and single-dot components are dropped; `..` is kept, because dropping
/// it would answer a question about escaping the workspace by pretending the
/// escape was never written. A rooted path carries its root as the first
/// component — two leading slashes are a root of their own, three or more are
/// one, which is what the reader this mirrors does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PurePosix {
    root: String,
    components: Vec<String>,
}

impl PurePosix {
    pub fn new(path: &str) -> Self {
        let root = if path.starts_with("///") {
            "/"
        } else if path.starts_with("//") {
            "//"
        } else if path.starts_with('/') {
            "/"
        } else {
            ""
        };
        let components = path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_string)
            .collect();
        Self {
            root: root.to_string(),
            components,
        }
    }

    pub fn is_absolute(&self) -> bool {
        !self.root.is_empty()
    }

    /// Every component, root included, the way the reader reports them.
    pub fn parts(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::with_capacity(self.components.len() + 1);
        if !self.root.is_empty() {
            out.push(self.root.clone());
        }
        out.extend(self.components.iter().cloned());
        out
    }

    /// The path written back out in its normalised form.
    pub fn as_text(&self) -> String {
        let joined = self.components.join("/");
        if self.root.is_empty() {
            if joined.is_empty() {
                ".".to_string()
            } else {
                joined
            }
        } else if joined.is_empty() {
            self.root.clone()
        } else if self.root == "//" {
            format!("//{joined}")
        } else {
            format!("/{joined}")
        }
    }
}

// ---- shell-style name matching -------------------------------------------
//
// The reference matches a deny glob with the stdlib's filename matcher, which
// is NOT path-aware: `*` crosses a slash, `?` is one character of anything,
// and a bracket group negates with `!` — a leading `^` is a literal caret,
// not a negation. Getting that last one wrong turns `[^a]` from "one of ^ or
// a" into "anything but a" and silently widens every pattern that uses it.

/// Read one bracket group starting at `open` (the index of `[`).
///
/// Returns the group's members and the index just past its `]`, or nothing
/// when the group is never closed — in which case the `[` is a literal.
fn bracket_group(pattern: &[char], open: usize) -> Option<(Vec<char>, usize)> {
    let mut j = open + 1;
    if j < pattern.len() && pattern[j] == '!' {
        j += 1;
    }
    if j < pattern.len() && pattern[j] == ']' {
        j += 1;
    }
    while j < pattern.len() && pattern[j] != ']' {
        j += 1;
    }
    if j >= pattern.len() {
        return None;
    }
    Some((pattern[open + 1..j].to_vec(), j + 1))
}

fn bracket_matches(group: &[char], candidate: char) -> bool {
    let (negated, body) = match group.first() {
        Some('!') => (true, &group[1..]),
        _ => (false, group),
    };
    let mut hit = false;
    let mut idx = 0;
    while idx < body.len() {
        // A dash is a range only between two members; first and last it is a
        // literal dash.
        if idx + 2 < body.len() && body[idx + 1] == '-' {
            let (lo, hi) = (body[idx], body[idx + 2]);
            if lo <= candidate && candidate <= hi {
                hit = true;
            }
            idx += 3;
            continue;
        }
        if body[idx] == candidate {
            hit = true;
        }
        idx += 1;
    }
    hit != negated
}

fn glob_here(pattern: &[char], text: &[char]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    match pattern[0] {
        '*' => {
            // Consecutive stars say nothing more than one does.
            let mut rest = &pattern[1..];
            while rest.first() == Some(&'*') {
                rest = &rest[1..];
            }
            for split in 0..=text.len() {
                if glob_here(rest, &text[split..]) {
                    return true;
                }
            }
            false
        }
        '?' => !text.is_empty() && glob_here(&pattern[1..], &text[1..]),
        '[' => match bracket_group(pattern, 0) {
            Some((group, next)) => {
                !text.is_empty()
                    && bracket_matches(&group, text[0])
                    && glob_here(&pattern[next..], &text[1..])
            }
            None => !text.is_empty() && text[0] == '[' && glob_here(&pattern[1..], &text[1..]),
        },
        literal => !text.is_empty() && text[0] == literal && glob_here(&pattern[1..], &text[1..]),
    }
}

/// True when the whole name matches the shell-style pattern.
pub fn fnmatch(name: &str, pattern: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    glob_here(&pattern, &name)
}

/// The deny globs the scope configures, in the order it wrote them.
pub fn deny_globs(configured: &str) -> Vec<String> {
    configured
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Return a deny reason or nothing. Flags off → always nothing.
pub fn deny_reason(
    path: &str,
    workspace_root: &str,
    user_id: &str,
    rc: &RuntimeConstants,
) -> Option<String> {
    if !rc.path_protection_enabled {
        return None;
    }
    let raw = path.trim();
    if raw.is_empty() {
        return Some(REASON_EMPTY_PATH.to_string());
    }
    let posix = PurePosix::new(raw);
    let parts = posix.parts();
    if rc.path_protection_workspace_only {
        if posix.is_absolute() || raw.starts_with('/') {
            return Some(REASON_OUTSIDE_WORKSPACE.to_string());
        }
        if parts.iter().any(|part| part == "..") {
            return Some(REASON_OUTSIDE_WORKSPACE.to_string());
        }
        let root = workspace_root.trim_matches('/');
        if !user_id.is_empty() && user_id != root {
            // A path that names a different workspace owner.
            let names_owner = parts.iter().any(|part| part == user_id);
            let looks_foreign = parts
                .iter()
                .any(|part| part != root && (part.contains('-') || part.starts_with("usr")));
            if !names_owner && looks_foreign {
                return Some(REASON_FOREIGN_WORKSPACE.to_string());
            }
        }
        if !user_id.is_empty()
            && parts
                .first()
                .is_some_and(|part| part != user_id && part != root)
            && parts.first().is_some_and(|part| part.contains('-'))
            && parts.first().is_some_and(|part| part != user_id)
        {
            return Some(REASON_FOREIGN_WORKSPACE.to_string());
        }
    }
    let normalised = posix.as_text();
    for pattern in deny_globs(&rc.path_protection_deny_globs) {
        if fnmatch(raw, &pattern) || fnmatch(&normalised, &pattern) {
            return Some(REASON_PROTECTED_PATH.to_string());
        }
        if pattern.starts_with('/') {
            let prefix = pattern.trim_end_matches('*');
            if raw.starts_with(prefix) || normalised.starts_with(prefix) {
                return Some(REASON_PROTECTED_PATH.to_string());
            }
        }
        if pattern == "/etc/**"
            && (raw.starts_with("/etc/") || raw == "/etc" || raw.starts_with("etc/"))
        {
            return Some(REASON_PROTECTED_PATH.to_string());
        }
    }
    None
}

/// Where one shell token ends and the next begins.
fn is_command_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')' | '`')
}

/// Filesystem-looking tokens in a Bash command. URLs are skipped.
pub fn paths_in_command(command: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in command.split(is_command_separator) {
        let token = raw.trim().trim_matches(|c| c == '\'' || c == '"');
        if token.is_empty() || token == "." || token == ".." {
            continue;
        }
        if token.contains("://") {
            continue;
        }
        if token.starts_with('/') || token.starts_with("./") || token.starts_with("../") {
            out.push(token.to_string());
        } else if token.contains('/') && !token.starts_with('-') {
            out.push(token.to_string());
        }
    }
    out
}

/// True when the path names somebody else's workspace.
pub fn foreign_user_path(path: &str, user_id: &str) -> bool {
    let parts = PurePosix::new(path).parts();
    if parts.iter().any(|part| part == user_id) {
        return false;
    }
    parts.iter().any(|part| {
        part.chars().count() >= 8 && part != user_id && (part.contains('-') || part.starts_with("usr"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> RuntimeConstants {
        RuntimeConstants {
            path_protection_enabled: true,
            ..RuntimeConstants::default()
        }
    }

    #[test]
    fn a_pure_path_reads_the_way_the_reference_reads_one() {
        assert_eq!(PurePosix::new("a//b/").as_text(), "a/b");
        assert_eq!(PurePosix::new("./a").as_text(), "a");
        assert_eq!(PurePosix::new(".").as_text(), ".");
        assert_eq!(PurePosix::new("/a/b").as_text(), "/a/b");
        assert_eq!(PurePosix::new("/").as_text(), "/");
        assert_eq!(PurePosix::new("//a").as_text(), "//a");
        assert_eq!(PurePosix::new("///a").as_text(), "/a");
        assert_eq!(
            PurePosix::new("/a/b").parts(),
            vec!["/".to_string(), "a".into(), "b".into()]
        );
        assert_eq!(
            PurePosix::new("../x").parts(),
            vec!["..".to_string(), "x".into()]
        );
        assert!(PurePosix::new("/a").is_absolute());
        assert!(!PurePosix::new("a").is_absolute());
    }

    #[test]
    fn the_name_matcher_crosses_a_slash_and_negates_only_with_a_bang() {
        assert!(fnmatch("a/b/c.pem", "**/*.pem"));
        assert!(fnmatch(".env", ".env"));
        assert!(fnmatch("x/.git/HEAD", "**/.git/**"));
        assert!(!fnmatch("x/.github/HEAD", "**/.git/**"));
        assert!(fnmatch("abc", "a?c"));
        assert!(fnmatch("a-c", "a[-x]c"));
        assert!(fnmatch("axc", "a[!b]c"));
        assert!(!fnmatch("abc", "a[!b]c"));
        // A leading caret is a member, not a negation.
        assert!(fnmatch("a^c", "a[^b]c"));
        assert!(!fnmatch("axc", "a[^b]c"));
        // A group that never closes is a literal bracket.
        assert!(fnmatch("a[bc", "a[bc"));
        assert!(fnmatch("a]c", "a[]]c"));
        assert!(fnmatch("anything", "***"));
        assert!(fnmatch("a1c", "a[0-9]c"));
    }

    #[test]
    fn the_flag_decides_whether_anything_is_refused() {
        let off = RuntimeConstants::default();
        assert_eq!(deny_reason("/etc/passwd", "ws", "u1", &off), None);
        assert_eq!(
            deny_reason("/etc/passwd", "ws", "u1", &on()).as_deref(),
            Some(REASON_OUTSIDE_WORKSPACE)
        );
    }

    #[test]
    fn an_escape_and_an_empty_name_are_refused() {
        assert_eq!(
            deny_reason("../../../etc/passwd", "ws", "u1", &on()).as_deref(),
            Some(REASON_OUTSIDE_WORKSPACE)
        );
        assert_eq!(
            deny_reason("   ", "ws", "u1", &on()).as_deref(),
            Some(REASON_EMPTY_PATH)
        );
    }

    #[test]
    fn another_owners_workspace_is_refused_and_ones_own_is_not() {
        assert_eq!(
            deny_reason(
                "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee/secret",
                "u1",
                "u1",
                &on()
            )
            .as_deref(),
            Some(REASON_FOREIGN_WORKSPACE)
        );
        assert_eq!(deny_reason("ok.txt", "u1", "u1", &on()), None);
    }

    #[test]
    fn a_deny_glob_refuses_a_path_the_workspace_rules_admit() {
        let rc = RuntimeConstants {
            path_protection_enabled: true,
            path_protection_workspace_only: false,
            ..RuntimeConstants::default()
        };
        assert_eq!(
            deny_reason("keys/id.pem", "u1", "u1", &rc).as_deref(),
            Some(REASON_PROTECTED_PATH)
        );
        assert_eq!(
            deny_reason("/etc/passwd", "u1", "u1", &rc).as_deref(),
            Some(REASON_PROTECTED_PATH)
        );
        assert_eq!(deny_reason("notes.md", "u1", "u1", &rc), None);
    }

    #[test]
    fn only_the_filesystem_looking_tokens_come_out_of_a_command() {
        assert_eq!(paths_in_command("cat /etc/passwd"), vec!["/etc/passwd"]);
        assert_eq!(
            paths_in_command("cat ../../../etc/shadow"),
            vec!["../../../etc/shadow"]
        );
        assert!(paths_in_command("curl https://example.com/x").is_empty());
        assert!(paths_in_command("echo hello").is_empty());
        assert_eq!(paths_in_command("cat 'a/b' | wc -l"), vec!["a/b"]);
        assert!(paths_in_command("ls --color=auto").is_empty());
    }

    #[test]
    fn a_path_naming_its_owner_is_never_foreign() {
        assert!(!foreign_user_path("u1/notes.md", "u1"));
        assert!(foreign_user_path(
            "aaaaaaaa-bbbb-cccc/secret",
            "u1"
        ));
        assert!(foreign_user_path("usr-other/x", "u1"));
        assert!(!foreign_user_path("short/x", "u1"));
    }
}
