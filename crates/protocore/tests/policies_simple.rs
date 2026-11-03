// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The smaller turn policies, each branch on a fake run: cancellation,
//! terminal_tool_finish, repeat_guard, answer_floor, empty_completion,
//! longfile and compaction (`runtime/turn_policies/*.py` at the pin).

#[path = "policies/fake_state.rs"]
mod fake_state;
#[path = "policies/rig.rs"]
mod rig;
#[path = "policies/support.rs"]
mod support;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::turn_policy::{TurnCoordinate, TurnDirective};
use protocore::contracts::types::ToolCall;
use protocore::ports::PortError;
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::turn_policies::answer_floor::{AnswerFloorArgs, AnswerFloorPolicy};
use protocore::runtime::turn_policies::cancellation::CancellationPolicy;
use protocore::runtime::turn_policies::compaction::{
    CompactRequest, PerIterationCompactionPolicy, compactor,
};
use protocore::runtime::turn_policies::empty_completion::{
    EmptyCompletionGuardArgs, EmptyCompletionGuardPolicy,
};
use protocore::runtime::turn_policies::longfile::{LongFileConvergencePolicy, long_file_drive};
use protocore::runtime::turn_policies::repeat_guard::StreamLoopGuardPolicy;
use protocore::runtime::turn_policies::terminal_tool_finish::TerminalToolFinishPolicy;
use protocore::runtime::turn_policies::{EventSink, NativeTurnPolicy, PolicyStop};
use rig::*;
use serde_json::{Map, Value, json};

// ---- cancellation -----------------------------------------------------

#[test]
fn cancellation_is_consulted_at_the_checkpoint_only() {
    let rig = Rig::new();
    let policy = CancellationPolicy::new(source(&rig.log, "teardown"));
    assert_eq!(policy.name(), "cancellation");
    assert_eq!(policy.coordinates(), [TurnCoordinate::CancelCheckpoint]);
}

#[test]
fn cancellation_does_nothing_while_no_stop_was_asked() {
    let rig = Rig::new();
    let policy = CancellationPolicy::new(source(&rig.log, "teardown"));
    let turn = rig.turn(TurnCoordinate::CancelCheckpoint);
    assert!(rig.apply(&policy, &turn).is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
    assert!(rig.calls().is_empty());
}

#[test]
fn cancellation_runs_the_teardown_and_ends_the_turn_on_a_stop() {
    let rig = Rig::new();
    rig.run.with(|run| run.stop_requested = true);
    let policy = CancellationPolicy::new(source(&rig.log, "teardown"));
    let turn = rig.turn(TurnCoordinate::CancelCheckpoint);
    let events = rig.apply(&policy, &turn);
    assert_eq!(tags(&events), ["teardown"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "stop_requested");
}

#[test]
fn cancellation_leaves_the_outcome_alone_when_the_consumer_closed_during_teardown() {
    let rig = Rig::new();
    rig.run.with(|run| run.stop_requested = true);
    let policy = CancellationPolicy::new(source(&rig.log, "teardown"));
    let turn = rig.turn(TurnCoordinate::CancelCheckpoint);
    let result = block_on(policy.apply(&rig.cx, &turn, &mut ClosedSink));
    assert!(matches!(result, Err(PolicyStop::Closed)));
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

// ---- terminal_tool_finish --------------------------------------------

#[test]
fn terminal_tool_finish_pairs_then_seals_then_ends() {
    let rig = Rig::new();
    let policy = TerminalToolFinishPolicy::new(effect(&rig.log, "pair_orphans"));
    assert_eq!(policy.name(), "terminal_tool_finish");
    assert_eq!(policy.coordinates(), [TurnCoordinate::TerminalToolFinish]);
    let turn = rig.turn(TurnCoordinate::TerminalToolFinish);
    let events = rig.apply(&policy, &turn);
    assert!(events.is_empty());
    assert_eq!(rig.calls(), ["pair_orphans"]);
    assert_eq!(rig.run.calls(), ["transition_to:completed"]);
    assert_eq!(rig.run.with(|run| run.state), LoopState::Completed);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "terminal_tool_completed");
}

// ---- repeat_guard -----------------------------------------------------

fn call(id: &str) -> ToolCall {
    let mut call = ToolCall::new("Read", Map::new());
    call.id = id.to_owned();
    call
}

struct Guard {
    nudges: Cell<i64>,
    policy: StreamLoopGuardPolicy,
    rig: Rig,
}

fn guard(rc: LoopConstants, spent: i64) -> Guard {
    let rig = Rig::with_rc(rc);
    let nudges = cell(spent);
    let log = rig.log.clone();
    let blocked = log.clone();
    let policy = StreamLoopGuardPolicy::new(
        counter(&log, "nudges", &nudges),
        Arc::new(move |_, _, calls, spent| {
            note(&blocked, format!("block_identical:{}:{spent}", calls.len()));
            // The filter drops the call named `dup`.
            let (keep, drop): (Vec<_>, Vec<_>) = calls.iter().cloned().partition(|c| c.id != "dup");
            Ok((
                keep,
                drop.iter()
                    .map(|c| tag_event(&format!("blocked:{}", c.id)))
                    .collect(),
            ))
        }),
        {
            let log = log.clone();
            Arc::new(move |_, _, kind, nudge, stripped| {
                note(&log, format!("guard_event:{kind}:{nudge}:{stripped}"));
                Ok(tag_event(&format!("guard_event:{kind}:{nudge}")))
            })
        },
    );
    Guard {
        nudges,
        policy,
        rig,
    }
}

#[test]
fn the_loop_guard_without_a_repeat_only_filters_identical_calls() {
    let g = guard(LoopConstants::default(), 0);
    let mut turn = g.rig.turn(TurnCoordinate::StreamSettled);
    turn.pending_tool_calls = vec![call("a"), call("dup")];
    let events = g.rig.apply(&g.policy, &turn);
    assert_eq!(tags(&events), ["blocked:dup"]);
    assert_eq!(g.rig.calls(), ["nudges.read", "block_identical:2:0"]);
    let kept = outcome(&turn).tool_calls.unwrap();
    assert_eq!(
        kept.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["a"]
    );
}

#[test]
fn a_repeated_tail_charges_a_nudge_and_says_so_before_anything_else() {
    let g = guard(LoopConstants::default(), 0);
    let mut turn = g.rig.turn(TurnCoordinate::StreamSettled);
    turn.pending_tool_calls = vec![call("a")];
    turn.stream_repeat_guard = Some(Arc::new(|| Some(("stream_repeat".to_owned(), 42))));
    let events = g.rig.apply(&g.policy, &turn);
    assert_eq!(tags(&events), ["guard_event:stream_repeat:1"]);
    assert_eq!(
        g.rig.calls(),
        [
            "nudges.charge",
            "guard_event:stream_repeat:1:42",
            "nudges.read",
            "block_identical:1:1"
        ]
    );
    // Inside the bound the round keeps its calls.
    assert_eq!(outcome(&turn).tool_calls.unwrap().len(), 1);
}

#[test]
fn past_the_nudge_bound_the_round_keeps_its_prose_and_loses_its_calls() {
    let max = LoopConstants::default().loop_guard_nudge_max;
    let g = guard(LoopConstants::default(), max);
    let mut turn = g.rig.turn(TurnCoordinate::StreamSettled);
    turn.pending_tool_calls = vec![call("a"), call("b")];
    turn.stream_repeat_guard = Some(Arc::new(|| Some(("stream_repeat".to_owned(), 7))));
    g.rig.apply(&g.policy, &turn);
    assert_eq!(g.nudges.with(|n| *n), max + 1);
    assert!(
        g.rig
            .calls()
            .contains(&format!("block_identical:0:{}", max + 1))
    );
    assert_eq!(outcome(&turn).tool_calls, Some(Vec::new()));
}

#[test]
fn at_the_nudge_bound_exactly_the_calls_are_kept() {
    let max = LoopConstants::default().loop_guard_nudge_max;
    let g = guard(LoopConstants::default(), max - 1);
    let mut turn = g.rig.turn(TurnCoordinate::StreamSettled);
    turn.pending_tool_calls = vec![call("a")];
    turn.stream_repeat_guard = Some(Arc::new(|| Some(("stream_repeat".to_owned(), 7))));
    g.rig.apply(&g.policy, &turn);
    assert_eq!(outcome(&turn).tool_calls.unwrap().len(), 1);
}

#[test]
fn the_loop_guard_is_consulted_at_the_settled_stream() {
    let g = guard(LoopConstants::default(), 0);
    assert_eq!(g.policy.name(), "stream_loop_guard");
    assert_eq!(g.policy.coordinates(), [TurnCoordinate::StreamSettled]);
}

// ---- answer_floor -----------------------------------------------------

struct Floor {
    rig: Rig,
    applies: Cell<bool>,
    pointer: Cell<Option<(String, i64, i64)>>,
    attempt: Cell<i64>,
    policy: AnswerFloorPolicy,
}

fn floor(applies: bool, pointer: Option<(String, i64, i64)>) -> Floor {
    let rig = Rig::new();
    let log = rig.log.clone();
    let applies_cell = cell(applies);
    let pointer_cell = cell(pointer);
    let attempt = cell(0_i64);
    let policy = AnswerFloorPolicy::new(AnswerFloorArgs {
        applies: pred(&log, "applies", &applies_cell),
        pointer: {
            let (log, p) = (log.clone(), pointer_cell.clone());
            Arc::new(move |_, _| {
                note(&log, "pointer");
                Ok(p.with(|p| p.clone()))
            })
        },
        charge_pointer: {
            let (log, attempt) = (log.clone(), attempt.clone());
            Arc::new(move |_, _| {
                note(&log, "charge_pointer");
                Ok(attempt.with(|a| {
                    *a += 1;
                    *a
                }))
            })
        },
        release_pointer: effect(&log, "release_pointer"),
        spend_short_answer_repair: effect(&log, "spend_short_answer_repair"),
        append_repair: effect(&log, "append_repair"),
        log: {
            let log = log.clone();
            Arc::new(move |_, _, evidence, attempt| {
                note(
                    &log,
                    format!(
                        "log:{}:{attempt}",
                        evidence.map_or("short".to_owned(), |e| e.0.clone())
                    ),
                );
                Ok(())
            })
        },
        state_change: state_change(&log),
    });
    Floor {
        rig,
        applies: applies_cell,
        pointer: pointer_cell,
        attempt,
        policy,
    }
}

#[test]
fn the_floor_does_not_fire_and_releases_the_pointer_refusal() {
    let f = floor(false, None);
    let turn = f.rig.turn(TurnCoordinate::AnswerFloor);
    let events = f.rig.apply(&f.policy, &turn);
    assert!(events.is_empty());
    assert_eq!(f.rig.calls(), ["applies", "release_pointer"]);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
    assert_eq!(f.policy.name(), "answer_floor");
    assert_eq!(f.policy.coordinates(), [TurnCoordinate::AnswerFloor]);
}

#[test]
fn an_empty_repair_text_leaves_the_latch_unspent_and_releases_the_pointer() {
    let f = floor(true, None);
    // The fake has no `finalize_prose_gate_repair` text: give an empty one.
    f.rig.run.with(|run| {
        run.prompt_texts
            .push(("finalize_prose_gate_repair".to_owned(), String::new()))
    });
    let turn = f.rig.turn(TurnCoordinate::AnswerFloor);
    f.rig.apply(&f.policy, &turn);
    assert_eq!(f.rig.calls(), ["applies", "release_pointer"]);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
    assert_eq!(f.rig.run.with(|run| run.snapshots_persisted), 0);
}

#[test]
fn a_short_answer_spends_the_single_repair_and_restarts_the_turn() {
    let f = floor(true, None);
    f.rig.run.with(|run| {
        run.prompt_texts.push((
            "finalize_prose_gate_repair".to_owned(),
            "repair please".to_owned(),
        ))
    });
    let turn = f.rig.turn(TurnCoordinate::AnswerFloor);
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(
        f.rig.calls(),
        [
            "applies",
            "pointer",
            "spend_short_answer_repair",
            "append_repair",
            "log:short:0",
            "state_change:finalize_prose_gate_plain_stop_repair",
        ]
    );
    assert_eq!(f.rig.run.with(|run| run.snapshots_persisted), 1);
    assert_eq!(
        f.rig.run.with(|run| run.prompts[0].0.clone()),
        "finalize_prose_gate_repair"
    );
    assert_eq!(tags(&events).len(), 1);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.extra_turn && got.rebuild_context);
    assert_eq!(got.reason, "finalize_prose_gate_plain_stop_repair");
}

#[test]
fn a_pointer_answer_draws_on_its_own_budget_and_logs_the_evidence() {
    let f = floor(true, Some(("notes.md".to_owned(), 40, 9000)));
    f.rig.run.with(|run| {
        run.prompt_texts.push((
            "finalize_prose_gate_repair".to_owned(),
            "repair please".to_owned(),
        ))
    });
    let turn = f.rig.turn(TurnCoordinate::AnswerFloor);
    f.rig.apply(&f.policy, &turn);
    let calls = f.rig.calls();
    assert_eq!(
        &calls[..4],
        ["applies", "pointer", "charge_pointer", "append_repair"]
    );
    assert_eq!(calls[4], "log:notes.md:1");
    assert!(!calls.iter().any(|c| c == "spend_short_answer_repair"));
    assert_eq!(f.attempt.with(|a| *a), 1);
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
    let _ = (&f.applies, &f.pointer);
}

// ---- empty_completion -------------------------------------------------

struct Guarded {
    rig: Rig,
    terminal_result: Cell<bool>,
    final_answer: Cell<bool>,
    redrives: Cell<i64>,
    policy: EmptyCompletionGuardPolicy,
}

fn guarded(rc: LoopConstants, spent: i64) -> Guarded {
    let rig = Rig::with_rc(rc);
    let log = rig.log.clone();
    let terminal_result = cell(false);
    let final_answer = cell(false);
    let redrives = cell(spent);
    let policy = EmptyCompletionGuardPolicy::new(EmptyCompletionGuardArgs {
        has_terminal_tool_result: pred(&log, "has_terminal_tool_result", &terminal_result),
        has_final_answer: pred(&log, "has_final_answer", &final_answer),
        redrives_spent: {
            let (log, redrives) = (log.clone(), redrives.clone());
            Arc::new(move |_, _| {
                note(&log, "redrives_spent");
                Ok(redrives.with(|r| *r))
            })
        },
        charge_redrive: {
            let (log, redrives) = (log.clone(), redrives.clone());
            Arc::new(move |_, _| {
                note(&log, "charge_redrive");
                redrives.with(|r| *r += 1);
                Ok(())
            })
        },
        append_redrive_nudge: effect(&log, "append_redrive_nudge"),
        empty_terminal: source(&log, "empty_terminal"),
        voluntary_completion: source(&log, "voluntary_completion"),
        state_change: state_change(&log),
    });
    Guarded {
        rig,
        terminal_result,
        final_answer,
        redrives,
        policy,
    }
}

#[test]
fn the_empty_completion_guard_sits_at_both_finishes() {
    let g = guarded(LoopConstants::default(), 0);
    assert_eq!(g.policy.name(), "empty_completion_guard");
    assert_eq!(
        g.policy.coordinates(),
        [
            TurnCoordinate::VoluntaryFinish,
            TurnCoordinate::TerminalToolFinish
        ]
    );
}

#[test]
fn a_voluntary_finish_with_text_just_completes() {
    let g = guarded(LoopConstants::default(), 0);
    let mut turn = g.rig.turn(TurnCoordinate::VoluntaryFinish);
    turn.text_emitted = true;
    let events = g.rig.apply(&g.policy, &turn);
    assert_eq!(tags(&events), ["voluntary_completion"]);
    assert_eq!(g.rig.calls(), ["voluntary_completion"]);
}

#[test]
fn a_voluntary_finish_with_reasoning_only_just_completes() {
    let g = guarded(LoopConstants::default(), 0);
    let mut turn = g.rig.turn(TurnCoordinate::VoluntaryFinish);
    turn.reasoning_emitted = true;
    assert_eq!(
        tags(&g.rig.apply(&g.policy, &turn)),
        ["voluntary_completion"]
    );
}

#[test]
fn the_guard_off_completes_even_an_empty_finish() {
    let rc = LoopConstants {
        empty_completion_guard_enabled: false,
        ..LoopConstants::default()
    };
    let g = guarded(rc, 0);
    let turn = g.rig.turn(TurnCoordinate::VoluntaryFinish);
    assert_eq!(
        tags(&g.rig.apply(&g.policy, &turn)),
        ["voluntary_completion"]
    );
}

#[test]
fn an_empty_finish_with_a_terminal_result_or_an_answer_completes() {
    for which in ["terminal", "answer"] {
        let g = guarded(LoopConstants::default(), 0);
        if which == "terminal" {
            g.terminal_result.with(|f| *f = true);
        } else {
            g.final_answer.with(|f| *f = true);
        }
        let turn = g.rig.turn(TurnCoordinate::VoluntaryFinish);
        assert_eq!(
            tags(&g.rig.apply(&g.policy, &turn)),
            ["voluntary_completion"],
            "{which}"
        );
    }
}

#[test]
fn an_empty_finish_inside_the_budget_is_redriven() {
    let g = guarded(LoopConstants::default(), 0);
    let turn = g.rig.turn(TurnCoordinate::VoluntaryFinish);
    let events = g.rig.apply(&g.policy, &turn);
    assert_eq!(tags(&events), ["state_change:empty_completion_redrive"]);
    assert_eq!(
        g.rig.calls(),
        [
            "has_terminal_tool_result",
            "has_final_answer",
            "redrives_spent",
            "charge_redrive",
            "append_redrive_nudge",
            "state_change:empty_completion_redrive",
        ]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.extra_turn && got.rebuild_context);
    assert_eq!(got.reason, "empty_completion_redrive");
    assert_eq!(g.redrives.with(|r| *r), 1);
}

#[test]
fn an_empty_finish_past_the_budget_fails_loudly() {
    let max = LoopConstants::default().empty_completion_guard_max_redrives;
    let g = guarded(LoopConstants::default(), max);
    let turn = g.rig.turn(TurnCoordinate::VoluntaryFinish);
    let events = g.rig.apply(&g.policy, &turn);
    assert_eq!(tags(&events), ["empty_terminal"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "empty_completion_exhausted");
    assert!(!got.rebuild_context && !got.extra_turn);
}

#[test]
fn the_guard_only_judges_a_voluntary_finish() {
    let g = guarded(LoopConstants::default(), 0);
    let turn = g.rig.turn(TurnCoordinate::TerminalToolFinish);
    let events = g.rig.apply(&g.policy, &turn);
    assert_eq!(tags(&events), ["voluntary_completion"]);
    assert_eq!(g.rig.calls(), ["voluntary_completion"]);
}

// ---- longfile ---------------------------------------------------------

fn longfile(forced: bool) -> (Rig, LongFileConvergencePolicy) {
    let rig = Rig::new();
    let log = rig.log.clone();
    let drive_log = log.clone();
    let policy = LongFileConvergencePolicy::new(
        source(&log, "seal"),
        long_file_drive(move |_, _, out| {
            let log = drive_log.clone();
            Box::pin(async move {
                note(&log, "drive");
                out.emit(tag_event("drive")).await?;
                Ok(forced)
            })
        }),
    );
    (rig, policy)
}

#[test]
fn longfile_sits_at_the_turn_end_and_both_finishes() {
    let (_, policy) = longfile(false);
    assert_eq!(policy.name(), "longfile_convergence");
    assert_eq!(
        policy.coordinates(),
        [
            TurnCoordinate::TurnEnd,
            TurnCoordinate::VoluntaryFinish,
            TurnCoordinate::TerminalToolFinish
        ]
    );
}

#[test]
fn a_turn_end_without_a_forced_tool_changes_nothing() {
    let (rig, policy) = longfile(false);
    let turn = rig.turn(TurnCoordinate::TurnEnd);
    let events = rig.apply(&policy, &turn);
    assert_eq!(tags(&events), ["drive"]);
    assert_eq!(outcome(&turn), Default::default());
}

#[test]
fn a_forced_tool_is_granted_its_slot_and_restarts_a_turn_that_dispatched_nothing() {
    let (rig, policy) = longfile(true);
    let turn = rig.turn(TurnCoordinate::TurnEnd);
    rig.apply(&policy, &turn);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.extra_turn && got.rebuild_context);
    assert_eq!(got.reason, "longfile_forced");
}

#[test]
fn a_forced_tool_after_a_dispatching_round_leaves_the_restart_to_the_loop() {
    let (rig, policy) = longfile(true);
    let mut turn = rig.turn(TurnCoordinate::TurnEnd);
    turn.dispatched_tools = true;
    rig.apply(&policy, &turn);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::Proceed);
    assert!(got.extra_turn);
    assert!(!got.rebuild_context);
    assert_eq!(got.reason, "longfile_forced");
}

#[test]
fn a_finish_seals_before_anything_else_and_drives_nothing() {
    for coordinate in [
        TurnCoordinate::VoluntaryFinish,
        TurnCoordinate::TerminalToolFinish,
    ] {
        let (rig, policy) = longfile(true);
        let turn = rig.turn(coordinate);
        let events = rig.apply(&policy, &turn);
        assert_eq!(tags(&events), ["seal"]);
        assert_eq!(rig.calls(), ["seal"]);
        assert_eq!(outcome(&turn), Default::default());
    }
}

// ---- compaction -------------------------------------------------------

fn compaction_rc() -> LoopConstants {
    LoopConstants {
        compaction_per_iteration_enabled: true,
        ..LoopConstants::default()
    }
}

struct Compacting {
    rig: Rig,
    policy: PerIterationCompactionPolicy,
    prompt: Cell<i64>,
    /// `(tokens_before, tokens_after)` the pass reports; none: no event.
    report: Cell<Option<(Value, Value)>>,
}

fn compacting(rc: LoopConstants) -> Compacting {
    let rig = Rig::with_rc(rc);
    let log = rig.log.clone();
    let prompt = cell(1000_i64);
    let report: Cell<Option<(Value, Value)>> = cell(None);
    let policy = PerIterationCompactionPolicy::new(
        compactor({
            let (log, report) = (log.clone(), report.clone());
            move |_, _, request: CompactRequest<'_>, out| {
                let (log, report) = (log.clone(), report.clone());
                let (force, reason, protect) = (
                    request.force,
                    request.reason.to_owned(),
                    request.protect_tail_from_index,
                );
                Box::pin(async move {
                    note(&log, format!("compact:{force}:{reason}:{protect:?}"));
                    if let Some((before, after)) = report.with(|r| r.clone()) {
                        let mut payload = Map::new();
                        payload.insert("tokens_before".to_owned(), before);
                        payload.insert("tokens_after".to_owned(), after);
                        out.emit(protocore::ports::contract::TurnEvent::new(
                            EventType::CompactionCompleted,
                            "run-1",
                            payload,
                        ))
                        .await?;
                    }
                    Ok(())
                })
            }
        }),
        Arc::new(|history| Some(history.len() as i64 - 1)),
        {
            let prompt = prompt.clone();
            Arc::new(move |_, _| Ok(prompt.with(|p| *p)))
        },
    );
    Compacting {
        rig,
        policy,
        prompt,
        report,
    }
}

#[test]
fn compaction_sits_at_the_iteration_end() {
    let c = compacting(compaction_rc());
    assert_eq!(c.policy.name(), "per_iteration_compaction");
    assert_eq!(c.policy.coordinates(), [TurnCoordinate::IterationEnd]);
}

#[test]
fn compaction_off_does_nothing() {
    let c = compacting(LoopConstants {
        compaction_per_iteration_enabled: false,
        ..LoopConstants::default()
    });
    c.rig.run.with(|run| run.needs_compaction = true);
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert!(c.rig.calls().is_empty());
}

#[test]
fn compaction_is_not_opened_when_nothing_needs_it() {
    let c = compacting(compaction_rc());
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert!(c.rig.calls().is_empty());
}

#[test]
fn a_routine_pass_protects_the_batch_and_names_its_reason() {
    let c = compacting(compaction_rc());
    c.rig.run.with(|run| {
        run.needs_compaction = true;
        run.history
            .push(support::Shared::new(0).with(|_| fake_state::user("a")));
        run.history.push(fake_state::user("b"));
    });
    c.report.with(|r| *r = Some((json!(1000), json!(400))));
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(
        c.rig.calls(),
        ["compact:false:proactive_per_iteration:Some(1)"]
    );
    assert_eq!(events.len(), 1);
    // A pass that gained enough sets no backoff.
    assert_eq!(c.rig.run.with(|run| run.backoff_left), 0);
}

#[test]
fn an_emergency_pass_is_forced_and_never_sets_a_backoff() {
    let rc = LoopConstants {
        compaction_per_iteration_enabled: true,
        compaction_emergency_proactive_enabled: true,
        ..LoopConstants::default()
    };
    let c = compacting(rc);
    c.rig.run.with(|run| run.needs_emergency_compaction = true);
    c.report.with(|r| *r = Some((json!(1000), json!(999))));
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(
        c.rig.calls(),
        ["compact:true:proactive_per_iteration_emergency:Some(-1)"]
    );
    assert_eq!(c.rig.run.with(|run| run.backoff_left), 0);
}

#[test]
fn an_emergency_signal_is_ignored_while_its_switch_is_off() {
    let rc = LoopConstants {
        compaction_per_iteration_enabled: true,
        compaction_emergency_proactive_enabled: false,
        ..LoopConstants::default()
    };
    let c = compacting(rc);
    c.rig.run.with(|run| run.needs_emergency_compaction = true);
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert!(c.rig.calls().is_empty());
}

#[test]
fn a_pass_that_gained_too_little_arms_the_backoff() {
    let iterations = LoopConstants::default().compaction_no_gain_backoff_iterations;
    let c = compacting(compaction_rc());
    c.rig.run.with(|run| run.needs_compaction = true);
    c.report.with(|r| *r = Some((json!(1000), json!(990))));
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(
        c.rig
            .run
            .with(|run| (run.backoff_left, run.backoff_prompt_tokens)),
        (iterations, 990)
    );
}

#[test]
fn a_pass_with_no_tokens_before_arms_no_backoff() {
    let c = compacting(compaction_rc());
    c.rig.run.with(|run| run.needs_compaction = true);
    c.report.with(|r| *r = Some((json!(0), json!(0))));
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(c.rig.run.with(|run| run.backoff_left), 0);
}

#[test]
fn tokens_are_read_through_int_of_the_payload_or_zero() {
    let c = compacting(compaction_rc());
    c.rig.run.with(|run| run.needs_compaction = true);
    // null -> 0, "800" -> 800
    c.report.with(|r| *r = Some((json!("1000"), json!(null))));
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    // before=1000, after=0: a full gain, no backoff.
    assert_eq!(c.rig.run.with(|run| run.backoff_left), 0);
}

#[test]
fn an_unreadable_token_count_ends_the_pass_with_the_error_and_forwards_nothing() {
    let c = compacting(compaction_rc());
    c.rig.run.with(|run| run.needs_compaction = true);
    c.report.with(|r| *r = Some((json!("lots"), json!(1))));
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    let (result, events) = c.rig.consult(&c.policy, &turn);
    assert!(events.is_empty());
    match result {
        Err(PolicyStop::Port(error)) => assert!(error.is_instance("builtins.ValueError")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_backoff_counts_down_while_the_prompt_has_not_grown() {
    let c = compacting(compaction_rc());
    c.rig.run.with(|run| {
        run.backoff_left = 3;
        run.backoff_prompt_tokens = 1000;
        run.needs_compaction = true;
    });
    // 1000 < 1000 * (1 + growth ratio): the backoff holds.
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(c.rig.run.with(|run| run.backoff_left), 2);
    assert!(c.rig.calls().is_empty());
}

#[test]
fn the_backoff_is_cleared_once_the_prompt_grew_and_the_pass_may_run() {
    let ratio = LoopConstants::default().compaction_no_gain_backoff_growth_ratio;
    let c = compacting(compaction_rc());
    c.rig.run.with(|run| {
        run.backoff_left = 3;
        run.backoff_prompt_tokens = 1000;
        run.needs_compaction = true;
    });
    c.prompt.with(|p| *p = (1000.0 * (1.0 + ratio)) as i64 + 1);
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(c.rig.run.with(|run| run.backoff_left), 0);
    assert_eq!(c.rig.calls().len(), 1);
}

#[test]
fn an_emergency_pass_ignores_a_standing_backoff() {
    let rc = LoopConstants {
        compaction_per_iteration_enabled: true,
        compaction_emergency_proactive_enabled: true,
        ..LoopConstants::default()
    };
    let c = compacting(rc);
    c.rig.run.with(|run| {
        run.backoff_left = 5;
        run.needs_emergency_compaction = true;
    });
    let turn = c.rig.turn(TurnCoordinate::IterationEnd);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(c.rig.calls().len(), 1);
    assert_eq!(c.rig.run.with(|run| run.backoff_left), 5);
}

#[allow(dead_code)]
fn unused(_: &dyn EventSink, _: PortError, _: ToolCall) {}
