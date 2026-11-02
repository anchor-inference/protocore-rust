// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Session-scoped background tasks: statuses, timeouts, wake, adopt, reap.
//!
//! The loop never holds a subprocess. A pool talks to a runner — a sandbox
//! worker in production, a test double in a suite — and everything here is
//! about what the pool decides, not about how a process is started.

use crate::contracts::runtime_constants::RuntimeConstants;

/// Where a background command can be in its life.
pub const STATUS_QUEUED: &str = "queued";
pub const STATUS_RUNNING: &str = "running";
pub const STATUS_SUCCEEDED: &str = "succeeded";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_TIMED_OUT: &str = "timed_out";
pub const STATUS_STOPPED: &str = "stopped";
pub const STATUS_ORPHANED: &str = "orphaned";

/// The statuses from which nothing more happens.
pub const TERMINAL_STATUSES: [&str; 5] = [
    STATUS_SUCCEEDED,
    STATUS_FAILED,
    STATUS_TIMED_OUT,
    STATUS_STOPPED,
    STATUS_ORPHANED,
];

/// What becomes of a foreground command that outlived its window.
pub const ADOPT_CONTINUE: &str = "continue";
pub const ADOPT_ADOPT: &str = "adopt";
pub const ADOPT_KILL_CANCEL: &str = "kill_cancel";
pub const ADOPT_KILL_POOL_FULL: &str = "kill_pool_full";
pub const ADOPT_KILL_DISABLED: &str = "kill_disabled";

pub const REASON_WORKER_DEAD: &str = "worker_dead";
pub const REASON_MISSING_HANDLE: &str = "missing_handle";
pub const REASON_REAP_IDENTITY_MISMATCH: &str = "reap_identity_mismatch";
pub const REASON_REAPED: &str = "reaped";
pub const REASON_STOPPED: &str = "stopped";

pub const ERROR_BACKGROUND_DISABLED: &str = "background_tasks_disabled";
pub const ERROR_POOL_FULL: &str = "background_pool_full";

/// True when a task is still in flight.
pub fn is_active(status: &str) -> bool {
    status == STATUS_QUEUED || status == STATUS_RUNNING
}

/// True when nothing more will happen to a task in this status.
pub fn is_terminal(status: &str) -> bool {
    TERMINAL_STATUSES.contains(&status)
}

/// Resolve the hard timeout; never past the configured ceiling.
///
/// An explicit request wins, an estimate is multiplied and floored, and a
/// command that says nothing gets the default. Whatever is chosen, the ceiling
/// is the ceiling — the point of it is that no caller can talk its way past it.
pub fn compute_hard_timeout_seconds(
    explicit: Option<i64>,
    expected_seconds: Option<i64>,
    rc: &RuntimeConstants,
) -> i64 {
    let chosen = match (explicit, expected_seconds) {
        (Some(explicit), _) if explicit > 0 => explicit,
        // Saturating: the result is capped at the ceiling below, so a product
        // past i64::MAX gives the ceiling, as the reference's ints do.
        (_, Some(expected)) if expected > 0 => expected
            .saturating_mul(rc.background_expected_timeout_multiplier)
            .max(rc.background_expected_timeout_floor_seconds),
        _ => rc.background_default_timeout_seconds,
    };
    chosen.min(rc.background_max_timeout_seconds)
}

/// True when asking for a wake is asking for something switched off.
pub fn notify_refused(enabled: bool, notify_on_finish: bool) -> bool {
    notify_on_finish && !enabled
}

/// How many of these tasks are still in flight.
pub fn running_count(statuses: &[String]) -> usize {
    statuses.iter().filter(|status| is_active(status)).count()
}

/// True when the session already has as many in flight as it may.
pub fn pool_is_full(statuses: &[String], rc: &RuntimeConstants) -> bool {
    running_count(statuses) as i64 >= rc.background_max_concurrent_per_session
}

/// Decide what becomes of a foreground command that outlived its window.
///
/// The order matters. A command still inside its window is left alone; one the
/// caller cancelled is killed whatever else is true, because adopting a
/// cancelled command would resurrect it; only then do the switches and the
/// pool's room get a say.
pub fn decide_foreground(
    background_enabled: bool,
    adopt_enabled: bool,
    elapsed_seconds: f64,
    timeout_seconds: f64,
    cancelled: bool,
    pool_full: bool,
) -> &'static str {
    if elapsed_seconds < timeout_seconds {
        return ADOPT_CONTINUE;
    }
    if cancelled {
        return ADOPT_KILL_CANCEL;
    }
    if !background_enabled || !adopt_enabled {
        return ADOPT_KILL_DISABLED;
    }
    if pool_full {
        return ADOPT_KILL_POOL_FULL;
    }
    ADOPT_ADOPT
}

/// What the model is shown when its command was adopted rather than killed.
///
/// The notice comes FIRST and the captured output last, so a long tail cannot
/// push the one sentence that matters out of the budget — and the model is
/// told in as many words not to run the command again with a bigger timeout,
/// which is what it does otherwise.
pub fn adopt_notice(task_id: &str, output_so_far: &str, rc: &RuntimeConstants) -> String {
    let notice = format!(
        "Command still running after {}s. It was NOT cancelled: it now runs as \
background task {task_id}. Do NOT run this command again with a larger timeout.",
        rc.bash_foreground_timeout_seconds
    );
    let room = (rc.tool_result_content_max_chars - notice.chars().count() as i64 - 2).max(0);
    if room == 0 {
        return notice;
    }
    let room = room as usize;
    let total = output_so_far.chars().count();
    let tail: String = output_so_far
        .chars()
        .skip(total.saturating_sub(room))
        .collect();
    if tail.is_empty() {
        return notice;
    }
    format!("{notice}\n\n{tail}")
}

/// Whether a task on the named worker should now read as orphaned.
///
/// Only a task still in flight: one that already finished on that worker
/// finished, and rewriting its status would lose the outcome.
pub fn orphaned_by_worker_death(worker_id: &str, status: &str, dead_worker_id: &str) -> bool {
    worker_id == dead_worker_id && is_active(status)
}

/// Refuse to signal a reused pid that is no longer our process group.
///
/// A pid on its own proves nothing — the number is handed out again the moment
/// the process is reaped, and the next holder is somebody else's work. The
/// start token is what makes the identity, and both have to agree.
pub fn reap_is_safe(
    recorded_pid: Option<i64>,
    recorded_start_token: &str,
    live_pid: Option<i64>,
    live_start_token: &str,
) -> bool {
    let (Some(recorded), Some(live)) = (recorded_pid, live_pid) else {
        return false;
    };
    if recorded != live {
        return false;
    }
    !recorded_start_token.is_empty() && recorded_start_token == live_start_token
}

/// Which finished tasks share one wake turn, or none at all.
///
/// A process on its way down wakes nobody, and a session that has spent its
/// wakes is done waking: one runaway task finishing in a loop must not be able
/// to keep a session awake indefinitely.
pub fn collect_wake(
    finished: &[(String, bool)],
    shutting_down: bool,
    wakes_used: i64,
    rc: &RuntimeConstants,
) -> Vec<String> {
    if shutting_down || wakes_used >= rc.background_max_wakes_per_session {
        return Vec::new();
    }
    finished
        .iter()
        .filter(|(_, notify)| *notify)
        .map(|(id, _)| id.clone())
        .collect()
}

/// Keep the last of the output, measured in bytes.
///
/// A bound of zero keeps EVERYTHING rather than nothing: the tail is taken by
/// counting back from the end, and counting back zero from the end is the
/// whole string. That is the reference's own reading and it is the difference
/// between a clip and a truncation to nothing.
pub fn clip_output(raw: &str, rc: &RuntimeConstants) -> String {
    let limit = rc.background_output_buffer_bytes;
    let encoded = raw.as_bytes();
    if encoded.len() as i64 <= limit {
        return raw.to_string();
    }
    let start = if limit > 0 {
        encoded.len().saturating_sub(limit as usize)
    } else if limit == 0 {
        // Counting back zero from the end is the whole string, not none of it.
        0
    } else {
        // A negative bound counts from the front instead, dropping that many
        // leading bytes.
        usize::try_from(limit.unsigned_abs())
            .unwrap_or(usize::MAX)
            .min(encoded.len())
    };
    String::from_utf8_lossy(&encoded[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc() -> RuntimeConstants {
        RuntimeConstants::default()
    }

    #[test]
    fn a_product_past_the_range_is_held_at_the_ceiling() {
        let rc = RuntimeConstants {
            background_expected_timeout_multiplier: i64::MAX,
            ..rc()
        };
        assert_eq!(
            compute_hard_timeout_seconds(None, Some(3), &rc),
            rc.background_max_timeout_seconds
        );
    }

    #[test]
    fn an_explicit_timeout_wins_and_the_ceiling_still_holds() {
        let rc = rc();
        assert_eq!(compute_hard_timeout_seconds(Some(10), Some(100), &rc), 10);
        assert_eq!(
            compute_hard_timeout_seconds(Some(99_999), None, &rc),
            rc.background_max_timeout_seconds
        );
        assert_eq!(compute_hard_timeout_seconds(Some(0), None, &rc), 900);
        assert_eq!(compute_hard_timeout_seconds(Some(-5), None, &rc), 900);
    }

    #[test]
    fn an_estimate_is_multiplied_and_floored() {
        let rc = rc();
        assert_eq!(
            compute_hard_timeout_seconds(None, Some(20), &rc),
            (20 * rc.background_expected_timeout_multiplier)
                .max(rc.background_expected_timeout_floor_seconds)
        );
        assert_eq!(
            compute_hard_timeout_seconds(None, Some(1), &rc),
            rc.background_expected_timeout_floor_seconds
        );
        assert_eq!(
            compute_hard_timeout_seconds(None, None, &rc),
            rc.background_default_timeout_seconds
        );
    }

    #[test]
    fn a_wake_asked_for_with_the_feature_off_is_refused() {
        assert!(notify_refused(false, true));
        assert!(!notify_refused(false, false));
        assert!(!notify_refused(true, true));
    }

    #[test]
    fn only_a_task_in_flight_counts_against_the_pool() {
        let statuses: Vec<String> = ["queued", "running", "succeeded", "stopped"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(running_count(&statuses), 2);
        assert!(!pool_is_full(&statuses, &rc()));
        let full: Vec<String> = std::iter::repeat_n("running".to_string(), 4).collect();
        assert!(pool_is_full(&full, &rc()));
    }

    #[test]
    fn a_cancelled_command_is_killed_whatever_else_is_true() {
        assert_eq!(
            decide_foreground(true, true, 1.0, 30.0, true, false),
            ADOPT_CONTINUE
        );
        assert_eq!(
            decide_foreground(true, true, 30.0, 30.0, true, false),
            ADOPT_KILL_CANCEL
        );
        assert_eq!(
            decide_foreground(false, true, 31.0, 30.0, false, false),
            ADOPT_KILL_DISABLED
        );
        assert_eq!(
            decide_foreground(true, false, 31.0, 30.0, false, false),
            ADOPT_KILL_DISABLED
        );
        assert_eq!(
            decide_foreground(true, true, 31.0, 30.0, false, true),
            ADOPT_KILL_POOL_FULL
        );
        assert_eq!(
            decide_foreground(true, true, 31.0, 30.0, false, false),
            ADOPT_ADOPT
        );
    }

    #[test]
    fn the_notice_survives_however_long_the_output_is() {
        let rc = rc();
        let notice = adopt_notice("bg_1", &"x".repeat(100_000), &rc);
        assert!(notice.starts_with("Command still running after 30s."));
        assert!(notice.contains("bg_1"));
        assert_eq!(
            notice.chars().count() as i64,
            rc.tool_result_content_max_chars
        );
        assert_eq!(adopt_notice("bg_1", "", &rc).lines().count(), 1);
    }

    #[test]
    fn a_notice_with_no_room_left_carries_no_output() {
        let rc = RuntimeConstants {
            tool_result_content_max_chars: 10,
            ..RuntimeConstants::default()
        };
        let notice = adopt_notice("bg_1", "tail", &rc);
        assert!(!notice.contains("tail"));
    }

    #[test]
    fn a_dead_worker_orphans_only_what_was_still_running() {
        assert!(orphaned_by_worker_death("w1", "running", "w1"));
        assert!(orphaned_by_worker_death("w1", "queued", "w1"));
        assert!(!orphaned_by_worker_death("w1", "succeeded", "w1"));
        assert!(!orphaned_by_worker_death("w2", "running", "w1"));
    }

    #[test]
    fn a_pid_on_its_own_is_not_an_identity() {
        assert!(reap_is_safe(Some(10), "st", Some(10), "st"));
        assert!(!reap_is_safe(None, "st", Some(10), "st"));
        assert!(!reap_is_safe(Some(10), "st", None, "st"));
        assert!(!reap_is_safe(Some(10), "st", Some(11), "st"));
        assert!(!reap_is_safe(Some(10), "", Some(10), ""));
        assert!(!reap_is_safe(Some(10), "st", Some(10), "other"));
    }

    #[test]
    fn a_session_that_has_spent_its_wakes_wakes_nobody() {
        let rc = rc();
        let finished = vec![
            ("a".to_string(), true),
            ("b".to_string(), false),
            ("c".to_string(), true),
        ];
        assert_eq!(
            collect_wake(&finished, false, 0, &rc),
            vec!["a".to_string(), "c".to_string()]
        );
        assert!(collect_wake(&finished, true, 0, &rc).is_empty());
        assert!(
            collect_wake(&finished, false, rc.background_max_wakes_per_session, &rc).is_empty()
        );
    }

    #[test]
    fn the_output_bound_keeps_the_tail_and_a_zero_bound_keeps_it_all() {
        let rc = RuntimeConstants {
            background_output_buffer_bytes: 4,
            ..RuntimeConstants::default()
        };
        assert_eq!(clip_output("abcdefgh", &rc), "efgh");
        assert_eq!(clip_output("abc", &rc), "abc");
        let none = RuntimeConstants {
            background_output_buffer_bytes: 0,
            ..RuntimeConstants::default()
        };
        assert_eq!(clip_output("abcdefgh", &none), "abcdefgh");
    }

    #[test]
    fn a_bound_that_cuts_a_character_in_half_replaces_it() {
        let rc = RuntimeConstants {
            background_output_buffer_bytes: 3,
            ..RuntimeConstants::default()
        };
        // Each of these is two bytes, so a three-byte tail starts mid-character.
        assert_eq!(clip_output("привет", &rc), "\u{fffd}т");
    }

    #[test]
    fn a_status_knows_whether_anything_more_will_happen() {
        assert!(is_active(STATUS_QUEUED));
        assert!(is_active(STATUS_RUNNING));
        assert!(!is_active(STATUS_SUCCEEDED));
        assert!(is_terminal(STATUS_ORPHANED));
        assert!(!is_terminal(STATUS_RUNNING));
    }
}
