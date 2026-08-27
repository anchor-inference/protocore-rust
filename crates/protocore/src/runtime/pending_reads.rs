// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Forced read-back of the files a tool result declares.
//!
//! A tool whose real output is FILES — a delegation that writes its findings
//! to disk, a job that renders an export — returns a short body naming the
//! paths it produced. Measured on a live stand, the caller then answers from
//! that one-line pointer: a leader handed two files holding dozens of sourced
//! findings answered with zero citations, and in another shape relayed "the
//! review has been saved to <path>" as its entire final answer, which for a
//! reader is an empty reply. The files were correct and complete; nobody
//! opened them.
//!
//! Asking for the read in the system prompt produces a tendency. This produces
//! a property. Any tool may name paths on its result meaning "the caller must
//! open these before it relies on this". While one of those paths is unread
//! the loop names the workspace read tool as the forced choice, so the caller
//! cannot emit a final answer until it has read them; the moment the last one
//! is read the gate stops forcing and the whole surface is the agent's again.
//!
//! Nothing is ever taken away. The mechanism engages on a signal the caller
//! produced, narrows the agent only while it owes a read, and releases itself
//! the instant the debt is paid.
//!
//! The metadata key is a general protocol, not a delegation feature: this
//! reads a list of strings and knows nothing about who produced it, which is
//! what lets it live here while the tool that populates it lives above.
//!
//! Bounded in three directions so it can never wedge a run: a path is forced
//! only until a bounded number of CONSECUTIVE forced turns have cleared
//! nothing; a released path is never forced again, so a tool that keeps
//! re-declaring an unreadable file cannot re-engage on it; and the pending set
//! is capped, so a tool returning a pathological list cannot grow the run's
//! record without limit.
//!
//! Every state the gate can be in leaves a line behind, because production
//! keeps warnings and nothing below them. The one that matters most is the
//! turn the gate wanted and could not take: it charges nothing and changes
//! nothing, so on the wire it is identical to a run in which no tool ever
//! declared a read-back, and the two need opposite fixes.

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::types::PENDING_READS_METADATA_KEY;

/// The tool the gate forces, and whose successful result releases a path.
///
/// One name, because a forced choice names exactly one tool per request and
/// the obligation is satisfied by reading: a search or a listing over the file
/// is a different act with a different result shape, and a caller that grepped
/// a report has still not read it.
pub const FORCED_TOOL_NAME: &str = "Read";

/// Resolve a file path from a call's arguments.
///
/// Both spellings are accepted because the read tool's canonical field is
/// `file_path` with `path` as a validation alias, and the model reaches for
/// either.
pub fn resolve_path_from_args(args: &IndexMap<String, Value>) -> Option<String> {
    for key in ["file_path", "path"] {
        if let Some(Value::String(text)) = args.get(key)
            && !text.is_empty()
        {
            return Some(text.clone());
        }
    }
    None
}

/// Normalise a path for comparison: forward separators, no leading `./`.
///
/// Deliberately not an absolute-path resolution: there is no workspace root
/// here, and the paths on the two sides of the comparison come from different
/// actors — the tool declares one, the model types the other into its call —
/// so resolving against the runtime's own directory would mean nothing.
pub fn normalise(path: &str) -> String {
    let mut text = path.trim().replace('\\', "/");
    while text.starts_with("./") {
        text = text[2..].to_string();
    }
    text.trim_end_matches('/').to_string()
}

/// Whether reading `read` satisfies a pending declaration of `declared`.
///
/// An exact match after normalisation, or one is the other with a directory
/// prefix in front. The prefix must end at a component boundary, so a declared
/// `a/audit.md` is NOT satisfied by reading `b/audit.md` — the loose
/// same-basename rule would call two different files the same one, which is
/// exactly the confusion the gate exists to prevent.
pub fn same_file(declared: &str, read: &str) -> bool {
    let left = normalise(declared);
    let right = normalise(read);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    left.ends_with(&format!("/{right}")) || right.ends_with(&format!("/{left}"))
}

/// The declared read-back paths carried on a tool result's metadata.
///
/// Tolerant by construction: the value crosses a tool boundary, so anything
/// that is not a list of non-empty strings is ignored rather than refused. A
/// malformed declaration must cost the run nothing — the alternative is a
/// third-party tool being able to fail a run by returning the wrong shape.
pub fn declared_paths(metadata: Option<&IndexMap<String, Value>>) -> Vec<String> {
    let Some(metadata) = metadata else {
        return Vec::new();
    };
    let Some(Value::Array(items)) = metadata.get(PENDING_READS_METADATA_KEY) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
            _ => None,
        })
        .collect()
}

/// Whether any of `seen` is the same file as `path`.
pub fn matches_any(seen: &[String], path: &str) -> bool {
    seen.iter().any(|other| same_file(path, other))
}

/// Whether the current pending set has burnt its whole attempt budget.
pub fn attempts_exhausted(forced_attempts: i64, max_forced_attempts: i64) -> bool {
    forced_attempts >= max_forced_attempts
}

/// The tool to force on this stream, or nothing to force nothing.
///
/// Non-mutating by design: the stream builder has to know whether the read
/// tool is on THIS turn's advertised surface before it commits to anything. A
/// forced choice naming an unadvertised tool makes the provider reject the
/// whole request, and a clipped surface can drop the read tool, so the caller
/// peeks, checks the surface, and only then charges an attempt. The pending
/// set is untouched either way, so a later stream whose surface does carry the
/// tool still forces it.
///
/// Nothing once the attempt budget is spent; the caller releases the gate
/// rather than forcing forever.
pub fn peek_forced_tool(
    enabled: bool,
    pending_count: usize,
    forced_attempts: i64,
    max_forced_attempts: i64,
) -> Option<&'static str> {
    if !enabled || pending_count == 0 {
        return None;
    }
    if attempts_exhausted(forced_attempts, max_forced_attempts) {
        return None;
    }
    Some(FORCED_TOOL_NAME)
}

/// The engaged state: which run, which attempt of how many, what is still owed.
pub fn forced_line(
    run_id: &str,
    attempt: i64,
    max_attempts: i64,
    pending: &[String],
) -> String {
    format!(
        "DIAG pending_reads.forced run={run_id} attempt={attempt}/{max_attempts} pending={} paths={}",
        pending.len(),
        pending.join(", ")
    )
}

/// The turn the gate wanted and could not take.
pub fn not_forced_line(
    run_id: &str,
    reason: &str,
    attempt: i64,
    max_attempts: i64,
    pending: &[String],
) -> String {
    format!(
        "DIAG pending_reads.not_forced run={run_id} reason={reason} attempt={attempt}/{max_attempts} pending={} paths={}",
        pending.len(),
        pending.join(", ")
    )
}

/// A declaration dropped because the pending set is already at its cap.
pub fn cap_reached_line(run_id: &str, cap: i64, dropped: &str) -> String {
    format!("DIAG pending_reads.cap_reached run={run_id} cap={cap} dropped={dropped}")
}

/// The released state, naming the files that were never opened.
pub fn release_exhausted_line(run_id: &str, attempts: i64, abandoned: &[String]) -> String {
    format!(
        "DIAG pending_reads.release_exhausted run={run_id} attempts={attempts} abandoned={}",
        abandoned.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(pairs: Vec<(&str, Value)>) -> IndexMap<String, Value> {
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect()
    }

    #[test]
    fn either_spelling_of_the_path_argument_resolves() {
        assert_eq!(
            resolve_path_from_args(&args(vec![("file_path", Value::from("a.md"))])).as_deref(),
            Some("a.md")
        );
        assert_eq!(
            resolve_path_from_args(&args(vec![("path", Value::from("b.md"))])).as_deref(),
            Some("b.md")
        );
        assert!(resolve_path_from_args(&args(vec![("path", Value::from(""))])).is_none());
        assert!(resolve_path_from_args(&args(vec![("path", Value::from(7))])).is_none());
    }

    #[test]
    fn normalisation_strips_the_leading_dot_and_the_trailing_slash() {
        assert_eq!(normalise("  ./a/b/  "), "a/b");
        assert_eq!(normalise(r"a\b"), "a/b");
    }

    #[test]
    fn a_directory_prefix_still_names_the_same_file() {
        assert!(same_file("reports/audit.md", "/workspace/reports/audit.md"));
        assert!(same_file("/workspace/reports/audit.md", "reports/audit.md"));
        assert!(same_file("a.md", "a.md"));
    }

    #[test]
    fn two_files_sharing_a_basename_are_not_the_same_file() {
        assert!(!same_file("a/audit.md", "b/audit.md"));
        assert!(!same_file("", "a.md"));
    }

    #[test]
    fn a_malformed_declaration_costs_the_run_nothing() {
        let mut metadata: IndexMap<String, Value> = IndexMap::new();
        metadata.insert(PENDING_READS_METADATA_KEY.to_string(), Value::from("a.md"));
        assert!(declared_paths(Some(&metadata)).is_empty());
        assert!(declared_paths(None).is_empty());
    }

    #[test]
    fn a_declaration_keeps_only_the_non_empty_strings() {
        let mut metadata: IndexMap<String, Value> = IndexMap::new();
        metadata.insert(
            PENDING_READS_METADATA_KEY.to_string(),
            serde_json::json!([" a.md ", "", 7, "b.md"]),
        );
        assert_eq!(
            declared_paths(Some(&metadata)),
            vec!["a.md".to_string(), "b.md".to_string()]
        );
    }

    #[test]
    fn the_gate_forces_only_while_it_can_still_pay() {
        assert_eq!(peek_forced_tool(true, 2, 0, 3), Some(FORCED_TOOL_NAME));
        assert_eq!(peek_forced_tool(true, 2, 3, 3), None);
        assert_eq!(peek_forced_tool(true, 0, 0, 3), None);
        assert_eq!(peek_forced_tool(false, 2, 0, 3), None);
    }

    #[test]
    fn every_diagnostic_names_the_run_and_the_state() {
        let pending = vec!["a.md".to_string(), "b.md".to_string()];
        let forced = forced_line("r1", 1, 3, &pending);
        assert!(forced.starts_with("DIAG pending_reads.forced "));
        assert!(forced.contains("run=r1"));
        assert!(forced.contains("attempt=1/3"));
        assert!(forced.contains("pending=2"));
        assert!(forced.contains("a.md, b.md"));

        let quiet = not_forced_line("r1", "tool_not_on_surface", 0, 3, &pending);
        assert!(quiet.starts_with("DIAG pending_reads.not_forced "));
        assert!(quiet.contains("reason=tool_not_on_surface"));
        assert!(quiet.contains("attempt=0/3"));

        assert!(
            cap_reached_line("r1", 4, "c.md")
                .starts_with("DIAG pending_reads.cap_reached ")
        );
        let released = release_exhausted_line("r1", 2, &pending);
        assert!(released.starts_with("DIAG pending_reads.release_exhausted "));
        assert!(released.contains("abandoned=a.md, b.md"));
    }
}
