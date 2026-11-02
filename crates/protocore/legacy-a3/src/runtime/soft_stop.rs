// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The one wind-down: how a run that must stop early still delivers an answer.
//!
//! Every bound a run can hit — the tool-call budget, the turn cap, the output
//! budget, a wall-clock deadline, an upstream that stopped answering — used to
//! end somewhere different, on its own flag, with its own semantics, and only
//! one of them actually stopped anything.
//!
//! This is the single answer, and the shape of it is the point:
//!
//! 1. **Say so.** A message goes into the transcript telling the model the
//!    budget is spent and the run is closing.
//! 2. **Take the tools away.** Not advise — REMOVE. The surface the model is
//!    shown on the next turn is the terminal tool and nothing else, plus the
//!    artifact sealer while an artifact is open. That is why the withdrawal is
//!    applied last of all: it has to beat the pinned floor, the discovery pins
//!    and the retrieval clip, every one of which exists to keep tools visible.
//!    An instruction not to use a tool is a request; an absent schema is an
//!    answer.
//! 3. **Make it write.** The prose gate already refuses a terminal call that is
//!    not preceded by a real answer, and the wind-down does not bypass it.
//! 4. **Let it finish.** The terminal tool runs and the run ends, completed
//!    when an answer was produced.
//!
//! Every step is observable, so "the soft stop fired" is a thing a log can be
//! asked about rather than inferred from an agent's behaviour.

use std::collections::HashSet;

use crate::contracts::tool_registry::ToolVisibilityPolicy;

/// The metadata value on the wind-down notification.
///
/// Marks the message as the runtime's words rather than the model's, so it
/// cannot be mistaken for an answer by the predicates that ask whether the run
/// produced one.
pub const SYNTHETIC_RECOVERY_SOFT_STOP: &str = "soft_stop";

// ---- causes ---------------------------------------------------------------
//
// What ran out. Carried on every event the wind-down emits and stored on the
// engine, so a run that ended in a soft stop says which bound it hit rather
// than only that it hit one.

pub const CAUSE_TOOL_CALL_BUDGET: &str = "tool_call_budget";
pub const CAUSE_MAX_TURNS: &str = "max_turns";
pub const CAUSE_OUTPUT_TOKEN_BUDGET: &str = "output_token_budget";
pub const CAUSE_DEADLINE: &str = "deadline";
pub const CAUSE_PROVIDER_ERROR: &str = "provider_error";

pub const CAUSES: [&str; 5] = [
    CAUSE_TOOL_CALL_BUDGET,
    CAUSE_MAX_TURNS,
    CAUSE_OUTPUT_TOKEN_BUDGET,
    CAUSE_DEADLINE,
    CAUSE_PROVIDER_ERROR,
];

// ---- stages ---------------------------------------------------------------

pub const STAGE_NONE: &str = "";
pub const STAGE_NOTIFIED: &str = "notified";
pub const STAGE_WITHDRAWN: &str = "tools_withdrawn";
pub const STAGE_FINALIZED: &str = "finalized";

pub const REASON_NOTIFIED: &str = "soft_stop_notified";
pub const REASON_WITHDRAWN: &str = "soft_stop_tools_withdrawn";
pub const REASON_FINALIZED: &str = "soft_stop_finalized";

/// The stop reason a run the wind-down closed carries.
///
/// Distinct from a turn cap and from an error because it describes something
/// neither does: the run hit a bound, was told to stop, and stopped on purpose
/// — with an answer if the model wrote one. Reporting it as a turn cap scores a
/// deliberate finish as a resource overrun; reporting it as an ordinary end
/// hides that the run was cut short.
pub const STOP_REASON: &str = "soft_stop";

/// True once the surface has been narrowed to the terminal tool.
///
/// Read by the engine's effective policy, which is the single place every
/// surface computation and every dispatch permission check passes through — so
/// this one flag governs what the model is SHOWN and what it is allowed to RUN,
/// and the two cannot drift apart.
pub fn tools_withdrawn(stage: &str) -> bool {
    stage == STAGE_WITHDRAWN || stage == STAGE_FINALIZED
}

/// A name no registered tool can have, used to say "no tools" out loud.
///
/// A visibility policy reads an EMPTY visible set as "no whitelist, everything
/// is visible" — the opposite of what a withdrawal means. A run with no
/// terminal tool configured ends by writing prose and stopping, so narrowing it
/// to nothing is exactly right and has to be expressible. This sentinel is what
/// makes the whitelist non-empty while matching nothing.
pub const NO_TOOL_SENTINEL: &str = "\u{0}protocore.no-tool";

/// Narrow a policy to `allowed` — the last word on the tool surface.
///
/// Applied AFTER the pinned floor, the discovery pins and the execution
/// profile, because each of those is a mechanism for keeping a tool visible and
/// the withdrawal has to outrank all of them. An empty `allowed` narrows to
/// NOTHING rather than to everything.
pub fn restricted_policy(
    policy: &ToolVisibilityPolicy,
    allowed: &HashSet<String>,
) -> ToolVisibilityPolicy {
    let whitelist: HashSet<String> = if allowed.is_empty() {
        [NO_TOOL_SENTINEL.to_string()].into_iter().collect()
    } else {
        allowed.clone()
    };
    ToolVisibilityPolicy {
        visible: whitelist,
        blocked: policy.blocked.clone(),
        pinned: policy.pinned.intersection(allowed).cloned().collect(),
        forced_pinned: policy
            .forced_pinned
            .intersection(allowed)
            .cloned()
            .collect(),
    }
}

/// The notification the transcript carries, or nothing when none is configured.
pub fn notification_text(template: &str, cause_name: &str) -> String {
    if template.is_empty() {
        return String::new();
    }
    template.replace("{cause}", cause_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_withdrawal_shows_only_the_allowed_names() {
        let policy = ToolVisibilityPolicy {
            visible: names(&["Read", "Write", "Answer"]),
            blocked: names(&["Bash"]),
            pinned: names(&["Read", "Answer"]),
            forced_pinned: names(&["Read", "Answer"]),
        };
        let narrowed = restricted_policy(&policy, &names(&["Answer"]));
        assert_eq!(narrowed.visible, names(&["Answer"]));
        assert_eq!(narrowed.pinned, names(&["Answer"]));
        assert_eq!(narrowed.forced_pinned, names(&["Answer"]));
        assert_eq!(narrowed.blocked, names(&["Bash"]));
    }

    #[test]
    fn narrowing_to_nothing_is_said_out_loud() {
        let narrowed = restricted_policy(&ToolVisibilityPolicy::default(), &HashSet::new());
        assert_eq!(narrowed.visible, names(&[NO_TOOL_SENTINEL]));
        assert!(narrowed.pinned.is_empty());
    }

    #[test]
    fn the_stage_decides_whether_the_tools_are_gone() {
        assert!(!tools_withdrawn(STAGE_NONE));
        assert!(!tools_withdrawn(STAGE_NOTIFIED));
        assert!(tools_withdrawn(STAGE_WITHDRAWN));
        assert!(tools_withdrawn(STAGE_FINALIZED));
    }

    #[test]
    fn the_notice_names_the_bound_that_was_reached() {
        assert_eq!(notification_text("", CAUSE_DEADLINE), "");
        assert_eq!(
            notification_text("stopping: {cause}", CAUSE_DEADLINE),
            "stopping: deadline"
        );
    }
}
