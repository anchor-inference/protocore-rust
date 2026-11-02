// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Driving a large file to completion when the model will not finish it.
//!
//! The dominant failure on a weak model at a small per-call output cap is
//! non-convergence: it writes one header, often truncated, then inspects the
//! file with non-mutating calls or narrates, never appending or sealing, until
//! the turn cap. Both obvious recoveries fail. "Discard and redo" re-truncates
//! and spirals; "the file is safe on disk, continue" reads to the model as
//! "task done", so it stops producing.
//!
//! What works is for the runtime to drive completion:
//!
//! * a stall detector keyed to turns since the last BYTE-ADDING mutation —
//!   not to a count of appends and not to the narration path, both of which
//!   the header-then-idle shape walks straight past;
//! * on a stall below the plausible-complete floor, force an append;
//! * on a plateau, or a stall at or above the floor, force a seal;
//! * never a seal on an empty or below-floor file, which is the edge that
//!   costs the most when it is wrong;
//! * every branch bounded by per-run forced-round caps, so the driver can
//!   never spin.
//!
//! Everything here is pure: it reads and updates the per-run counters the
//! engine persists and returns a decision. The loop performs the forced-tool
//! wiring and the message injection. With the feature off every entry point is
//! a no-op, so behaviour is identical to a build without the driver.

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::runtime_constants::RuntimeConstants;

/// The runtime's own chunkable file-write tools.
///
/// The stall detector keys on the bytes THESE tools report. A per-tenant
/// flagged content tool drives the truncation-recovery wording, but its
/// append-resume byte semantics are its own, so it is not tracked here.
pub const BYTE_MUTATION_TOOLS: [&str; 2] = ["Write", "AppendFile"];

/// The tool that seals an in-flight artifact.
///
/// Named here because the wind-down has to keep it on an otherwise emptied
/// tool surface: a run cut short while a long file is being written has that
/// file on disk unsealed, and removing the only tool able to close it would
/// throw the work away in the name of stopping cleanly.
pub const FINALIZE_FILE_TOOL_NAME: &str = "FinalizeFile";

/// The engine attribute carrying the tool the driver wants next.
///
/// A within-loop hint, consumed and cleared by the stream builder, and
/// deliberately not persisted: a crash before the stream merely re-derives the
/// stall from the counters that are.
pub const FORCE_NEXT_TOOL_ATTR: &str = "_longfile_force_next_tool";

/// The transient per-turn flag saying a byte-adding mutation landed.
///
/// Set when a result reports bytes, read and cleared at the turn boundary so
/// the stall clock advances exactly once per turn.
pub const TURN_ADDED_BYTES_ATTR: &str = "_longfile_turn_added_bytes";

/// The two tools the driver may force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForcedTool {
    AppendFile,
    FinalizeFile,
}

impl ForcedTool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppendFile => "AppendFile",
            Self::FinalizeFile => "FinalizeFile",
        }
    }
}

/// The per-run convergence counters, as the engine persists them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConvergenceState {
    pub active_path: Option<String>,
    pub active_file_bytes: i64,
    pub active_file_lines: i64,
    pub last_mutation_truncated: bool,
    pub finalized: bool,
    pub mutation_deltas: Vec<i64>,
    pub truncated_paths: Vec<String>,
    pub appends_per_path: IndexMap<String, i64>,
    pub turns_since_last_byte_adding_mutation: i64,
    pub forced_appends: i64,
    pub forced_finalizes: i64,
}

/// Read a strictly positive integer field off a result payload.
///
/// A boolean is not a count, however willing the language is to treat it as
/// one, and a non-positive reading is the absence of production rather than a
/// small amount of it.
pub fn int_field(payload: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    match payload.get(key) {
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
            let value = number.as_i64()?;
            if value > 0 { Some(value) } else { None }
        }
        _ => None,
    }
}

/// Parse a write result into the delta, the running total and the line count.
///
/// A write overwrites, so its reported bytes are both the delta and the new
/// total, and it carries no line count — the caller derives that from the
/// content it was given. An append reports its own delta, and reports the
/// total and the line count when it has them.
///
/// Nothing here can fail loudly: a parse failure is treated as "no bytes",
/// which advances the stall counter, and that is the safe direction — drive
/// more production, never a premature seal.
pub fn parse_byte_result(
    tool_name: &str,
    content: &str,
) -> Option<(i64, Option<i64>, Option<i64>)> {
    if !BYTE_MUTATION_TOOLS.contains(&tool_name) {
        return None;
    }
    let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(content) else {
        return None;
    };
    if tool_name == "Write" {
        let written = int_field(&payload, "bytes_written")?;
        return Some((written, Some(written), None));
    }
    let appended = int_field(&payload, "bytes_appended")?;
    Some((
        appended,
        int_field(&payload, "bytes_total"),
        int_field(&payload, "line_count_total"),
    ))
}

/// Resolve a file path from a call's arguments.
///
/// Accepts the canonical spelling and the alias the write tools take, because
/// the model reaches for either.
pub fn resolve_path_from_args(args: &IndexMap<String, Value>) -> Option<String> {
    for key in ["path", "file_path"] {
        if let Some(Value::String(text)) = args.get(key)
            && !text.is_empty()
        {
            return Some(text.clone());
        }
    }
    None
}

/// The full-file line count after a byte-adding mutation.
///
/// An append reports the cumulative count directly. A write overwrites, so its
/// count is the line count of the content it was handed. With neither
/// available the prior count is kept rather than a wrong one reported.
pub fn resolve_file_lines(
    tool_name: &str,
    args: &IndexMap<String, Value>,
    reported_lines: Option<i64>,
    fallback: i64,
) -> i64 {
    if let Some(lines) = reported_lines {
        return lines;
    }
    if tool_name == "Write"
        && let Some(Value::String(content)) = args.get("content")
        && !content.is_empty()
    {
        return content.matches('\n').count() as i64 + 1;
    }
    fallback
}

/// What one tool result did to the convergence tracking.
///
/// A seal on the bound path stops the driver for the run. A write or an append
/// that reports bytes resets the stall clock, binds the active path on the
/// first one, records the delta for the plateau read, and clears the
/// truncated-tail flag — unless the caller says to keep it, which is what a
/// synthetic recovery does, because the write it dispatched is itself
/// recovering a truncated one and the tail is still mid-content.
///
/// A byte-adding write to a path OTHER than the bound one is ignored
/// completely: it never touches the tracked size, the deltas, the stall clock
/// or the per-turn flag. Otherwise a run writing a small side-note corrupts
/// the tracked size for the real artifact, and a false stall or plateau fires
/// a forced action on a file that never needed one.
///
/// The same per-path discipline applies to the seal. A voluntary seal of a
/// small side file while the truncation-latched artifact is still in flight
/// must not flip the run-global latch, or the driver and the end-of-run seal
/// both go inert and the real artifact ends unconverged and unsealed.
///
/// Returns whether this result added bytes, so the caller can set the
/// per-turn flag.
pub fn observe_tool_result(
    state: &mut ConvergenceState,
    tool_name: &str,
    args: &IndexMap<String, Value>,
    content: &str,
    is_error: bool,
    keep_truncated: bool,
) -> bool {
    if is_error {
        return false;
    }
    if tool_name == FINALIZE_FILE_TOOL_NAME {
        if let Some(active) = state.active_path.clone()
            && resolve_path_from_args(args).as_deref() == Some(active.as_str())
        {
            state.finalized = true;
        }
        return false;
    }
    let Some((delta, reported_total, reported_lines)) = parse_byte_result(tool_name, content)
    else {
        return false;
    };
    let call_path = resolve_path_from_args(args);
    match (&state.active_path, &call_path) {
        (None, Some(path)) => state.active_path = Some(path.clone()),
        (Some(active), Some(path)) if active != path => return false,
        _ => {}
    }
    // The reported total is authoritative when present; an append that omits
    // it falls back to the running size plus the delta, never to the bare
    // delta, which would freeze the size counter.
    let total = reported_total.unwrap_or(state.active_file_bytes.saturating_add(delta));
    // A write overwrites, so its total stands alone; an append reports the
    // cumulative size. The comparison guards a malformed under-report.
    let floor = if tool_name == "AppendFile" {
        state.active_file_bytes
    } else {
        0
    };
    state.active_file_bytes = std::cmp::max(floor, total);
    state.active_file_lines =
        resolve_file_lines(tool_name, args, reported_lines, state.active_file_lines);
    state.mutation_deltas.push(delta);
    if !keep_truncated {
        state.last_mutation_truncated = false;
    }
    state.turns_since_last_byte_adding_mutation = 0;
    // Count EVERY successful append to the active path, forced or voluntary,
    // so the per-path breaker can cap a self-loop. A write is the file's
    // creation rather than an append, so it does not count.
    if tool_name == "AppendFile"
        && let Some(active) = state.active_path.clone()
    {
        *state.appends_per_path.entry(active).or_insert(0) += 1;
    }
    true
}

/// Mark the active file's tail mid-content and record the truncation latch.
///
/// Sets the tail flag so the file is treated as NOT plausibly complete however
/// many bytes are on disk — a truncated write ends inside a string — and adds
/// the path to the sticky latch that gates the whole driver. A file written
/// without a truncation is never in that set, so the driver is provably inert
/// on it, and unlike the transient tail flag the latch is never cleared by a
/// later clean append.
///
/// The active path is bound by the first bytes written, so in a multi-file run
/// a small clean file written first would bind it and a later genuinely
/// truncated large file would be ignored as off-path, and the driver would
/// never engage on the real target. A truncation therefore rebinds the active
/// path whenever the currently bound one has not itself truncated — it is a
/// clean side file, never a large file in progress — and resets the per-path
/// counters so the new artifact is tracked from scratch. That costs nothing,
/// because a rebind only ever happens on an actual truncation.
///
/// A path that could not be resolved only flips the transient tail flag: no
/// latch and no binding, because binding a placeholder would poison the
/// tracking.
pub fn note_truncated_mutation(state: &mut ConvergenceState, path: Option<&str>) {
    let Some(path) = path.filter(|text| !text.is_empty()) else {
        state.last_mutation_truncated = true;
        return;
    };
    match state.active_path.clone() {
        None => state.active_path = Some(path.to_string()),
        Some(current)
            if current != path && !state.truncated_paths.iter().any(|p| p == &current) =>
        {
            state.active_path = Some(path.to_string());
            state.active_file_bytes = 0;
            state.active_file_lines = 0;
            state.mutation_deltas.clear();
        }
        _ => {}
    }
    state.last_mutation_truncated = true;
    if !state.truncated_paths.iter().any(|p| p == path) {
        state.truncated_paths.push(path.to_string());
    }
}

/// Advance the stall clock for one completed turn.
///
/// A turn that added no bytes — narration only, or a non-mutating call —
/// advances the counter; one that added bytes has already reset it.
pub fn register_turn_byte_production(state: &mut ConvergenceState, added_bytes: bool) {
    if !added_bytes {
        state.turns_since_last_byte_adding_mutation += 1;
    }
}

/// The bytes currently written for the active artifact.
///
/// Read from the running counter the tool results feed. There is no direct
/// workspace read here, so the result payloads are the universal size signal:
/// no disk dependency and no host hook. Zero until the first bytes land.
pub fn active_file_bytes(state: &ConvergenceState) -> i64 {
    if state.active_path.is_none() {
        return 0;
    }
    std::cmp::max(0, state.active_file_bytes)
}

/// The fewest bytes a file may have and still be sealed by force.
///
/// Never below one, so an empty file can never be force-sealed.
pub fn finalize_floor(rc: &RuntimeConstants) -> i64 {
    let floor = rc.longfile_expected_floor_bytes as f64 * rc.longfile_min_finalize_fraction;
    std::cmp::max(1, floor as i64)
}

/// Whether the active file is large enough for a forced seal.
pub fn finalize_permitted(state: &ConvergenceState, rc: &RuntimeConstants) -> bool {
    active_file_bytes(state) >= finalize_floor(rc)
}

pub fn below_expected_floor(state: &ConvergenceState, rc: &RuntimeConstants) -> bool {
    active_file_bytes(state) < rc.longfile_expected_floor_bytes
}

/// Whether the file is plausibly finished.
///
/// Only when it is BOTH at or above the expected floor AND not sitting on a
/// truncated tail. This is the gate that separates "big" from "complete": a
/// big but truncated file is not done.
pub fn plausibly_complete(state: &ConvergenceState, rc: &RuntimeConstants) -> bool {
    !below_expected_floor(state, rc) && !state.last_mutation_truncated
}

/// Whether the body has stopped growing across the recent mutations.
///
/// Needs enough mutations to have a mean at all, and the most recent delta
/// below a fraction of that mean. Only meaningful once the file is plausibly
/// complete, which the caller checks.
pub fn plateau_reached(state: &ConvergenceState, rc: &RuntimeConstants) -> bool {
    let deltas = &state.mutation_deltas;
    if (deltas.len() as i64) < rc.longfile_plateau_min_mutations {
        return false;
    }
    // A validated snapshot asks for at least one mutation, so the list is not
    // empty here; a snapshot built by hand past validation gets "no plateau"
    // rather than a panic.
    let Some(&last) = deltas.last() else {
        return false;
    };
    // The deltas are byte counts a tool reported, so their sum is taken in
    // i128: the reference adds Python ints, which do not overflow.
    let mean = deltas.iter().map(|&d| i128::from(d)).sum::<i128>() as f64 / deltas.len() as f64;
    if mean <= 0.0 {
        return false;
    }
    (last as f64) < rc.longfile_plateau_delta_fraction * mean
}

/// Whether the bound path has had a truncation recorded this run.
///
/// The load-bearing gate. A file written without a truncation — an ordinary
/// small write, a conversation — is never in the set, so the driver is
/// provably inert on it.
pub fn active_path_truncation_seen(state: &ConvergenceState) -> bool {
    let Some(path) = state.active_path.as_ref() else {
        return false;
    };
    state.truncated_paths.iter().any(|other| other == path)
}

/// Whether the active path has hit the per-path append breaker.
///
/// The counter tallies every append to the path, forced and voluntary. When it
/// trips the DRIVER stops forcing appends and the loop takes its normal
/// terminal path; the model's own voluntary appends are not blocked here.
pub fn append_breaker_tripped(state: &ConvergenceState, rc: &RuntimeConstants) -> bool {
    let Some(path) = state.active_path.as_ref() else {
        return false;
    };
    state.appends_per_path.get(path).copied().unwrap_or(0) >= rc.longfile_max_appends_per_path
}

/// Whether the run has stalled with an artifact in flight.
///
/// A stall needs an active artifact with at least one byte on disk — a run
/// that started no file is not a large-file run — and needs the path to have
/// truncated. Below-floor and idle alone is never a stall: the driver only
/// engages on a file the model actually tried to produce large and got cut
/// off.
pub fn stall_detected(state: &ConvergenceState, rc: &RuntimeConstants) -> bool {
    if state.active_path.is_none() || active_file_bytes(state) <= 0 {
        return false;
    }
    if !active_path_truncation_seen(state) {
        return false;
    }
    state.turns_since_last_byte_adding_mutation >= rc.longfile_stall_turns
}

/// The tool to force on the next assistant stream, if any.
///
/// In order: a plateau on a complete file seals it; a file comfortably past
/// its floor whose forced appends are spent seals too, which is the terminal
/// driver the plateau cannot reach when forced appends keep truncating at the
/// cap; and a stall drives an append while the file is not plausibly complete,
/// or seals once it is — the model has stopped producing, and there is no
/// sense fighting it with endless appends.
///
/// The empty-file guard gates EVERY seal, so an empty or below-floor file is
/// never sealed. Nothing here mutates or charges anything: the caller commits
/// only when it actually issues the forced tool.
pub fn decide_next_forced_tool(
    state: &ConvergenceState,
    rc: &RuntimeConstants,
) -> Option<ForcedTool> {
    // Already sealed — never re-force anything on a file the model closed.
    if state.finalized {
        return None;
    }
    // No file in flight — a strong model that self-completes, or a run that
    // produced no file, never reaches a stall on a tracked artifact.
    if state.active_path.is_none() || active_file_bytes(state) <= 0 {
        return None;
    }
    if !active_path_truncation_seen(state) {
        return None;
    }

    let finalize_budget = state.forced_finalizes < rc.longfile_max_forced_finalizes;
    let append_budget = state.forced_appends < rc.longfile_max_forced_appends;
    let can_seal = finalize_budget && finalize_permitted(state, rc);

    if can_seal && plausibly_complete(state, rc) && plateau_reached(state, rc) {
        return Some(ForcedTool::FinalizeFile);
    }

    if can_seal
        && state.forced_appends >= rc.longfile_max_forced_appends
        && !plausibly_complete(state, rc)
    {
        return Some(ForcedTool::FinalizeFile);
    }

    if append_breaker_tripped(state, rc) {
        return can_seal.then_some(ForcedTool::FinalizeFile);
    }

    if !stall_detected(state, rc) {
        return None;
    }

    if !plausibly_complete(state, rc) && append_budget {
        return Some(ForcedTool::AppendFile);
    }

    // Plausibly complete, or the append budget is spent: force the seal, but
    // only where the guard permits it. Below floor with no append budget left
    // means no action at all — the loop takes its normal terminal path, and an
    // under-floor file is never sealed.
    can_seal.then_some(ForcedTool::FinalizeFile)
}

/// Whether there is an artifact worth sealing at the end of the run.
///
/// After a truncation the model often self-continues, producing appends with
/// steady progress — so no stall ever registers, the stall-keyed driver
/// correctly stays silent, and the run burns its whole turn budget ending
/// unsealed with a large, good file on disk. The forced seal on a stall or a
/// plateau covers the rest; this is the piece that seals at the end.
///
/// True when the runtime should grant one extra forced seal for a
/// complete-enough but unsealed truncation-gated file. Gated identically to
/// the driver's own seal so it introduces nothing new to tune, and pure: the
/// caller commits only when it issues the seal.
///
/// Two callers ask it, and they ask the same question. The voluntary-finish
/// seal dispatches a synthetic seal when the model ends the run with a file
/// still open; the wind-down keeps the sealing tool on an otherwise emptied
/// surface for the same reason.
pub fn terminal_seal_required(state: &ConvergenceState, rc: &RuntimeConstants) -> bool {
    if !active_path_truncation_seen(state) {
        return false;
    }
    if state.finalized {
        return false;
    }
    if !finalize_permitted(state, rc) {
        return false;
    }
    state.forced_finalizes < rc.longfile_max_forced_finalizes
}

/// Charge one forced append against the per-run budget.
///
/// Resets the stall clock, which is safe here: the clock was already advanced
/// for the just-completed turn earlier in the same iteration, so this only
/// grants the upcoming forced turn a fresh window and never swallows an
/// unaccounted stall turn.
pub fn commit_forced_append(state: &mut ConvergenceState) {
    state.forced_appends += 1;
    state.turns_since_last_byte_adding_mutation = 0;
}

/// Charge one forced seal against the per-run budget.
pub fn commit_forced_finalize(state: &mut ConvergenceState) {
    state.forced_finalizes += 1;
}

/// The known placeholders a continue message may name.
pub const CONTINUE_MESSAGE_FIELDS: [&str; 5] = [
    "path",
    "file_bytes",
    "file_lines",
    "expected_floor_bytes",
    "tail",
];

/// Substitute the placeholders in one continue message.
///
/// A tenant-overridable message may carry a placeholder this runtime does not
/// know — a typo for one it does. Refusing the whole message for that would
/// surface as a run-terminal error the generic catch-all swallows, and the run
/// would terminate instead of converging. An unknown name is therefore
/// rendered as its own literal text, so the typo is visible in the message
/// itself, and reported to the caller so an operator can see it.
///
/// Returns the rendered text and the unknown names it met, in the order it met
/// them.
pub fn render_continue_message(
    template: &str,
    fields: &IndexMap<String, String>,
) -> (String, Vec<String>) {
    let mut out = String::with_capacity(template.len());
    let mut unknown: Vec<String> = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return (out, unknown);
        };
        let name = &after[..close];
        match fields.get(name) {
            Some(value) => out.push_str(value),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
                if !unknown.iter().any(|seen| seen == name) {
                    unknown.push(name.to_string());
                }
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    (out, unknown)
}

/// The values a continue message may name, for one run's state.
pub fn continue_message_fields(
    state: &ConvergenceState,
    rc: &RuntimeConstants,
    tail: &str,
) -> IndexMap<String, String> {
    let mut fields: IndexMap<String, String> = IndexMap::new();
    fields.insert(
        "path".to_string(),
        state
            .active_path
            .clone()
            .unwrap_or_else(|| "the target file".to_string()),
    );
    fields.insert(
        "file_bytes".to_string(),
        active_file_bytes(state).to_string(),
    );
    fields.insert(
        "file_lines".to_string(),
        state.active_file_lines.to_string(),
    );
    fields.insert(
        "expected_floor_bytes".to_string(),
        rc.longfile_expected_floor_bytes.to_string(),
    );
    fields.insert("tail".to_string(), tail.to_string());
    fields
}

/// The last characters the model wrote to the active file.
///
/// There is no direct workspace read here, so the universal anchor is the
/// model's own most recent content mutation to the active path: its content
/// argument is exactly what was appended, so its tail tells the model where it
/// left off. An explicit path match is required — a block whose path cannot be
/// read is skipped rather than matched by default, because reading the tail
/// from an unknown write would hand the model the wrong continuation.
///
/// Empty when no such call is found. A chunked write compacts its body out of
/// the transcript, so the tail comes from the latest mutation that still
/// carries a real one, and a fully compacted transcript yields nothing — which
/// is acceptable, since the byte count and the directive remain.
pub fn active_file_tail(
    state: &ConvergenceState,
    chars: i64,
    calls: &[(String, IndexMap<String, Value>)],
) -> String {
    let Some(path) = state.active_path.as_ref() else {
        return String::new();
    };
    if chars <= 0 {
        return String::new();
    }
    for (name, args) in calls.iter().rev() {
        if !BYTE_MUTATION_TOOLS.contains(&name.as_str()) {
            continue;
        }
        if resolve_path_from_args(args).as_deref() != Some(path.as_str()) {
            continue;
        }
        if let Some(Value::String(content)) = args.get("content")
            && !content.is_empty()
        {
            let take = chars as usize;
            let count = content.chars().count();
            let skip = count.saturating_sub(take);
            return content.chars().skip(skip).collect();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc() -> RuntimeConstants {
        let mut rc = RuntimeConstants::default();
        rc.longfile_convergence_enabled = true;
        rc.longfile_stall_turns = 2;
        rc.longfile_max_forced_appends = 3;
        rc.longfile_max_forced_finalizes = 1;
        rc.longfile_expected_floor_bytes = 1000;
        rc.longfile_min_finalize_fraction = 0.5;
        rc.longfile_plateau_min_mutations = 3;
        rc.longfile_plateau_delta_fraction = 0.3;
        rc.longfile_max_appends_per_path = 10;
        rc.longfile_tail_anchor_chars = 20;
        rc
    }

    fn args(pairs: Vec<(&str, Value)>) -> IndexMap<String, Value> {
        pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    fn appended(bytes: i64, total: i64, lines: i64) -> String {
        format!(
            r#"{{"bytes_appended": {bytes}, "bytes_total": {total}, "line_count_total": {lines}}}"#
        )
    }

    #[test]
    fn a_snapshot_that_skipped_validation_reports_no_plateau_instead_of_panicking() {
        let mut rc = rc();
        rc.longfile_plateau_min_mutations = 0;
        assert!(rc.validate().is_err());
        assert!(!plateau_reached(&ConvergenceState::default(), &rc));
    }

    #[test]
    fn byte_counts_at_the_edge_of_the_range_do_not_overflow() {
        let rc = rc();
        let state = ConvergenceState {
            mutation_deltas: vec![i64::MAX, i64::MAX, 1],
            ..ConvergenceState::default()
        };
        assert!(plateau_reached(&state, &rc));
        let state = ConvergenceState {
            mutation_deltas: vec![i64::MAX, i64::MAX, i64::MAX],
            ..ConvergenceState::default()
        };
        assert!(!plateau_reached(&state, &rc));
    }

    #[test]
    fn a_write_reports_its_bytes_as_both_delta_and_total() {
        let parsed = parse_byte_result("Write", r#"{"bytes_written": 42}"#).expect("parsed");
        assert_eq!(parsed, (42, Some(42), None));
    }

    #[test]
    fn a_boolean_is_not_a_byte_count() {
        assert!(parse_byte_result("Write", r#"{"bytes_written": true}"#).is_none());
        assert!(parse_byte_result("Write", r#"{"bytes_written": 0}"#).is_none());
        assert!(parse_byte_result("Write", "not json").is_none());
        assert!(parse_byte_result("Read", r#"{"bytes_written": 5}"#).is_none());
    }

    #[test]
    fn an_append_without_a_total_falls_back_to_the_running_size() {
        let mut state = ConvergenceState::default();
        let call = args(vec![("path", Value::from("a.md"))]);
        observe_tool_result(
            &mut state,
            "Write",
            &call,
            r#"{"bytes_written": 100}"#,
            false,
            false,
        );
        observe_tool_result(
            &mut state,
            "AppendFile",
            &call,
            r#"{"bytes_appended": 50}"#,
            false,
            false,
        );
        assert_eq!(state.active_file_bytes, 150);
    }

    #[test]
    fn a_write_to_another_path_is_ignored_completely() {
        let mut state = ConvergenceState::default();
        let first = args(vec![("path", Value::from("big.md"))]);
        observe_tool_result(
            &mut state,
            "Write",
            &first,
            r#"{"bytes_written": 100}"#,
            false,
            false,
        );
        let side = args(vec![("path", Value::from("note.md"))]);
        let added = observe_tool_result(
            &mut state,
            "AppendFile",
            &side,
            &appended(5, 5, 1),
            false,
            false,
        );
        assert!(!added);
        assert_eq!(state.active_file_bytes, 100);
        assert_eq!(state.mutation_deltas, vec![100]);
    }

    #[test]
    fn a_seal_of_a_side_file_does_not_flip_the_run_latch() {
        let mut state = ConvergenceState {
            active_path: Some("big.md".to_string()),
            ..ConvergenceState::default()
        };
        observe_tool_result(
            &mut state,
            "FinalizeFile",
            &args(vec![("path", Value::from("note.md"))]),
            "{}",
            false,
            false,
        );
        assert!(!state.finalized);
        observe_tool_result(
            &mut state,
            "FinalizeFile",
            &args(vec![("path", Value::from("big.md"))]),
            "{}",
            false,
            false,
        );
        assert!(state.finalized);
    }

    #[test]
    fn a_write_derives_its_line_count_from_its_content() {
        let mut state = ConvergenceState::default();
        let call = args(vec![
            ("path", Value::from("a.md")),
            ("content", Value::from("one\ntwo\nthree")),
        ]);
        observe_tool_result(
            &mut state,
            "Write",
            &call,
            r#"{"bytes_written": 13}"#,
            false,
            false,
        );
        assert_eq!(state.active_file_lines, 3);
    }

    #[test]
    fn a_truncation_rebinds_off_a_clean_side_file() {
        let mut state = ConvergenceState::default();
        observe_tool_result(
            &mut state,
            "Write",
            &args(vec![("path", Value::from("note.md"))]),
            r#"{"bytes_written": 20}"#,
            false,
            false,
        );
        note_truncated_mutation(&mut state, Some("big.md"));
        assert_eq!(state.active_path.as_deref(), Some("big.md"));
        assert_eq!(state.active_file_bytes, 0);
        assert!(state.mutation_deltas.is_empty());
        assert!(state.truncated_paths.contains(&"big.md".to_string()));
    }

    #[test]
    fn an_unresolvable_path_only_flips_the_tail_flag() {
        let mut state = ConvergenceState::default();
        note_truncated_mutation(&mut state, None);
        assert!(state.last_mutation_truncated);
        assert!(state.active_path.is_none());
        assert!(state.truncated_paths.is_empty());
    }

    #[test]
    fn the_driver_is_inert_on_a_file_that_never_truncated() {
        let rc = rc();
        let mut state = ConvergenceState::default();
        observe_tool_result(
            &mut state,
            "Write",
            &args(vec![("path", Value::from("a.md"))]),
            r#"{"bytes_written": 5000}"#,
            false,
            false,
        );
        state.turns_since_last_byte_adding_mutation = 99;
        assert!(decide_next_forced_tool(&state, &rc).is_none());
        assert!(!terminal_seal_required(&state, &rc));
    }

    #[test]
    fn an_empty_file_is_never_force_sealed() {
        let rc = rc();
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            truncated_paths: vec!["a.md".to_string()],
            active_file_bytes: 0,
            turns_since_last_byte_adding_mutation: 99,
            ..ConvergenceState::default()
        };
        assert!(!finalize_permitted(&state, &rc));
        assert!(decide_next_forced_tool(&state, &rc).is_none());
        assert!(!terminal_seal_required(&state, &rc));
    }

    #[test]
    fn a_stall_below_the_floor_drives_an_append() {
        let rc = rc();
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            truncated_paths: vec!["a.md".to_string()],
            active_file_bytes: 100,
            last_mutation_truncated: true,
            turns_since_last_byte_adding_mutation: 2,
            ..ConvergenceState::default()
        };
        assert_eq!(
            decide_next_forced_tool(&state, &rc),
            Some(ForcedTool::AppendFile)
        );
    }

    #[test]
    fn a_plateau_on_a_complete_file_seals_it() {
        let rc = rc();
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            truncated_paths: vec!["a.md".to_string()],
            active_file_bytes: 5000,
            mutation_deltas: vec![1000, 1000, 10],
            ..ConvergenceState::default()
        };
        assert_eq!(
            decide_next_forced_tool(&state, &rc),
            Some(ForcedTool::FinalizeFile)
        );
    }

    #[test]
    fn a_spent_append_budget_past_the_floor_seals() {
        let rc = rc();
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            truncated_paths: vec!["a.md".to_string()],
            active_file_bytes: 5000,
            last_mutation_truncated: true,
            forced_appends: 3,
            ..ConvergenceState::default()
        };
        assert_eq!(
            decide_next_forced_tool(&state, &rc),
            Some(ForcedTool::FinalizeFile)
        );
    }

    #[test]
    fn the_per_path_breaker_stops_forcing_appends() {
        let rc = rc();
        let mut appends: IndexMap<String, i64> = IndexMap::new();
        appends.insert("a.md".to_string(), 10);
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            truncated_paths: vec!["a.md".to_string()],
            active_file_bytes: 100,
            last_mutation_truncated: true,
            appends_per_path: appends,
            turns_since_last_byte_adding_mutation: 99,
            ..ConvergenceState::default()
        };
        assert!(append_breaker_tripped(&state, &rc));
        // Below the seal floor and forbidden from appending: nothing at all.
        assert!(decide_next_forced_tool(&state, &rc).is_none());
    }

    #[test]
    fn a_sealed_file_stops_the_driver() {
        let rc = rc();
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            truncated_paths: vec!["a.md".to_string()],
            active_file_bytes: 5000,
            finalized: true,
            turns_since_last_byte_adding_mutation: 99,
            ..ConvergenceState::default()
        };
        assert!(decide_next_forced_tool(&state, &rc).is_none());
        assert!(!terminal_seal_required(&state, &rc));
    }

    #[test]
    fn the_end_of_run_seal_asks_for_a_complete_enough_unsealed_file() {
        let rc = rc();
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            truncated_paths: vec!["a.md".to_string()],
            active_file_bytes: 5000,
            ..ConvergenceState::default()
        };
        assert!(terminal_seal_required(&state, &rc));
    }

    #[test]
    fn the_stall_clock_advances_only_on_an_unproductive_turn() {
        let mut state = ConvergenceState::default();
        register_turn_byte_production(&mut state, false);
        register_turn_byte_production(&mut state, true);
        assert_eq!(state.turns_since_last_byte_adding_mutation, 1);
    }

    #[test]
    fn an_unknown_placeholder_renders_as_itself_and_is_reported() {
        let mut fields: IndexMap<String, String> = IndexMap::new();
        fields.insert("path".to_string(), "a.md".to_string());
        let (text, unknown) = render_continue_message("at {path} of {bytes}", &fields);
        assert_eq!(text, "at a.md of {bytes}");
        assert_eq!(unknown, vec!["bytes".to_string()]);
    }

    #[test]
    fn an_unclosed_placeholder_ships_the_message_as_written() {
        let fields: IndexMap<String, String> = IndexMap::new();
        let (text, unknown) = render_continue_message("open {path", &fields);
        assert_eq!(text, "open {path");
        assert!(unknown.is_empty());
    }

    #[test]
    fn the_tail_comes_from_the_last_write_to_the_active_path() {
        let state = ConvergenceState {
            active_path: Some("a.md".to_string()),
            ..ConvergenceState::default()
        };
        let calls = vec![
            (
                "Write".to_string(),
                args(vec![
                    ("path", Value::from("a.md")),
                    ("content", Value::from("first body")),
                ]),
            ),
            (
                "AppendFile".to_string(),
                args(vec![
                    ("path", Value::from("a.md")),
                    ("content", Value::from("second body")),
                ]),
            ),
            (
                "AppendFile".to_string(),
                args(vec![("content", Value::from("no path here"))]),
            ),
        ];
        assert_eq!(active_file_tail(&state, 6, &calls), "d body");
        assert_eq!(active_file_tail(&state, 0, &calls), "");
    }
}
