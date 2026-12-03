// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `run_ceilings` and `empty_model_turn` (`runtime/turn_policies/*.py` at the
//! pin), each branch on a fake run.

#[path = "policies/fake_state.rs"]
pub mod fake_state;
#[path = "policies/rig.rs"]
pub mod rig;
#[path = "policies/support.rs"]
pub mod support;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::turn_policy::{STREAM_CUT_REASONING_ONLY, TurnCoordinate, TurnDirective};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::turn_policies::NativeTurnPolicy;
use protocore::runtime::turn_policies::empty_model_turn::{
    EmptyModelTurnArgs, EmptyModelTurnPolicy,
};
use protocore::runtime::turn_policies::run_ceilings::{RunCeilingsArgs, RunCeilingsPolicy};
use rig::*;

// ---- run_ceilings -----------------------------------------------------

struct Ceilings {
    rig: Rig,
    tool_budget: Cell<bool>,
    deadline: Cell<bool>,
    terminal_result: Cell<bool>,
    final_answer: Cell<bool>,
    wind: Cell<Vec<String>>,
    precondition: Cell<bool>,
    armed: Cell<bool>,
    finalize: Cell<Option<String>>,
    policy: RunCeilingsPolicy,
}

fn ceilings(rc: LoopConstants) -> Ceilings {
    let rig = Rig::with_rc(rc);
    let log = rig.log.clone();
    let (tool_budget, deadline, terminal_result, final_answer) =
        (cell(false), cell(false), cell(false), cell(false));
    let (precondition, armed) = (cell(false), cell(false));
    let wind: Cell<Vec<String>> = cell(Vec::new());
    let finalize: Cell<Option<String>> = cell(None);
    let policy = RunCeilingsPolicy::new(RunCeilingsArgs {
        tool_call_budget_reached: pred(&log, "tool_call_budget_reached", &tool_budget),
        deadline_reached: pred(&log, "deadline_reached", &deadline),
        has_terminal_tool_result: pred(&log, "has_terminal_tool_result", &terminal_result),
        has_final_answer: pred(&log, "has_final_answer", &final_answer),
        enter_wind_down: wind_down(&log, &wind),
        wind_down_budget: wind_down_budget(&log, 3),
        llm_terminal: llm_terminal(&log),
        precondition_exhausted: pred(&log, "precondition_exhausted", &precondition),
        precondition_terminal: source(&log, "precondition_terminal"),
        wind_down_armed: pred(&log, "wind_down_armed", &armed),
        wind_down_finalize: {
            let (log, finalize) = (log.clone(), finalize.clone());
            Arc::new(move |_, _| {
                note(&log, "wind_down_finalize");
                Ok(finalize.with(|f| f.clone()).map(|t| tag_event(&t)))
            })
        },
        pair_orphans: effect(&log, "pair_orphans"),
        transition_event: {
            let log = log.clone();
            Arc::new(move |_, _, from, to, reason| {
                note(&log, format!("transition:{from:?}->{to:?}:{reason}"));
                Ok(tag_event(&format!("transition:{reason}")))
            })
        },
        message_stop: {
            let log = log.clone();
            Arc::new(move |_, _, stop| {
                note(&log, format!("message_stop:{stop}"));
                Ok(tag_event(&format!("message_stop:{stop}")))
            })
        },
        log_output_budget_exhausted: {
            let log = log.clone();
            Arc::new(move |_, _, spent, budget, idx| {
                note(&log, format!("log_output_budget:{spent}:{budget}:{idx}"));
                Ok(())
            })
        },
    });
    Ceilings {
        rig,
        tool_budget,
        deadline,
        terminal_result,
        final_answer,
        wind,
        precondition,
        armed,
        finalize,
        policy,
    }
}

fn budget_rc(budget: i64) -> LoopConstants {
    LoopConstants {
        run_max_output_tokens_budget: budget,
        ..LoopConstants::default()
    }
}

#[test]
fn run_ceilings_sits_at_the_turn_start_and_the_turn_budget() {
    let c = ceilings(LoopConstants::default());
    assert_eq!(c.policy.name(), "run_ceilings");
    assert_eq!(
        c.policy.coordinates(),
        [TurnCoordinate::TurnStart, TurnCoordinate::TurnBudget]
    );
}

#[test]
fn a_run_inside_every_bound_proceeds_untouched() {
    let c = ceilings(LoopConstants::default());
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
    assert_eq!(outcome(&turn), Default::default());
    assert_eq!(
        c.rig.calls(),
        ["tool_call_budget_reached", "precondition_exhausted"]
    );
}

#[test]
fn the_tool_call_budget_starts_the_wind_down_and_restarts_the_turn() {
    let c = ceilings(LoopConstants::default());
    c.tool_budget.with(|f| *f = true);
    c.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    assert_eq!(
        c.rig.calls()[..3],
        [
            "tool_call_budget_reached",
            "wind_down:tool_call_budget:-:-",
            "wind_down_budget:0"
        ]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert_eq!(got.turn_budget, Some(3));
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "tool_call_budget");
    assert_eq!(c.rig.run.with(|run| run.snapshots_persisted), 1);
}

#[test]
fn a_tool_budget_with_the_wind_down_unavailable_says_nothing_and_carries_on() {
    let c = ceilings(LoopConstants::default());
    c.tool_budget.with(|f| *f = true);
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    let events = c.rig.apply(&c.policy, &turn);
    assert!(events.is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
    assert_eq!(c.rig.run.with(|run| run.snapshots_persisted), 0);
    // Carries on to the later checks.
    assert!(c.rig.calls().contains(&"precondition_exhausted".to_owned()));
}

#[test]
fn a_zero_output_budget_disables_the_guard() {
    let c = ceilings(budget_rc(0));
    c.rig
        .run
        .with(|run| run.usage.add(0, 10_000, 0, 0).unwrap());
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn an_output_spend_at_the_budget_is_not_over_it() {
    let c = ceilings(budget_rc(100));
    c.rig.run.with(|run| run.usage.add(0, 100, 0, 0).unwrap());
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn an_output_overspend_starts_the_wind_down_first() {
    let c = ceilings(budget_rc(100));
    c.rig.run.with(|run| run.usage.add(0, 101, 0, 0).unwrap());
    c.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    let calls = c.rig.calls();
    assert!(calls.contains(&"log_output_budget:101:100:0".to_owned()));
    assert!(calls.contains(&"wind_down:output_token_budget:-:-".to_owned()));
    assert!(!calls.iter().any(|c| c.starts_with("llm_terminal")));
    assert_eq!(outcome(&turn).reason, "output_token_budget");
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn an_overspend_with_no_wind_down_ends_the_run_with_the_exhausted_terminal() {
    let c = ceilings(budget_rc(100));
    c.rig.run.with(|run| run.usage.add(0, 150, 0, 0).unwrap());
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(
        tags(&events),
        ["llm_terminal:run_output_token_budget_exhausted"]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "run_output_token_budget_exhausted");
    assert!(c.rig.calls().contains(
        &"llm_terminal:run_output_token_budget_exhausted:run_max_output_tokens_budget exhausted \
          (150 > 100 output tokens) \u{2014} terminating before the context-length ceiling"
            .to_owned()
    ));
}

#[test]
fn an_overspend_on_a_run_already_terminal_is_left_alone() {
    let c = ceilings(budget_rc(100));
    c.rig.run.with(|run| {
        run.usage.add(0, 150, 0, 0).unwrap();
        run.terminal = true;
    });
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn an_exhausted_precondition_ends_the_run_through_its_terminal() {
    let c = ceilings(LoopConstants::default());
    c.precondition.with(|f| *f = true);
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["precondition_terminal"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "tool_precondition_exhausted");
}

#[test]
fn an_exhausted_precondition_on_a_terminal_run_is_not_driven_twice() {
    let c = ceilings(LoopConstants::default());
    c.precondition.with(|f| *f = true);
    c.rig.run.with(|run| run.terminal = true);
    let turn = c.rig.turn(TurnCoordinate::TurnStart);
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn inside_the_turn_cap_with_no_deadline_nothing_happens() {
    let c = ceilings(LoopConstants::default());
    let mut turn = c.rig.turn(TurnCoordinate::TurnBudget);
    turn.turn_budget = 5;
    turn.flags.with(|f| f.assistant_message_idx = 5);
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
    assert_eq!(c.rig.calls(), ["deadline_reached"]);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn the_deadline_starts_the_wind_down() {
    let c = ceilings(LoopConstants::default());
    c.deadline.with(|f| *f = true);
    c.wind.with(|w| *w = vec!["notice".to_owned()]);
    let mut turn = c.rig.turn(TurnCoordinate::TurnBudget);
    turn.turn_budget = 5;
    turn.flags.with(|f| f.assistant_message_idx = 2);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    assert_eq!(outcome(&turn).reason, "deadline");
    assert_eq!(outcome(&turn).turn_budget, Some(3));
    assert!(c.rig.calls().contains(&"wind_down_budget:2".to_owned()));
}

fn over_the_cap(c: &Ceilings) -> protocore::contracts::turn_policy::TurnContext {
    let mut turn = c.rig.turn(TurnCoordinate::TurnBudget);
    turn.turn_budget = 4;
    turn.flags.with(|f| f.assistant_message_idx = 5);
    turn
}

#[test]
fn a_spent_turn_cap_first_starts_the_wind_down() {
    let c = ceilings(LoopConstants::default());
    c.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = over_the_cap(&c);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    assert_eq!(outcome(&turn).reason, "max_turns");
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn a_spent_cap_with_no_wind_down_fails_the_run_as_max_turns_exhausted() {
    let c = ceilings(LoopConstants::default());
    c.rig.run.with(|run| run.state = LoopState::Running);
    let turn = over_the_cap(&c);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(
        tags(&events),
        ["transition:max_turns_exhausted", "message_stop:max_turns"]
    );
    let calls = c.rig.calls();
    // The pairing, the arming question and the finalizer come before the
    // transition, which comes before the stop frame.
    let at = |name: &str| calls.iter().position(|c| c.starts_with(name)).unwrap();
    assert!(at("pair_orphans") < at("wind_down_armed"));
    assert!(at("wind_down_armed") < at("wind_down_finalize"));
    assert!(at("wind_down_finalize") < at("transition:"));
    assert!(at("transition:") < at("message_stop"));
    assert!(calls.contains(&"transition:Running->Failed:max_turns_exhausted".to_owned()));
    assert_eq!(c.rig.run.with(|run| run.state), LoopState::Failed);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "max_turns_exhausted");
}

#[test]
fn a_spent_cap_after_the_wind_down_says_so_and_closes_with_the_soft_stop_frame() {
    let c = ceilings(LoopConstants::default());
    c.armed.with(|f| *f = true);
    c.finalize.with(|f| *f = Some("finalized".to_owned()));
    let turn = over_the_cap(&c);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(
        tags(&events),
        [
            "finalized",
            "transition:soft_stop_exhausted",
            "message_stop:soft_stop"
        ]
    );
    assert_eq!(outcome(&turn).reason, "soft_stop_exhausted");
}

#[test]
fn a_stored_stream_error_is_the_outcome_when_the_run_is_unanswered() {
    let c = ceilings(LoopConstants::default());
    let mut turn = over_the_cap(&c);
    turn.stored_stream_error = Some((
        port_error("builtins.RuntimeError", "boom"),
        "llm_timeout".to_owned(),
    ));
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_timeout"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "llm_timeout");
    // No transition of its own: the terminal owns it.
    assert!(!c.rig.calls().iter().any(|c| c.starts_with("transition")));
}

#[test]
fn a_stored_stream_error_gives_way_to_an_answer_or_a_terminal_result() {
    for which in ["answer", "terminal"] {
        let c = ceilings(LoopConstants::default());
        if which == "answer" {
            c.final_answer.with(|f| *f = true);
        } else {
            c.terminal_result.with(|f| *f = true);
        }
        let mut turn = over_the_cap(&c);
        turn.stored_stream_error = Some((
            port_error("builtins.RuntimeError", "boom"),
            "llm_timeout".to_owned(),
        ));
        let events = c.rig.apply(&c.policy, &turn);
        assert_eq!(
            tags(&events),
            ["transition:max_turns_exhausted", "message_stop:max_turns"],
            "{which}"
        );
    }
}

#[test]
fn the_cap_is_judged_before_the_deadline() {
    let c = ceilings(LoopConstants::default());
    c.deadline.with(|f| *f = true);
    let turn = over_the_cap(&c);
    c.rig.apply(&c.policy, &turn);
    assert!(!c.rig.calls().contains(&"deadline_reached".to_owned()));
}

// ---- empty_model_turn -------------------------------------------------

struct Empty {
    rig: Rig,
    empty_rounds: Cell<i64>,
    cut_rounds: Cell<i64>,
    nudges: Cell<i64>,
    forcing: Cell<bool>,
    wind: Cell<Vec<String>>,
    cut_step: Cell<Option<String>>,
    policy: EmptyModelTurnPolicy,
}

fn empty(rc: LoopConstants) -> Empty {
    let rig = Rig::with_rc(rc);
    let log = rig.log.clone();
    let (empty_rounds, cut_rounds, nudges) = (cell(0_i64), cell(0_i64), cell(0_i64));
    let forcing = cell(false);
    let wind: Cell<Vec<String>> = cell(Vec::new());
    let cut_step: Cell<Option<String>> = cell(Some("effort lowered".to_owned()));
    let policy = EmptyModelTurnPolicy::new(EmptyModelTurnArgs {
        empty_rounds: counter(&log, "empty_rounds", &empty_rounds),
        reasoning_cut_rounds: counter(&log, "cut_rounds", &cut_rounds),
        post_tool_nudges: counter(&log, "post_tool_nudges", &nudges),
        append_continue_prompt: effect(&log, "append_continue_prompt"),
        append_post_tool_nudge: effect(&log, "append_post_tool_nudge"),
        continue_prompt_event: {
            let log = log.clone();
            Arc::new(move |_, _, round, chars| {
                note(&log, format!("continue_prompt_event:{round}:{chars}"));
                Ok(tag_event("continue_prompt_event"))
            })
        },
        reasoning_cut_step: {
            let (log, step) = (log.clone(), cut_step.clone());
            Arc::new(move |_, _, round| {
                note(&log, format!("reasoning_cut_step:{round}"));
                Ok(step.with(|s| s.clone()))
            })
        },
        reasoning_cut_restore: effect(&log, "reasoning_cut_restore"),
        append_reasoning_cut_nudge: effect(&log, "append_reasoning_cut_nudge"),
        reasoning_cut_event: {
            let log = log.clone();
            Arc::new(move |_, _, round, change, chars, reason| {
                note(
                    &log,
                    format!("reasoning_cut_event:{round}:{change}:{chars}:{reason:?}"),
                );
                Ok(tag_event("reasoning_cut_event"))
            })
        },
        enter_wind_down: wind_down(&log, &wind),
        wind_down_budget: wind_down_budget(&log, 2),
        llm_terminal: llm_terminal(&log),
        state_change: state_change(&log),
        forcing_terminal_call: pred(&log, "forcing_terminal_call", &forcing),
    });
    Empty {
        rig,
        empty_rounds,
        cut_rounds,
        nudges,
        forcing,
        wind,
        cut_step,
        policy,
    }
}

fn thinking_only(e: &Empty, finish: &str) -> protocore::contracts::turn_policy::TurnContext {
    let mut turn = e.rig.turn(TurnCoordinate::EmptyModelTurn);
    turn.reasoning_emitted = true;
    turn.reasoning_chars = 77;
    turn.finish_reason = finish.to_owned();
    turn
}

#[test]
fn empty_model_turn_sits_at_its_coordinate() {
    let e = empty(LoopConstants::default());
    assert_eq!(e.policy.name(), "empty_model_turn");
    assert_eq!(e.policy.coordinates(), [TurnCoordinate::EmptyModelTurn]);
}

#[test]
fn a_forced_terminal_round_passes_through_untouched() {
    let e = empty(LoopConstants::default());
    e.forcing.with(|f| *f = true);
    let turn = thinking_only(&e, "stop");
    assert!(e.rig.apply(&e.policy, &turn).is_empty());
    assert_eq!(e.rig.calls(), ["forcing_terminal_call"]);
}

#[test]
fn reasoning_the_model_ended_itself_is_given_back_with_a_continue_prompt() {
    let e = empty(LoopConstants::default());
    let turn = thinking_only(&e, "stop");
    let partial = Arc::new(support::Shared::new(0_u32));
    let mut turn = turn;
    let seen = partial.clone();
    turn.record_partial_attempt = Some(Arc::new(move || {
        seen.with(|n| *n += 1);
        Ok(())
    }));
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["continue_prompt_event"]);
    assert_eq!(partial.with(|n| *n), 1);
    assert_eq!(
        e.rig.calls(),
        [
            "forcing_terminal_call",
            "empty_rounds.charge",
            "append_continue_prompt",
            "continue_prompt_event:1:77",
            // the recovery resets are skipped: it returned
        ]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "continue_prompt_injected");
}

#[test]
fn reasoning_only_with_the_bound_at_zero_is_not_a_trap_and_clears_the_counters() {
    let rc = LoopConstants {
        max_consecutive_empty_responses: 0,
        ..LoopConstants::default()
    };
    let e = empty(rc);
    let turn = thinking_only(&e, "stop");
    assert!(e.rig.apply(&e.policy, &turn).is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
    assert_eq!(
        e.rig.calls(),
        [
            "forcing_terminal_call",
            "empty_rounds.reset",
            "cut_rounds.reset",
            "reasoning_cut_restore",
            // not empty of everything: the nudge counter is given back
            "post_tool_nudges.reset",
        ]
    );
}

#[test]
fn past_the_bound_the_thinking_trap_winds_the_run_down() {
    let e = empty(LoopConstants::default());
    let bound = LoopConstants::default().max_consecutive_empty_responses;
    e.empty_rounds.with(|n| *n = bound);
    e.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = thinking_only(&e, "stop");
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    let calls = e.rig.calls();
    assert!(calls.contains(
        &"wind_down:model_no_progress:thinking_eats_all_tokens: consecutive empty responses with \
          reasoning_content exceeded rc.max_consecutive_empty_responses:-"
            .to_owned()
    ));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert_eq!(got.turn_budget, Some(2));
    assert_eq!(got.reason, "model_no_progress");
    assert_eq!(e.rig.run.with(|run| run.snapshots_persisted), 1);
}

#[test]
fn past_the_bound_with_no_wind_down_the_run_ends_on_a_provider_error() {
    let e = empty(LoopConstants::default());
    e.empty_rounds
        .with(|n| *n = LoopConstants::default().max_consecutive_empty_responses);
    let turn = thinking_only(&e, "stop");
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:thinking_eats_all_tokens"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "thinking_eats_all_tokens");
    assert!(
        e.rig.calls().contains(
            &"llm_terminal:thinking_eats_all_tokens:consecutive empty responses with \
          reasoning_content exceeded rc.max_consecutive_empty_responses"
                .to_owned()
        )
    );
}

#[test]
fn a_reasoning_only_length_cut_lowers_the_effort_and_nudges_once() {
    let e = empty(LoopConstants::default());
    let turn = thinking_only(&e, "length");
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["reasoning_cut_event"]);
    assert_eq!(
        e.rig.calls(),
        [
            "forcing_terminal_call",
            "cut_rounds.charge",
            "reasoning_cut_step:1",
            "append_reasoning_cut_nudge",
            "reasoning_cut_event:1:effort lowered:77:None",
        ]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert_eq!(got.reason, "reasoning_length_cut_retry");
}

#[test]
fn a_round_the_run_cut_short_of_the_cap_is_retried_without_the_nudge() {
    // The nudge says the output limit was reached; a round the run stopped
    // reading did not reach it. The change is made all the same, and the event
    // says why the round was cut.
    let e = empty(LoopConstants::default());
    let mut turn = thinking_only(&e, "length");
    turn.stream_cut_reason = Some(STREAM_CUT_REASONING_ONLY.to_owned());
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["reasoning_cut_event"]);
    assert_eq!(
        e.rig.calls(),
        [
            "forcing_terminal_call",
            "cut_rounds.charge",
            "reasoning_cut_step:1",
            "reasoning_cut_event:1:effort lowered:77:Some(\"reasoning_only\")",
        ]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert_eq!(got.reason, "reasoning_length_cut_retry");
}

#[test]
fn only_the_first_length_cut_round_appends_the_nudge() {
    let e = empty(LoopConstants::default());
    e.cut_rounds.with(|n| *n = 1);
    let turn = thinking_only(&e, "length");
    e.rig.apply(&e.policy, &turn);
    assert!(
        !e.rig
            .calls()
            .contains(&"append_reasoning_cut_nudge".to_owned())
    );
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn a_length_cut_with_nothing_left_to_lower_falls_to_the_nothing_consumable_path() {
    let e = empty(LoopConstants::default());
    e.cut_step.with(|s| *s = None);
    let turn = thinking_only(&e, "length");
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:reasoning_length_cut"]);
    let calls = e.rig.calls();
    assert!(calls.contains(&"reasoning_cut_restore".to_owned()));
    assert_eq!(outcome(&turn).reason, "reasoning_length_cut");
    assert_eq!(directive(&turn), TurnDirective::EndTurn);
}

#[test]
fn a_length_cut_past_its_retries_winds_down_when_it_can() {
    let e = empty(LoopConstants::default());
    e.cut_rounds
        .with(|n| *n = LoopConstants::default().reasoning_length_cut_retries);
    e.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = thinking_only(&e, "length");
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    assert_eq!(outcome(&turn).reason, "model_no_progress");
    // The step is not even asked once the retries are spent.
    assert!(
        !e.rig
            .calls()
            .iter()
            .any(|c| c.starts_with("reasoning_cut_step"))
    );
}

#[test]
fn a_length_cut_with_text_is_not_a_reasoning_only_cut() {
    let e = empty(LoopConstants::default());
    let mut turn = thinking_only(&e, "length");
    turn.text_emitted = true;
    assert!(e.rig.apply(&e.policy, &turn).is_empty());
    assert!(
        !e.rig
            .calls()
            .iter()
            .any(|c| c.starts_with("cut_rounds.charge"))
    );
}

fn nudge_rc() -> LoopConstants {
    LoopConstants {
        resilience_post_tool_empty_nudge_enabled: true,
        ..LoopConstants::default()
    }
}

fn empty_after_tools(e: &Empty) -> protocore::contracts::turn_policy::TurnContext {
    let mut turn = e.rig.turn(TurnCoordinate::EmptyModelTurn);
    turn.tool_results_ready = true;
    turn
}

#[test]
fn an_empty_round_after_tool_results_gets_the_post_tool_nudge() {
    let e = empty(nudge_rc());
    let turn = empty_after_tools(&e);
    let events = e.rig.apply(&e.policy, &turn);
    assert_eq!(tags(&events), ["state_change:post_tool_empty_nudge"]);
    assert_eq!(
        e.rig.calls(),
        [
            "forcing_terminal_call",
            "empty_rounds.reset",
            "cut_rounds.reset",
            "reasoning_cut_restore",
            "post_tool_nudges.charge",
            "append_post_tool_nudge",
            "state_change:post_tool_empty_nudge",
        ]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "post_tool_empty_nudge");
}

#[test]
fn the_post_tool_nudge_stops_past_the_bound_and_is_not_given_back() {
    let e = empty(nudge_rc());
    e.nudges
        .with(|n| *n = LoopConstants::default().max_consecutive_empty_responses);
    let turn = empty_after_tools(&e);
    assert!(e.rig.apply(&e.policy, &turn).is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
    // Empty of everything: nothing resets the nudge count.
    assert!(!e.rig.calls().contains(&"post_tool_nudges.reset".to_owned()));
}

#[test]
fn the_post_tool_nudge_is_off_with_its_switch_or_without_tool_results() {
    // Off by default, as at the pin.
    let e = empty(LoopConstants::default());
    let turn = empty_after_tools(&e);
    assert!(e.rig.apply(&e.policy, &turn).is_empty());
    let e = empty(nudge_rc());
    let turn = e.rig.turn(TurnCoordinate::EmptyModelTurn);
    assert!(e.rig.apply(&e.policy, &turn).is_empty());
    assert!(
        !e.rig
            .calls()
            .contains(&"post_tool_nudges.charge".to_owned())
    );
}

#[test]
fn a_round_that_produced_text_gives_the_nudge_budget_back() {
    let e = empty(nudge_rc());
    let mut turn = empty_after_tools(&e);
    turn.text_emitted = true;
    e.rig.apply(&e.policy, &turn);
    assert_eq!(e.rig.calls().last().unwrap(), "post_tool_nudges.reset");
}
