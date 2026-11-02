// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tools a run MUST call before it may answer.
//!
//! A run may carry an ordered list of obligations. While one is outstanding
//! the turn loop names its tool as the forced choice on the request, which the
//! provider adapter turns into a native `tool_choice`. Asking the model in the
//! system prompt to search before it answers produces a tendency; this
//! produces a property.
//!
//! Not to be confused with the per-tool dependency graph, despite the
//! near-identical name. That one BLOCKS a tool the model chose; this one
//! FORCES a tool the model did not. The two never interact.
//!
//! Three facts shape everything here:
//!
//! * A forced choice names exactly one tool per request, so entries can only
//!   be satisfied in sequence. Progress is an index into the list, never a set
//!   of satisfied names — a repeated tool has to be forced again the second
//!   time it appears.
//! * A forced choice may only name a tool the request actually advertises;
//!   naming an unadvertised one makes the provider reject the whole request.
//!   A per-turn surface can still be clipped, so "could not be forced" counts
//!   as a spent attempt rather than a silent skip.
//! * Only a SUCCESSFUL call satisfies a count — a tool that errored did not
//!   run. A voluntary success counts exactly as much as a forced one: the
//!   contract is that the tool ran, not that the runtime coerced it.
//!
//! Attempts are bounded, so a tool that can never succeed cannot loop the run.
//! On exhaustion the run fails naming the tool and its last error: a caller
//! who asked for a precondition and did not get one has been lied to, so the
//! run never quietly continues without it.

use crate::contracts::types::ToolPrecondition;

/// The snapshot-persisted counters one run keeps for its obligations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub index: i64,
    pub calls: i64,
    pub attempts: i64,
    pub last_error: Option<String>,
}

/// The outstanding entry, or nothing when there is none.
///
/// Nothing covers both "this run has no obligations" and "every one is
/// satisfied". To the loop those are the same state: force nothing, and the
/// whole tool surface is the agent's again.
pub fn current_entry<'a>(
    entries: &'a [ToolPrecondition],
    progress: &Progress,
) -> Option<&'a ToolPrecondition> {
    if progress.index < 0 {
        return entries.first();
    }
    entries.get(progress.index as usize)
}

/// The tool to force on this turn, or nothing to force nothing.
pub fn outstanding_tool(entries: &[ToolPrecondition], progress: &Progress) -> Option<String> {
    current_entry(entries, progress).map(|entry| entry.tool.clone())
}

/// Clip retained error text to the bound before it is kept on the run.
///
/// A tool result is unbounded, and this string travels on the run's terminal
/// error frame and into every snapshot after it.
pub fn clip_error(error: &str, max_chars: i64) -> String {
    let text = error.trim();
    let limit = usize::try_from(max_chars).unwrap_or(0);
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

/// Spend one attempt on the current entry.
///
/// Called once per assistant stream the entry drives, whether its tool was
/// forced onto the request or could not be. The charge lands BEFORE the stream
/// rather than after its result, because the turn that matters most for the
/// bound is the one where the model ignores the forced choice and returns no
/// call at all: there is no result to observe, and without a charge here the
/// run would force forever.
///
/// A successful call resets the counter, so what is bounded is the run of
/// consecutive unproductive turns for one entry — an entry asking for several
/// calls is never starved by its own successes.
pub fn charge_attempt(
    entries: &[ToolPrecondition],
    progress: &mut Progress,
    error: Option<&str>,
    error_max_chars: i64,
) {
    if current_entry(entries, progress).is_none() {
        return;
    }
    progress.attempts += 1;
    if let Some(error) = error.filter(|text| !text.is_empty()) {
        progress.last_error = Some(clip_error(error, error_max_chars));
    }
}

/// Fold one tool result into the progress.
///
/// Only a result for the current entry's tool matters; whatever else the model
/// called alongside it is neither progress nor failure. A success advances the
/// entry and clears the attempt counter; an error leaves progress untouched
/// and is retained so an exhaustion failure can name it.
pub fn observe_tool_result(
    entries: &[ToolPrecondition],
    progress: &mut Progress,
    tool_name: &str,
    content: &str,
    is_error: bool,
    error_max_chars: i64,
) {
    let Some(entry) = current_entry(entries, progress) else {
        return;
    };
    if tool_name != entry.tool {
        return;
    }
    if is_error {
        progress.last_error = Some(clip_error(content, error_max_chars));
        return;
    }
    let wanted = entry.calls;
    progress.calls += 1;
    progress.attempts = 0;
    progress.last_error = None;
    if progress.calls >= wanted {
        // Satisfied — advance with a fresh budget. When this was the last
        // entry the index runs past the end of the list, and from then on
        // nothing is forced again for the rest of the run.
        progress.index += 1;
        progress.calls = 0;
    }
}

/// Whether the current entry has burnt its whole attempt budget.
pub fn is_exhausted(entries: &[ToolPrecondition], progress: &Progress, max_attempts: i64) -> bool {
    if current_entry(entries, progress).is_none() {
        return false;
    }
    progress.attempts >= max_attempts
}

/// Why an exhausted entry failed, naming the tool and its last error.
///
/// Reads the CURRENT entry, so it is only meaningful while the entry is
/// exhausted.
pub fn failure_message(entries: &[ToolPrecondition], progress: &Progress) -> String {
    let Some(entry) = current_entry(entries, progress) else {
        return "tool precondition unsatisfied".to_string();
    };
    let detail = match progress.last_error.as_deref().filter(|e| !e.is_empty()) {
        Some(error) => format!("last error: {error}"),
        None => "the tool was never called successfully and reported no error".to_string(),
    };
    format!(
        "tool precondition '{}' was not satisfied after {} forced attempt(s) ({} of {} successful call(s)); {detail}",
        entry.tool, progress.attempts, progress.calls, entry.calls
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tool: &str, calls: i64) -> ToolPrecondition {
        ToolPrecondition {
            tool: tool.to_string(),
            calls,
        }
    }

    #[test]
    fn a_run_without_obligations_forces_nothing() {
        let progress = Progress::default();
        assert!(outstanding_tool(&[], &progress).is_none());
        assert!(!is_exhausted(&[], &progress, 1));
    }

    #[test]
    fn a_count_needs_that_many_successes() {
        let entries = vec![entry("Search", 2)];
        let mut progress = Progress::default();
        observe_tool_result(&entries, &mut progress, "Search", "ok", false, 200);
        assert_eq!(
            outstanding_tool(&entries, &progress).as_deref(),
            Some("Search")
        );
        observe_tool_result(&entries, &mut progress, "Search", "ok", false, 200);
        assert!(outstanding_tool(&entries, &progress).is_none());
    }

    #[test]
    fn an_error_result_makes_no_progress_and_is_retained() {
        let entries = vec![entry("Search", 1)];
        let mut progress = Progress::default();
        observe_tool_result(&entries, &mut progress, "Search", "  boom  ", true, 200);
        assert_eq!(progress.calls, 0);
        assert_eq!(progress.last_error.as_deref(), Some("boom"));
        assert_eq!(
            outstanding_tool(&entries, &progress).as_deref(),
            Some("Search")
        );
    }

    #[test]
    fn another_tool_is_neither_progress_nor_failure() {
        let entries = vec![entry("Search", 1)];
        let mut progress = Progress::default();
        observe_tool_result(&entries, &mut progress, "Read", "ok", false, 200);
        assert_eq!(progress.calls, 0);
        assert!(progress.last_error.is_none());
    }

    #[test]
    fn the_list_is_a_sequence_so_a_repeat_is_forced_again() {
        let entries = vec![entry("A", 1), entry("B", 1), entry("A", 1)];
        let mut progress = Progress::default();
        observe_tool_result(&entries, &mut progress, "A", "ok", false, 200);
        assert_eq!(outstanding_tool(&entries, &progress).as_deref(), Some("B"));
        observe_tool_result(&entries, &mut progress, "B", "ok", false, 200);
        assert_eq!(outstanding_tool(&entries, &progress).as_deref(), Some("A"));
    }

    #[test]
    fn a_success_clears_the_attempt_budget() {
        let entries = vec![entry("Search", 2)];
        let mut progress = Progress::default();
        charge_attempt(&entries, &mut progress, None, 200);
        charge_attempt(&entries, &mut progress, None, 200);
        assert_eq!(progress.attempts, 2);
        observe_tool_result(&entries, &mut progress, "Search", "ok", false, 200);
        assert_eq!(progress.attempts, 0);
    }

    #[test]
    fn an_attempt_is_only_spent_while_an_entry_stands() {
        let mut progress = Progress::default();
        charge_attempt(&[], &mut progress, Some("nope"), 200);
        assert_eq!(progress.attempts, 0);
        assert!(progress.last_error.is_none());
    }

    #[test]
    fn exhaustion_names_the_tool_and_the_last_error() {
        let entries = vec![entry("Search", 1)];
        let mut progress = Progress::default();
        charge_attempt(&entries, &mut progress, Some("not advertised"), 200);
        charge_attempt(&entries, &mut progress, Some("not advertised"), 200);
        assert!(is_exhausted(&entries, &progress, 2));
        let message = failure_message(&entries, &progress);
        assert!(message.contains("'Search'"));
        assert!(message.contains("last error: not advertised"));
        assert!(message.contains("0 of 1 successful"));
    }

    #[test]
    fn exhaustion_without_an_error_says_so() {
        let entries = vec![entry("Search", 1)];
        let mut progress = Progress {
            attempts: 3,
            ..Progress::default()
        };
        let message = failure_message(&entries, &progress);
        assert!(message.contains("never called successfully"));
    }

    #[test]
    fn retained_error_text_is_clipped_to_the_bound() {
        let entries = vec![entry("Search", 1)];
        let mut progress = Progress::default();
        observe_tool_result(&entries, &mut progress, "Search", &"x".repeat(50), true, 10);
        assert_eq!(progress.last_error.as_deref(), Some("xxxxxxxxxx"));
    }
}
