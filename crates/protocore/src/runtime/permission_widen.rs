// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/permission_widen.py @ 5e0f073.
//!
//! Session-scoped approval widening: a grant covers a command exactly, by
//! its program, or by a multiplexer's program and verb. Whitespace is
//! Python's (`str.strip()` / `str.split()` by the reference interpreter's
//! Unicode database, [`pystr`]).

use crate::contracts::runtime_constants::LoopConstants;
use crate::runtime::text_analysis::pystr;

/// `GrantKind = Literal["exact", "program", "multiplexer_verb"]`.
pub const GRANT_EXACT: &str = "exact";
/// A grant of a whole program.
pub const GRANT_PROGRAM: &str = "program";
/// A grant of one verb of a terminal multiplexer.
pub const GRANT_MULTIPLEXER_VERB: &str = "multiplexer_verb";

/// The characters of `_METACHAR` (`[|&;<>`$(){}]|&&|\|\|`): the two
/// alternatives after the class are made of class members, so a search
/// finds a match exactly when one of these is in the text.
const METACHARS: &[char] = &['|', '&', ';', '<', '>', '`', '$', '(', ')', '{', '}'];

/// One stored session grant. `kind` is kept as the string it was made with:
/// the dataclass does not check it, and [`grant_covers`] answers `false`
/// for a kind it does not know.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CommandGrant {
    /// What kind of grant it is.
    pub kind: String,
    /// What it grants (the program, the verb).
    pub value: String,
}

impl CommandGrant {
    /// A grant of `kind` for `value`.
    pub fn new(kind: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            value: value.into(),
        }
    }

    /// `CommandGrant.from_dict`: an unknown kind narrows to `exact`
    /// (`permission_widen.py:39-46`). `kind` and `value` are `str(...)` of
    /// what the row holds, defaulted to `"exact"` and `""`.
    pub fn from_parts(kind: Option<&str>, value: Option<&str>) -> Self {
        let kind = kind.unwrap_or(GRANT_EXACT);
        let narrowed = match kind {
            GRANT_PROGRAM => GRANT_PROGRAM,
            GRANT_MULTIPLEXER_VERB => GRANT_MULTIPLEXER_VERB,
            _ => GRANT_EXACT,
        };
        Self::new(narrowed, value.unwrap_or(""))
    }
}

/// An item of the engine's `session_grants` (`query_engine.py:1612`): a
/// grant, or what a snapshot carried that is not a row and travels as
/// itself (`_parse_run_continuity`, `:373-376`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionGrant {
    /// A grant.
    Grant(CommandGrant),
    /// Anything else, held and written back as it came.
    Value(serde_json::Value),
}

impl From<CommandGrant> for SessionGrant {
    fn from(grant: CommandGrant) -> Self {
        Self::Grant(grant)
    }
}

impl SessionGrant {
    /// The item as a snapshot writes it: a grant's `to_dict()`, anything
    /// else as itself (`:3457-3460`).
    pub fn to_row(&self) -> serde_json::Value {
        match self {
            Self::Grant(grant) => serde_json::json!({"kind": grant.kind, "value": grant.value}),
            Self::Value(value) => value.clone(),
        }
    }
}

/// Why a widening was refused (`apply_widen`'s `ValueError`).
pub const WIDENING_DISABLED: &str = "permission_widening_disabled";

/// `_ENV_ASSIGN` (`^[A-Za-z_][A-Za-z0-9_]*= `) or the inline
/// `^[A-Za-z_][A-Za-z0-9_]*=` the reference tries after it.
fn env_assign(first: &str, needs_space: bool) -> bool {
    let mut chars = first.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    let rest = chars.as_str();
    let ident_end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let after = &rest[ident_end..];
    if needs_space {
        after.starts_with("= ")
    } else {
        after.starts_with('=')
    }
}

/// `has_metachar_or_env(command)` (`permission_widen.py:50`).
pub fn has_metachar_or_env(command: &str) -> bool {
    let stripped = pystr::strip(command);
    if stripped.contains(METACHARS) {
        return true;
    }
    let first = pystr::split_whitespace(stripped).next().unwrap_or("");
    env_assign(first, true) || env_assign(first, false)
}

/// `preview_widen(command, rc)` (`permission_widen.py:58`): what a widen
/// button would store.
pub fn preview_widen(command: &str, rc: &LoopConstants) -> CommandGrant {
    preview_widen_with(command, &rc.permission_widening_multiplexer_verbs)
}

/// [`preview_widen`] with the multiplexer list (`rc.permission_widening_multiplexer_verbs`)
/// passed in.
pub fn preview_widen_with(command: &str, multiplexer_verbs: &str) -> CommandGrant {
    let parts: Vec<&str> = pystr::split_whitespace(pystr::strip(command)).collect();
    if parts.is_empty() || has_metachar_or_env(command) {
        return CommandGrant::new(GRANT_EXACT, pystr::strip(command));
    }
    let program = parts[0];
    let is_multiplexer = multiplexer_verbs
        .split(',')
        .map(pystr::strip)
        .any(|item| !item.is_empty() && item == program);
    if is_multiplexer && parts.len() >= 2 {
        return CommandGrant::new(GRANT_MULTIPLEXER_VERB, format!("{program} {}", parts[1]));
    }
    CommandGrant::new(GRANT_PROGRAM, program)
}

/// What a grant of kind `multiplexer_verb` whose value names fewer than two
/// words does: the reference indexes `want[0]` / `want[1]` and raises
/// `IndexError: list index out of range`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("list index out of range")]
pub struct GrantIndexError;

/// `grant_covers(grant, command)` (`permission_widen.py:75`).
pub fn grant_covers(grant: &CommandGrant, command: &str) -> Result<bool, GrantIndexError> {
    let text = pystr::strip(command);
    if grant.kind == GRANT_EXACT {
        return Ok(text == grant.value);
    }
    if has_metachar_or_env(text) {
        return Ok(false);
    }
    let parts: Vec<&str> = pystr::split_whitespace(text).collect();
    if parts.is_empty() {
        return Ok(false);
    }
    if grant.kind == GRANT_PROGRAM {
        return Ok(parts[0] == grant.value);
    }
    if grant.kind == GRANT_MULTIPLEXER_VERB {
        let want: Vec<&str> = pystr::split_whitespace(&grant.value).collect();
        // `len(parts) >= 2 and parts[0] == want[0] and parts[1] == want[1]`:
        // short-circuit order decides which index is reached.
        if parts.len() < 2 {
            return Ok(false);
        }
        let first = want.first().ok_or(GrantIndexError)?;
        if parts[0] != *first {
            return Ok(false);
        }
        let second = want.get(1).ok_or(GrantIndexError)?;
        return Ok(parts[1] == *second);
    }
    Ok(false)
}

/// `apply_widen(grants, command, *, kind, rc)` (`permission_widen.py:93`):
/// the grants with the stored one appended, or [`WIDENING_DISABLED`].
pub fn apply_widen(
    grants: &[CommandGrant],
    command: &str,
    kind: &str,
    rc: &LoopConstants,
) -> Result<Vec<CommandGrant>, &'static str> {
    apply_widen_with(
        grants,
        command,
        kind,
        rc.permission_widening_enabled,
        &rc.permission_widening_multiplexer_verbs,
    )
}

/// [`apply_widen`] with the two constants passed in.
pub fn apply_widen_with(
    grants: &[CommandGrant],
    command: &str,
    kind: &str,
    enabled: bool,
    multiplexer_verbs: &str,
) -> Result<Vec<CommandGrant>, &'static str> {
    if !enabled {
        return Err(WIDENING_DISABLED);
    }
    let stored = widened(command, kind, multiplexer_verbs);
    let mut out = grants.to_vec();
    out.push(stored);
    Ok(out)
}

/// The grant `apply_widen` appends.
pub fn widened(command: &str, kind: &str, multiplexer_verbs: &str) -> CommandGrant {
    let exact = || CommandGrant::new(GRANT_EXACT, pystr::strip(command));
    if kind == GRANT_EXACT {
        return exact();
    }
    let preview = preview_widen_with(command, multiplexer_verbs);
    if preview.kind == GRANT_EXACT {
        return preview;
    }
    if kind == preview.kind {
        preview
    } else {
        exact()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metachars_and_assignments() {
        assert!(has_metachar_or_env("ls | wc"));
        assert!(has_metachar_or_env("FOO=1 ls"));
        assert!(has_metachar_or_env("  A_1=x"));
        assert!(!has_metachar_or_env("ls -la"));
        assert!(!has_metachar_or_env("=x ls"));
        assert!(!has_metachar_or_env(""));
    }

    #[test]
    fn previews() {
        let verbs = "git, docker ,";
        assert_eq!(
            preview_widen_with("git status -s", verbs),
            CommandGrant::new("multiplexer_verb", "git status")
        );
        assert_eq!(
            preview_widen_with(" ls -la ", verbs),
            CommandGrant::new("program", "ls")
        );
        assert_eq!(
            preview_widen_with("git", verbs),
            CommandGrant::new("program", "git")
        );
        assert_eq!(
            preview_widen_with(" ls | x ", verbs),
            CommandGrant::new("exact", "ls | x")
        );
        assert_eq!(
            preview_widen_with("   ", verbs),
            CommandGrant::new("exact", "")
        );
    }

    #[test]
    fn covers() {
        let program = CommandGrant::new("program", "ls");
        assert_eq!(grant_covers(&program, " ls -la"), Ok(true));
        assert_eq!(grant_covers(&program, "ls; rm"), Ok(false));
        let verb = CommandGrant::new("multiplexer_verb", "git status");
        assert_eq!(grant_covers(&verb, "git status -s"), Ok(true));
        assert_eq!(grant_covers(&verb, "git"), Ok(false));
        let short = CommandGrant::new("multiplexer_verb", "git");
        assert_eq!(grant_covers(&short, "git log"), Err(GrantIndexError));
        assert_eq!(grant_covers(&short, "hg log"), Ok(false));
        let empty = CommandGrant::new("multiplexer_verb", "");
        assert_eq!(grant_covers(&empty, "git log"), Err(GrantIndexError));
        let other = CommandGrant::new("weird", "ls");
        assert_eq!(grant_covers(&other, "ls"), Ok(false));
        assert_eq!(
            grant_covers(&CommandGrant::new("exact", "ls -la"), " ls -la\n"),
            Ok(true)
        );
    }

    #[test]
    fn widening() {
        assert_eq!(
            widened(" git log ", "exact", "git"),
            CommandGrant::new("exact", "git log")
        );
        assert_eq!(
            widened("git log", "multiplexer_verb", "git"),
            CommandGrant::new("multiplexer_verb", "git log")
        );
        assert_eq!(
            widened("git log", "program", "git"),
            CommandGrant::new("exact", "git log")
        );
        assert_eq!(
            widened("a|b", "program", "git"),
            CommandGrant::new("exact", "a|b")
        );
        assert_eq!(
            apply_widen_with(&[], "ls", "program", false, ""),
            Err(WIDENING_DISABLED)
        );
    }
}
