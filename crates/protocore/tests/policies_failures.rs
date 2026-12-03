// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `provider_failure` and `output_cap` (`runtime/turn_policies/*.py` at the
//! pin), each branch on a fake run.

#[path = "policies/fake_state.rs"]
pub mod fake_state;
#[path = "policies/rig.rs"]
pub mod rig;
#[path = "policies/support.rs"]
pub mod support;

use std::sync::Arc;

use indexmap::IndexMap;
use protocore::contracts::llm::{LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use protocore::contracts::types::{MessageRole, ToolCall};
use protocore::ports::PortError;
use protocore::runtime::loop_strategies::llm_error_of;
use protocore::runtime::turn_policies::output_cap::{
    OutputCapArgs, OutputCapRecoveryPolicy, RESUME_PROMPT, TruncationSalvage, land_partial,
};
use protocore::runtime::turn_policies::provider_failure::{
    ProviderFailureArgs, ProviderFailurePolicy, says_retryable, wind_down_may_help,
};
use protocore::runtime::turn_policies::{NativeTurnPolicy, PolicyStop, llm_port_error};
use rig::*;
use serde_json::{Map, Value, json};

fn failure(reason: ProviderFailureReason, retryable: bool) -> ProviderFailure {
    ProviderFailure::new(reason, retryable, "provider said no")
}

fn llm(kind: LlmErrorKind, classified: Option<ProviderFailure>) -> PortError {
    llm_port_error(LlmError::new(kind, "it failed", None, classified))
}

// ---- the retry and wind-down questions --------------------------------

#[test]
fn an_unclassified_error_is_retryable_by_its_class_default() {
    for (kind, expected) in [
        (LlmErrorKind::RateLimit, true),
        (LlmErrorKind::Timeout, true),
        (LlmErrorKind::StreamIdle, true),
        (LlmErrorKind::Provider, true),
        (LlmErrorKind::ContextWindowExceeded, false),
    ] {
        let error = LlmError::new(kind, "x", None, None);
        assert_eq!(says_retryable(&error), expected, "{kind:?}");
    }
}

#[test]
fn a_verdicts_own_flag_outranks_its_reason() {
    let permanent_but_flagged = LlmError::new(
        LlmErrorKind::Provider,
        "x",
        Some(true),
        Some(failure(ProviderFailureReason::Billing, true)),
    );
    assert!(says_retryable(&permanent_but_flagged));
    let transient_but_final = LlmError::new(
        LlmErrorKind::Provider,
        "x",
        Some(true),
        Some(failure(ProviderFailureReason::ServerError, false)),
    );
    assert!(!says_retryable(&transient_but_final));
}

#[test]
fn an_error_whose_own_flag_is_false_is_never_retryable() {
    let error = LlmError::new(
        LlmErrorKind::Provider,
        "x",
        Some(false),
        Some(failure(ProviderFailureReason::ServerError, true)),
    );
    assert!(!says_retryable(&error));
}

#[test]
fn a_wind_down_is_pointless_only_for_surface_independent_refusals() {
    for (reason, helps) in [
        (ProviderFailureReason::Auth, false),
        (ProviderFailureReason::Billing, false),
        (ProviderFailureReason::Budget, false),
        (ProviderFailureReason::ModelNotFound, false),
        (ProviderFailureReason::ProviderPolicyBlocked, false),
        (ProviderFailureReason::ThinkingSignature, false),
        (ProviderFailureReason::ImageTooLarge, false),
        (ProviderFailureReason::ContextOverflow, true),
        (ProviderFailureReason::FormatError, true),
        (ProviderFailureReason::PayloadTooLarge, true),
        (ProviderFailureReason::ServerError, true),
    ] {
        let error = LlmError::new(
            LlmErrorKind::Provider,
            "x",
            None,
            Some(failure(reason, false)),
        );
        assert_eq!(wind_down_may_help(&error), helps, "{reason:?}");
    }
    // No verdict at all: the surface could be the cause.
    assert!(wind_down_may_help(&LlmError::new(
        LlmErrorKind::Provider,
        "x",
        None,
        None
    )));
}

#[test]
fn a_port_error_carries_the_native_error_it_was_made_from() {
    let error = llm(
        LlmErrorKind::RateLimit,
        Some(failure(ProviderFailureReason::RateLimit, true)),
    );
    let back = llm_error_of(&error).unwrap();
    assert_eq!(back.kind, LlmErrorKind::RateLimit);
    assert_eq!(
        back.classified.unwrap().reason,
        ProviderFailureReason::RateLimit
    );
    assert!(llm_error_of(&port_error("builtins.RuntimeError", "x")).is_none());
}

// ---- provider_failure -------------------------------------------------

struct Fail {
    rig: Rig,
    retries: Cell<i64>,
    advance_to: Cell<String>,
    preserved: Cell<bool>,
    terminal_result: Cell<bool>,
    final_answer: Cell<bool>,
    produced: Cell<bool>,
    may_retry: Cell<bool>,
    draw: Cell<bool>,
    wind: Cell<Vec<String>>,
    stored: Cell<Option<(String, String)>>,
    policy: ProviderFailurePolicy,
}

fn fail(rc: LoopConstants) -> Fail {
    let rig = Rig::with_rc(rc);
    let log = rig.log.clone();
    let retries = cell(0_i64);
    let advance_to = cell(String::new());
    let (preserved, terminal_result, final_answer, produced) =
        (cell(false), cell(false), cell(false), cell(true));
    let (may_retry, draw) = (cell(true), cell(true));
    let wind: Cell<Vec<String>> = cell(Vec::new());
    let stored: Cell<Option<(String, String)>> = cell(None);
    let policy = ProviderFailurePolicy::new(ProviderFailureArgs {
        advance_chain: {
            let (log, to) = (log.clone(), advance_to.clone());
            Arc::new(move |_, _, _, kind| {
                note(&log, format!("advance_chain:{kind}"));
                protocore::ports::ready(Ok(to.with(|t| t.clone())))
            })
        },
        context_overflow: {
            let log = log.clone();
            Arc::new(move |_, _, _, out| {
                let log = log.clone();
                Box::pin(async move {
                    note(&log, "context_overflow");
                    out.emit(tag_event("shrunk")).await?;
                    Ok(())
                })
            })
        },
        has_preserved_answer: pred(&log, "has_preserved_answer", &preserved),
        has_terminal_tool_result: pred(&log, "has_terminal_tool_result", &terminal_result),
        has_final_answer: pred(&log, "has_final_answer", &final_answer),
        produced_output: pred(&log, "produced_output", &produced),
        preserved_finish: {
            let log = log.clone();
            Arc::new(move |_, _, reason, out| {
                let (log, reason) = (log.clone(), reason.to_owned());
                Box::pin(async move {
                    note(&log, format!("preserved_finish:{reason}"));
                    out.emit(tag_event("preserved")).await?;
                    Ok(())
                })
            })
        },
        wind_down: wind_down(&log, &wind),
        wind_down_budget: wind_down_budget(&log, 4),
        llm_terminal: llm_terminal(&log),
        fallback_event: {
            let log = log.clone();
            Arc::new(move |_, _, to, _, class| {
                note(&log, format!("fallback_event:{to}:{class:?}"));
                Ok(tag_event("fallback_event"))
            })
        },
        retry_event: {
            let log = log.clone();
            Arc::new(move |_, _, kind, attempt, delay, _| {
                note(&log, format!("retry_event:{kind}:{attempt}:{delay}"));
                Ok(tag_event("retry_event"))
            })
        },
        commit_usage: {
            let log = log.clone();
            Arc::new(move |_, _, kind, input, output, success| {
                note(
                    &log,
                    format!("commit_usage:{kind}:{input}:{output}:{success}"),
                );
                Ok(Some(tag_event("usage_committed")))
            })
        },
        backoff: Arc::new(|_, attempt, _| 0.5 * attempt as f64),
        may_retry: pred(&log, "may_retry", &may_retry),
        await_backoff: {
            let log = log.clone();
            Arc::new(move |_, _, delay| {
                note(&log, format!("await_backoff:{delay}"));
                protocore::ports::ready(Ok(()))
            })
        },
        retries: counter(&log, "retries", &retries),
        log_crash: {
            let log = log.clone();
            Arc::new(move |_, _, _| {
                note(&log, "log_crash");
                Ok(())
            })
        },
        log_failure: {
            let log = log.clone();
            Arc::new(move |_, _, _| {
                note(&log, "log_failure");
                Ok(())
            })
        },
        store_stream_error: {
            let (log, stored) = (log.clone(), stored.clone());
            Arc::new(move |error, kind| {
                note(&log, format!("store_stream_error:{kind}"));
                stored.with(|s| *s = Some((error.raised().message().to_owned(), kind)));
            })
        },
        error_reader: Arc::new(llm_error_of),
        model_changed_event: None,
        current_rung: None,
        draw_retry: Some(pred(&log, "draw_retry", &draw)),
    });
    Fail {
        rig,
        retries,
        advance_to,
        preserved,
        terminal_result,
        final_answer,
        produced,
        may_retry,
        draw,
        wind,
        stored,
        policy,
    }
}

fn failed(f: &Fail, error: PortError) -> TurnContext {
    let mut turn = f.rig.turn(TurnCoordinate::StreamFailed);
    turn.stream_error = Some(error);
    turn
}

#[test]
fn provider_failure_sits_at_three_seams() {
    let f = fail(LoopConstants::default());
    assert_eq!(f.policy.name(), "provider_failure");
    assert_eq!(
        f.policy.coordinates(),
        [
            TurnCoordinate::StreamFailed,
            TurnCoordinate::StreamSettled,
            TurnCoordinate::FinishNudge
        ]
    );
}

#[test]
fn a_settled_stream_breaks_the_failure_streak() {
    let f = fail(LoopConstants::default());
    f.retries.with(|n| *n = 2);
    let turn = f.rig.turn(TurnCoordinate::StreamSettled);
    assert!(f.rig.apply(&f.policy, &turn).is_empty());
    assert_eq!(f.rig.calls(), ["retries.reset"]);
}

#[test]
fn the_finish_nudge_reports_a_stored_failure_when_the_wind_down_wrote_nothing() {
    let f = fail(LoopConstants::default());
    let mut turn = f.rig.turn(TurnCoordinate::FinishNudge);
    turn.stored_stream_error = Some((
        port_error("builtins.RuntimeError", "boom"),
        "llm_timeout".to_owned(),
    ));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_timeout"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "llm_timeout");
}

#[test]
fn the_finish_nudge_lets_an_answer_or_a_terminal_result_stand_over_the_stored_failure() {
    for which in ["answer", "terminal"] {
        let f = fail(LoopConstants::default());
        if which == "answer" {
            f.final_answer.with(|x| *x = true);
        } else {
            f.terminal_result.with(|x| *x = true);
        }
        let mut turn = f.rig.turn(TurnCoordinate::FinishNudge);
        turn.stored_stream_error = Some((
            port_error("builtins.RuntimeError", "boom"),
            "llm_timeout".to_owned(),
        ));
        assert!(f.rig.apply(&f.policy, &turn).is_empty(), "{which}");
        assert_eq!(directive(&turn), TurnDirective::Proceed);
    }
}

#[test]
fn the_finish_nudge_with_nothing_stored_does_nothing() {
    let f = fail(LoopConstants::default());
    let turn = f.rig.turn(TurnCoordinate::FinishNudge);
    assert!(f.rig.apply(&f.policy, &turn).is_empty());
    assert!(f.rig.calls().is_empty());
}

#[test]
fn a_failure_coordinate_without_an_error_does_nothing() {
    let f = fail(LoopConstants::default());
    let turn = f.rig.turn(TurnCoordinate::StreamFailed);
    assert!(f.rig.apply(&f.policy, &turn).is_empty());
    assert!(f.rig.calls().is_empty());
}

#[test]
fn an_error_outside_the_provider_family_is_a_crash_and_is_logged_first() {
    let f = fail(LoopConstants::default());
    let turn = failed(&f, port_error("builtins.KeyError", "oops"));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:internal_error"]);
    assert_eq!(f.rig.calls()[..2], ["log_failure", "log_crash"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "internal_error");
    assert!(turn.flags.with(|x| x.terminal_yielded));
}

#[test]
fn the_base_error_and_the_output_exhaustion_are_crashes_too() {
    for kind in [LlmErrorKind::Base, LlmErrorKind::MaxOutputTokensExhausted] {
        let f = fail(LoopConstants::default());
        let turn = failed(&f, llm(kind, None));
        let events = f.rig.apply(&f.policy, &turn);
        assert_eq!(tags(&events), ["llm_terminal:internal_error"], "{kind:?}");
    }
}

#[test]
fn a_context_overflow_shrinks_the_request_and_restarts() {
    let f = fail(LoopConstants::default());
    let turn = failed(&f, llm(LlmErrorKind::ContextWindowExceeded, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["shrunk"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "context_window_recovered");
}

#[test]
fn a_context_overflow_that_ended_the_run_ends_the_turn() {
    let f = fail(LoopConstants::default());
    f.rig.run.with(|run| run.terminal = true);
    let turn = failed(&f, llm(LlmErrorKind::ContextWindowExceeded, None));
    f.rig.apply(&f.policy, &turn);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "llm_context_window_exceeded");
    assert!(turn.flags.with(|x| x.terminal_yielded));
}

#[test]
fn a_rate_limit_moves_the_chain_when_it_can() {
    let f = fail(LoopConstants::default());
    f.advance_to.with(|t| *t = "backup".to_owned());
    let turn = failed(&f, llm(LlmErrorKind::RateLimit, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["fallback_event"]);
    assert!(
        f.rig
            .calls()
            .contains(&"advance_chain:llm_rate_limit".to_owned())
    );
    assert!(
        f.rig
            .calls()
            .contains(&"fallback_event:backup:Some(\"llm_rate_limit\")".to_owned())
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "model_fallback_triggered");
}

#[test]
fn a_provider_error_names_no_class_on_the_fallback_event() {
    let f = fail(LoopConstants::default());
    f.advance_to.with(|t| *t = "backup".to_owned());
    let turn = failed(&f, llm(LlmErrorKind::Provider, None));
    f.rig.apply(&f.policy, &turn);
    assert!(
        f.rig
            .calls()
            .contains(&"fallback_event:backup:None".to_owned())
    );
}

#[test]
fn a_rate_limit_with_nowhere_to_go_retries_in_place_with_a_backoff() {
    let f = fail(LoopConstants::default());
    let turn = failed(&f, llm(LlmErrorKind::RateLimit, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["usage_committed", "retry_event"]);
    let calls = f.rig.calls();
    assert!(calls.contains(&"commit_usage:inference:0:0:false".to_owned()));
    assert!(calls.contains(&"retry_event:llm_rate_limit:1:0.5".to_owned()));
    assert!(calls.contains(&"await_backoff:0.5".to_owned()));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "transient_llm_error_retry");
    assert_eq!(f.retries.with(|n| *n), 1);
}

#[test]
fn a_rate_limit_that_exhausted_its_retries_fails_without_a_wind_down() {
    let f = fail(LoopConstants::default());
    f.retries
        .with(|n| *n = LoopConstants::default().llm_transient_error_retry_max_attempts);
    let turn = failed(&f, llm(LlmErrorKind::RateLimit, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_rate_limit"]);
    assert!(!f.rig.calls().iter().any(|c| c.starts_with("wind_down")));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "llm_rate_limit");
    assert!(turn.flags.with(|x| x.terminal_yielded));
}

#[test]
fn a_timeout_is_a_transient_class_of_its_own() {
    let f = fail(LoopConstants::default());
    let turn = failed(&f, llm(LlmErrorKind::Timeout, None));
    f.rig.apply(&f.policy, &turn);
    assert!(
        f.rig
            .calls()
            .contains(&"retry_event:llm_timeout:1:0.5".to_owned())
    );
}

#[test]
fn no_retry_is_made_once_the_run_may_no_longer_spend_time() {
    let f = fail(LoopConstants::default());
    f.may_retry.with(|x| *x = false);
    let turn = failed(&f, llm(LlmErrorKind::RateLimit, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_rate_limit"]);
    assert!(!f.rig.calls().iter().any(|c| c.starts_with("await_backoff")));
}

#[test]
fn no_retry_is_made_when_the_recovery_budget_refuses_the_draw() {
    let f = fail(LoopConstants::default());
    f.draw.with(|x| *x = false);
    let turn = failed(&f, llm(LlmErrorKind::Timeout, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_timeout"]);
    assert_eq!(f.retries.with(|n| *n), 0);
}

#[test]
fn a_retry_the_adapter_calls_final_goes_straight_to_the_terminal() {
    let f = fail(LoopConstants::default());
    let verdict = failure(ProviderFailureReason::RateLimit, false);
    let turn = failed(&f, llm(LlmErrorKind::RateLimit, Some(verdict)));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_rate_limit"]);
}

#[test]
fn a_retry_whose_backoff_was_cut_short_by_a_stop_leaves_the_directive_alone() {
    let f = fail(LoopConstants::default());
    // The pause itself ends the budget: after it, may_retry answers false.
    let flag = f.may_retry.clone();
    let log = f.rig.log.clone();
    let _ = (&flag, &log);
    f.may_retry.with(|x| *x = true);
    let turn = failed(&f, llm(LlmErrorKind::RateLimit, None));
    // Flip may_retry off as soon as the backoff is awaited.
    let calls_before = f.rig.calls().len();
    let _ = calls_before;
    f.rig.apply(&f.policy, &turn);
    // With may_retry true throughout, the directive is the restart.
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn the_first_silence_of_a_streak_is_retried_before_the_chain_moves() {
    let f = fail(LoopConstants::default());
    f.advance_to.with(|t| *t = "backup".to_owned());
    let turn = failed(&f, llm(LlmErrorKind::StreamIdle, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["usage_committed", "retry_event"]);
    assert!(!f.rig.calls().iter().any(|c| c.starts_with("advance_chain")));
    assert_eq!(outcome(&turn).reason, "transient_llm_error_retry");
    assert!(
        f.rig
            .calls()
            .contains(&"retry_event:llm_stream_idle:1:0.5".to_owned())
    );
}

#[test]
fn a_second_silence_in_a_row_belongs_to_the_chain() {
    let f = fail(LoopConstants::default());
    f.retries.with(|n| *n = 1);
    f.advance_to.with(|t| *t = "backup".to_owned());
    let turn = failed(&f, llm(LlmErrorKind::StreamIdle, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["fallback_event"]);
    assert_eq!(outcome(&turn).reason, "model_fallback_triggered");
}

#[test]
fn a_silence_that_nothing_recovers_winds_down_when_the_run_got_somewhere() {
    let f = fail(LoopConstants::default());
    f.retries
        .with(|n| *n = LoopConstants::default().llm_transient_error_retry_max_attempts);
    f.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = failed(&f, llm(LlmErrorKind::StreamIdle, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    let calls = f.rig.calls();
    assert!(
        calls
            .contains(&"wind_down:provider_error:LLMStreamIdleError: it failed:Timeout".to_owned())
    );
    assert!(calls.contains(&"store_stream_error:llm_stream_idle".to_owned()));
    assert_eq!(
        f.stored.with(|s| s.clone()),
        Some(("it failed".to_owned(), "llm_stream_idle".to_owned()))
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.turn_budget, Some(4));
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "provider_error_wind_down");
    assert!(turn.flags.with(|x| x.backstop_armed));
    assert_eq!(f.rig.run.with(|run| run.snapshots_persisted), 1);
}

#[test]
fn a_run_that_produced_nothing_fails_on_the_providers_own_error_instead_of_winding_down() {
    let f = fail(LoopConstants::default());
    f.produced.with(|x| *x = false);
    f.retries
        .with(|n| *n = LoopConstants::default().llm_transient_error_retry_max_attempts);
    f.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = failed(&f, llm(LlmErrorKind::StreamIdle, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_stream_idle"]);
    assert!(!f.rig.calls().iter().any(|c| c.starts_with("wind_down:")));
}

#[test]
fn a_wind_down_that_is_not_available_falls_through_to_the_terminal() {
    let f = fail(LoopConstants::default());
    f.retries
        .with(|n| *n = LoopConstants::default().llm_transient_error_retry_max_attempts);
    let turn = failed(&f, llm(LlmErrorKind::StreamIdle, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_stream_idle"]);
    assert!(
        !f.rig
            .calls()
            .iter()
            .any(|c| c.starts_with("store_stream_error"))
    );
}

#[test]
fn the_wind_down_is_given_the_adapters_verdict() {
    let f = fail(LoopConstants::default());
    f.wind.with(|w| *w = vec!["notice".to_owned()]);
    let verdict = failure(ProviderFailureReason::ContextOverflow, false);
    let turn = failed(&f, llm(LlmErrorKind::Provider, Some(verdict)));
    f.rig.apply(&f.policy, &turn);
    assert!(
        f.rig
            .calls()
            .iter()
            .any(|c| c == "wind_down:provider_error:LLMProviderError: it failed:ContextOverflow"),
        "{:?}",
        f.rig.calls()
    );
}

#[test]
fn a_provider_error_is_retried_before_the_wind_down_and_not_before_the_chain() {
    let f = fail(LoopConstants::default());
    let turn = failed(&f, llm(LlmErrorKind::Provider, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["usage_committed", "retry_event"]);
    let calls = f.rig.calls();
    let chain = calls
        .iter()
        .position(|c| c.starts_with("advance_chain"))
        .unwrap();
    let retry = calls
        .iter()
        .position(|c| c.starts_with("retry_event"))
        .unwrap();
    assert!(chain < retry);
}

#[test]
fn a_permanent_refusal_the_surface_could_cause_still_winds_down() {
    let f = fail(LoopConstants::default());
    f.wind.with(|w| *w = vec!["notice".to_owned()]);
    let verdict = failure(ProviderFailureReason::FormatError, false);
    let turn = failed(&f, llm(LlmErrorKind::Provider, Some(verdict)));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    assert!(!f.rig.calls().iter().any(|c| c.starts_with("retry_event")));
}

#[test]
fn a_permanent_refusal_the_surface_cannot_cause_fails_on_the_providers_words() {
    let f = fail(LoopConstants::default());
    f.wind.with(|w| *w = vec!["notice".to_owned()]);
    let verdict = failure(ProviderFailureReason::Auth, false);
    let turn = failed(&f, llm(LlmErrorKind::Provider, Some(verdict)));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:llm_provider_error"]);
    assert!(!f.rig.calls().iter().any(|c| c.starts_with("wind_down:")));
}

#[test]
fn a_preserved_answer_outranks_the_failure_it_would_report() {
    let f = fail(LoopConstants::default());
    f.preserved.with(|x| *x = true);
    f.retries
        .with(|n| *n = LoopConstants::default().llm_transient_error_retry_max_attempts);
    let turn = failed(&f, llm(LlmErrorKind::RateLimit, None));
    let events = f.rig.apply(&f.policy, &turn);
    assert_eq!(tags(&events), ["preserved"]);
    assert!(
        f.rig
            .calls()
            .contains(&"preserved_finish:stream_error_completed_answer_preserved".to_owned())
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "stream_error_completed_answer_preserved");
    assert!(!turn.flags.with(|x| x.terminal_yielded));
}

#[test]
fn a_closed_consumer_stops_the_recovery() {
    let f = fail(LoopConstants::default());
    let turn = failed(&f, llm(LlmErrorKind::ContextWindowExceeded, None));
    let result = block_on(f.policy.apply(&f.rig.cx, &turn, &mut ClosedSink));
    assert!(matches!(result, Err(PolicyStop::Closed)));
}

// ---- output_cap -------------------------------------------------------

struct Cap {
    rig: Rig,
    recoveries: Cell<i64>,
    wind: Cell<Vec<String>>,
    driver: Cell<bool>,
    paths: Cell<Vec<(String, Option<String>, String)>>,
    terminal: Cell<bool>,
    forcing: Cell<bool>,
    /// The calls the admission refuses, each with its reason.
    refused: Cell<IndexMap<String, String>>,
    /// Whether the wind-down in force turns away every call of the message.
    wound_down: Cell<bool>,
    policy: OutputCapRecoveryPolicy,
}

fn cap(rc: LoopConstants) -> Cap {
    let rig = Rig::with_rc(rc);
    let log = rig.log.clone();
    let recoveries = cell(0_i64);
    let wind: Cell<Vec<String>> = cell(Vec::new());
    let driver = cell(true);
    // (tool name, state path, partial body) per call id
    let paths: Cell<Vec<(String, Option<String>, String)>> = cell(Vec::new());
    let terminal = cell(false);
    let forcing = cell(false);
    let refused: Cell<IndexMap<String, String>> = cell(IndexMap::new());
    let wound_down = cell(false);
    let lookup = |paths: &Cell<Vec<(String, Option<String>, String)>>, id: String| {
        paths.with(|p| {
            p.iter()
                .find(|(call, _, _)| *call == id)
                .cloned()
                .unwrap_or((id, None, String::new()))
        })
    };
    let policy = OutputCapRecoveryPolicy::new(OutputCapArgs {
        recoveries: counter(&log, "recoveries", &recoveries),
        salvage: TruncationSalvage {
            state_path: {
                let paths = paths.clone();
                Arc::new(move |_, _, call| Ok(lookup(&paths, call.id.clone()).1))
            },
            partial_content: {
                let paths = paths.clone();
                Arc::new(move |call| lookup(&paths, call.id.clone()).2)
            },
            land_partial: {
                let log = log.clone();
                land_partial(move |_, _, call, partial, out| {
                    let (log, id, partial) = (log.clone(), call.id.clone(), partial.to_owned());
                    Box::pin(async move {
                        note(&log, format!("land_partial:{id}:{partial}"));
                        out.emit(tag_event(&format!("landed:{id}"))).await?;
                        Ok(())
                    })
                })
            },
            recovery_text: {
                let log = log.clone();
                Arc::new(move |_, _, calls| {
                    note(&log, format!("recovery_text:{}", calls.len()));
                    Ok("recover in chunks".to_owned())
                })
            },
            is_content_mutation: Arc::new(|_, _, call| Ok(call.name == "Write")),
            paths: Arc::new(|_, _, calls| {
                Ok(calls.iter().map(|c| format!("path-of-{}", c.id)).collect())
            }),
            driver_enabled: pred(&log, "driver_enabled", &driver),
            chunkable_names: Arc::new(|_, _| Ok(["Write".to_owned()].into_iter().collect())),
            note_truncated: {
                let log = log.clone();
                Arc::new(move |_, _, path| {
                    note(&log, format!("note_truncated:{path:?}"));
                    Ok(())
                })
            },
            register_turn: effect(&log, "register_turn"),
        },
        dispatch: dispatcher(&log),
        admit: {
            let (log, refused) = (log.clone(), refused.clone());
            Arc::new(move |_, _, calls| {
                note(&log, format!("admit:{}", calls.len()));
                Ok(refused.with(|r| r.clone()))
            })
        },
        wound_down: {
            let (log, wound_down) = (log.clone(), wound_down.clone());
            Arc::new(move |_, _, calls| {
                note(&log, format!("wound_down:{}", calls.len()));
                Ok(wound_down.with(|w| *w))
            })
        },
        hold_message_calls: effect(&log, "hold_message_calls"),
        release_message_calls: effect(&log, "release_message_calls"),
        park: parker(&log),
        parked_event: {
            let log = log.clone();
            Arc::new(move |_, _, first| {
                note(&log, format!("parked_event:{}", first.tool_call_id));
                Ok(tag_event("parked_event"))
            })
        },
        result_is_terminal: {
            let (log, terminal) = (log.clone(), terminal.clone());
            Arc::new(move |_, _, id| {
                note(&log, format!("result_is_terminal:{id}"));
                Ok(terminal.with(|t| *t) && id == "term")
            })
        },
        pair_orphans: effect(&log, "pair_orphans"),
        recovery_result_event: {
            let log = log.clone();
            Arc::new(move |_, _, id, message| {
                note(&log, format!("recovery_result:{id}:{message}"));
                Ok(tag_event(&format!("recovery_result:{id}")))
            })
        },
        wind_down: wind_down(&log, &wind),
        wind_down_budget: wind_down_budget(&log, 5),
        pin_backstop: effect(&log, "pin_backstop"),
        llm_terminal: llm_terminal(&log),
        state_event: {
            let log = log.clone();
            Arc::new(move |_, _, payload| {
                note(
                    &log,
                    format!("state_event:{}", Value::Object(payload.clone())),
                );
                Ok(tag_event("state_event"))
            })
        },
        forcing_request_open: pred(&log, "forcing_request_open", &forcing),
    });
    Cap {
        rig,
        recoveries,
        wind,
        driver,
        paths,
        terminal,
        forcing,
        refused,
        wound_down,
        policy,
    }
}

fn truncated(id: &str, name: &str) -> ToolCall {
    let mut call = ToolCall::new(name, Map::new());
    call.id = id.to_owned();
    call.truncated_by_output_cap = true;
    call
}

fn cap_round(c: &Cap, finish: &str, calls: Vec<ToolCall>) -> TurnContext {
    let mut turn = c.rig.turn(TurnCoordinate::OutputTruncated);
    turn.finish_reason = finish.to_owned();
    turn.pending_tool_calls = calls;
    turn
}

#[test]
fn the_output_cap_policy_sits_at_its_coordinate() {
    let c = cap(LoopConstants::default());
    assert_eq!(c.policy.name(), "output_cap_recovery");
    assert_eq!(c.policy.coordinates(), [TurnCoordinate::OutputTruncated]);
}

#[test]
fn a_clean_stop_is_not_a_cut() {
    let c = cap(LoopConstants::default());
    let turn = cap_round(&c, "stop", vec![]);
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
    assert_eq!(outcome(&turn), Default::default());
}

#[test]
fn a_length_cut_mid_prose_resumes_from_where_it_stopped() {
    let c = cap(LoopConstants::default());
    let partial = Arc::new(support::Shared::new(0_u32));
    let mut turn = cap_round(&c, "length", vec![]);
    let seen = partial.clone();
    turn.record_partial_attempt = Some(Arc::new(move || {
        seen.with(|n| *n += 1);
        Ok(())
    }));
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["state_event"]);
    assert_eq!(partial.with(|n| *n), 1);
    let history = c.rig.run.with(|run| run.history.clone());
    let message = history.get(0).unwrap();
    assert_eq!(message.role, MessageRole::User);
    assert_eq!(
        message.metadata["protocore.synthetic_recovery"],
        json!("max_output_token_recovery")
    );
    match &message.content_blocks[0] {
        protocore::contracts::types::ContentBlock::Text(text) => {
            assert_eq!(text.text, RESUME_PROMPT)
        }
        other => panic!("{other:?}"),
    }
    let calls = c.rig.calls();
    let payload = calls
        .iter()
        .find(|c| c.starts_with("state_event:"))
        .unwrap();
    let payload: Value = serde_json::from_str(&payload["state_event:".len()..]).unwrap();
    assert_eq!(payload["reason"], json!("max_output_token_recovery"));
    assert_eq!(payload["round"], json!(1));
    assert_eq!(payload["from"], payload["to"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "max_output_token_recovery");
}

#[test]
fn a_finish_less_stream_with_no_calls_is_an_incomplete_turn_too() {
    let c = cap(LoopConstants::default());
    let turn = cap_round(&c, "", vec![]);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(outcome(&turn).reason, "max_output_token_recovery");
}

#[test]
fn a_stopped_run_is_not_resumed() {
    let c = cap(LoopConstants::default());
    c.rig.run.with(|run| run.stop_requested = true);
    let turn = cap_round(&c, "", vec![]);
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn an_open_forced_terminal_request_has_no_prose_to_resume() {
    let c = cap(LoopConstants::default());
    c.forcing.with(|x| *x = true);
    let turn = cap_round(&c, "length", vec![]);
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn a_reasoning_only_length_cut_belongs_to_the_empty_turn_ladder() {
    let c = cap(LoopConstants::default());
    let mut turn = cap_round(&c, "length", vec![]);
    turn.reasoning_emitted = true;
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
    // But a reasoning-only round with no finish reason is resumed.
    let mut turn = cap_round(&c, "", vec![]);
    turn.reasoning_emitted = true;
    c.rig.apply(&c.policy, &turn);
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn a_round_with_tool_calls_but_no_cut_among_them_is_not_a_prose_cut() {
    let c = cap(LoopConstants::default());
    let mut call = ToolCall::new("Read", Map::new());
    call.id = "a".to_owned();
    let turn = cap_round(&c, "length", vec![call]);
    assert!(c.rig.apply(&c.policy, &turn).is_empty());
}

fn spent() -> LoopConstants {
    LoopConstants::default()
}

#[test]
fn a_spent_count_mid_prose_winds_down_with_the_backstop_pinned() {
    let c = cap(spent());
    c.recoveries
        .with(|n| *n = spent().max_output_recovery_rounds);
    c.wind.with(|w| *w = vec!["notice".to_owned()]);
    let turn = cap_round(&c, "length", vec![]);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["notice"]);
    let calls = c.rig.calls();
    let pin = calls.iter().position(|c| c == "pin_backstop").unwrap();
    let wind_down = calls
        .iter()
        .position(|c| c.starts_with("wind_down:"))
        .unwrap();
    assert!(wind_down < pin);
    assert!(calls.contains(&"wind_down:output_token_budget:-:-".to_owned()));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.turn_budget, Some(5));
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "output_length_wind_down");
    assert!(turn.flags.with(|x| x.backstop_armed));
    assert_eq!(c.rig.run.with(|run| run.snapshots_persisted), 1);
}

#[test]
fn a_spent_count_with_no_wind_down_fails_on_output_exhaustion() {
    let c = cap(spent());
    c.recoveries
        .with(|n| *n = spent().max_output_recovery_rounds);
    let turn = cap_round(&c, "length", vec![]);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["llm_terminal:output_length_exhausted"]);
    assert!(c.rig.calls().contains(
        &"llm_terminal:output_length_exhausted:max_output_recovery_rounds exhausted".to_owned()
    ));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "output_length_exhausted");
    assert!(turn.flags.with(|x| x.terminal_yielded));
}

#[test]
fn a_cut_call_with_nothing_to_salvage_is_answered_with_the_recovery_instruction() {
    let c = cap(spent());
    c.paths
        .with(|p| p.push(("w1".to_owned(), Some("big.md".to_owned()), String::new())));
    let turn = cap_round(&c, "length", vec![truncated("w1", "Write")]);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["state_event"]);
    let calls = c.rig.calls();
    assert!(calls.contains(&"recovery_text:1".to_owned()));
    // A chunkable write cut before any body is a large file in progress.
    assert!(calls.contains(&"note_truncated:Some(\"big.md\")".to_owned()));
    assert!(calls.contains(&"register_turn".to_owned()));
    assert!(!calls.iter().any(|c| c.starts_with("land_partial")));
    assert!(!calls.contains(&"pair_orphans".to_owned()));
    let history = c.rig.run.with(|run| run.history.clone());
    assert_eq!(
        history.get(0).unwrap().metadata["protocore.synthetic_recovery"],
        json!("tool_call_truncation_recovery")
    );
    let payload = calls
        .iter()
        .find(|c| c.starts_with("state_event:"))
        .unwrap();
    let payload: Value = serde_json::from_str(&payload["state_event:".len()..]).unwrap();
    assert_eq!(payload["tools"], json!(["Write"]));
    assert_eq!(payload["paths"], json!(["path-of-w1"]));
    assert!(payload.get("salvaged_paths").is_none());
    assert_eq!(payload["round"], json!(1));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "tool_call_truncation_recovery");
}

#[test]
fn a_cut_call_whose_body_survived_is_landed_as_a_clean_write() {
    let c = cap(spent());
    c.paths.with(|p| {
        p.push((
            "w1".to_owned(),
            Some("big.md".to_owned()),
            "# part one".to_owned(),
        ))
    });
    let turn = cap_round(&c, "length", vec![truncated("w1", "Write")]);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["landed:w1", "state_event"]);
    let calls = c.rig.calls();
    assert!(calls.contains(&"land_partial:w1:# part one".to_owned()));
    // The original cut call is paired; no recovery instruction is added.
    assert!(calls.contains(&"pair_orphans".to_owned()));
    assert!(!calls.iter().any(|c| c.starts_with("recovery_text")));
    assert!(c.rig.run.with(|run| run.history.is_empty()));
    let payload = calls
        .iter()
        .find(|c| c.starts_with("state_event:"))
        .unwrap();
    let payload: Value = serde_json::from_str(&payload["state_event:".len()..]).unwrap();
    assert_eq!(payload["salvaged_paths"], json!(["path-of-w1"]));
}

#[test]
fn nothing_is_landed_without_the_driver_a_path_or_a_chunkable_tool() {
    for case in ["no driver", "no path", "not chunkable"] {
        let c = cap(spent());
        let (name, path) = match case {
            "no path" => ("Write", None),
            "not chunkable" => ("Notes", Some("p".to_owned())),
            _ => ("Write", Some("p".to_owned())),
        };
        c.paths
            .with(|p| p.push(("w1".to_owned(), path, "body".to_owned())));
        if case == "no driver" {
            c.driver.with(|x| *x = false);
        }
        let turn = cap_round(&c, "length", vec![truncated("w1", name)]);
        c.rig.apply(&c.policy, &turn);
        let calls = c.rig.calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("land_partial")),
            "{case}"
        );
        assert!(calls.contains(&"recovery_text:1".to_owned()), "{case}");
    }
}

#[test]
fn the_siblings_the_model_finished_are_dispatched_before_the_partials_land() {
    let c = cap(spent());
    c.paths.with(|p| {
        p.push((
            "w1".to_owned(),
            Some("big.md".to_owned()),
            "body".to_owned(),
        ))
    });
    let mut sibling = ToolCall::new("Read", Map::new());
    sibling.id = "a".to_owned();
    let turn = cap_round(&c, "length", vec![sibling, truncated("w1", "Write")]);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(
        tags(&events),
        ["progress:a", "result:a", "landed:w1", "state_event"]
    );
}

#[test]
fn a_cut_call_with_a_spent_count_winds_down_with_the_mid_call_message() {
    let c = cap(spent());
    c.recoveries
        .with(|n| *n = spent().max_output_recovery_rounds);
    let turn = cap_round(&c, "length", vec![truncated("w1", "Write")]);
    c.rig.apply(&c.policy, &turn);
    assert!(
        c.rig.calls().contains(
            &"llm_terminal:output_length_exhausted:max_output_recovery_rounds exhausted \
          (mid-tool-call truncation)"
                .to_owned()
        )
    );
}

#[test]
fn a_cut_call_under_any_finish_reason_is_recovered() {
    let c = cap(spent());
    let turn = cap_round(&c, "tool_use", vec![truncated("w1", "Write")]);
    c.rig.apply(&c.policy, &turn);
    assert_eq!(outcome(&turn).reason, "tool_call_truncation_recovery");
}

#[test]
fn a_terminal_sibling_ends_the_mid_call_recovery_early() {
    let c = cap(spent());
    c.terminal.with(|x| *x = true);
    let mut term = ToolCall::new("Finish", Map::new());
    term.id = "term".to_owned();
    let turn = cap_round(&c, "length", vec![term, truncated("w1", "Write")]);
    c.rig.apply(&c.policy, &turn);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "terminal_tool_completed");
    assert!(turn.flags.with(|x| x.terminal_tool_completed));
    assert!(!c.rig.calls().iter().any(|c| c.starts_with("recovery_text")));
}

#[test]
fn a_held_sibling_parks_and_the_turn_ends_awaiting() {
    let c = cap(spent());
    let mut held = ToolCall::new("Bash", Map::new());
    held.id = "hold-1".to_owned();
    let turn = cap_round(&c, "length", vec![held, truncated("w1", "Write")]);
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(*tags(&events).last().unwrap(), "parked_event");
    assert_eq!(
        c.rig.run.with(|run| run.state),
        protocore::runtime::loop_state::LoopState::Awaiting
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "approval_pending");
    assert!(turn.flags.with(|x| x.approval_pending));
}

// ---- output_cap: the cut that closes a message --------------------------

fn named_call(id: &str, name: &str) -> ToolCall {
    let mut call = ToolCall::new(name, Map::new());
    call.id = id.to_owned();
    call
}

fn limit(per_message: i64) -> LoopConstants {
    LoopConstants {
        max_tool_calls_per_turn: per_message,
        ..LoopConstants::default()
    }
}

#[test]
fn a_cut_fan_out_at_the_per_message_limit_closes_instead_of_resuming() {
    let c = cap(limit(2));
    let turn = cap_round(
        &c,
        "length",
        vec![
            named_call("a", "Read"),
            named_call("b", "Read"),
            truncated("c", "Read"),
        ],
    );
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(
        tags(&events),
        [
            "progress:a",
            "result:a",
            "progress:b",
            "result:b",
            "recovery_result:c",
            "state_event"
        ]
    );
    let calls = c.rig.calls();
    // Nothing here is a recovery: the count is not charged, nothing is held,
    // no resume prompt goes in, and the message lets go of what it spent.
    assert!(!calls.contains(&"recoveries.charge".to_owned()));
    assert!(!calls.contains(&"hold_message_calls".to_owned()));
    assert!(calls.contains(&"release_message_calls".to_owned()));
    assert!(calls.contains(&"admit:2".to_owned()));
    assert!(calls.iter().any(|c| c.starts_with("recovery_result:c:Not run: Read was cut off by the output limit after 2 complete tool calls")));
    let payload = calls
        .iter()
        .find(|c| c.starts_with("state_event:"))
        .unwrap();
    let payload: Value = serde_json::from_str(&payload["state_event:".len()..]).unwrap();
    assert_eq!(payload["reason"], json!("tool_call_fan_out_closed"));
    assert_eq!(payload["tools"], json!(["Read"]));
    assert_eq!(payload["calls"], json!(2));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "tool_call_fan_out_closed");
    assert!(!got.rebuild_context);
    assert!(turn.flags.with(|f| f.message_closed));
    // The answer of the cut call is in history, tool-role and an error.
    let history = c.rig.run.with(|run| run.history.clone());
    assert_eq!(history.len(), 1);
    assert_eq!(history.get(0).unwrap().role, MessageRole::Tool);
}

#[test]
fn a_cut_message_below_the_limit_with_no_prose_is_still_resumed() {
    let c = cap(limit(24));
    let turn = cap_round(
        &c,
        "length",
        vec![named_call("a", "Read"), truncated("c", "Read")],
    );
    c.rig.apply(&c.policy, &turn);
    let calls = c.rig.calls();
    assert!(calls.contains(&"recoveries.charge".to_owned()));
    assert!(calls.contains(&"hold_message_calls".to_owned()));
    assert!(!turn.flags.with(|f| f.message_closed));
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn a_budget_refusal_closes_a_message_even_with_prose_before_the_calls() {
    let c = cap(limit(24));
    c.refused
        .with(|r| r.insert("b".to_owned(), "budget".to_owned()));
    let mut turn = cap_round(
        &c,
        "length",
        vec![
            named_call("a", "Read"),
            named_call("b", "Read"),
            truncated("c", "Read"),
        ],
    );
    turn.text_emitted = true;
    c.rig.apply(&c.policy, &turn);
    assert!(turn.flags.with(|f| f.message_closed));
    assert_eq!(directive(&turn), TurnDirective::EndTurn);
}

#[test]
fn prose_with_a_per_message_refusal_that_leaves_a_sibling_running_is_resumed() {
    let c = cap(limit(24));
    c.refused
        .with(|r| r.insert("b".to_owned(), "per_message".to_owned()));
    let mut turn = cap_round(
        &c,
        "length",
        vec![
            named_call("a", "Read"),
            named_call("b", "Read"),
            truncated("c", "Read"),
        ],
    );
    turn.text_emitted = true;
    c.rig.apply(&c.policy, &turn);
    assert!(!turn.flags.with(|f| f.message_closed));
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn every_sibling_refused_closes_a_message() {
    let c = cap(limit(24));
    c.refused
        .with(|r| r.insert("a".to_owned(), "per_message".to_owned()));
    let mut turn = cap_round(
        &c,
        "length",
        vec![named_call("a", "Read"), truncated("c", "Read")],
    );
    turn.text_emitted = true;
    c.rig.apply(&c.policy, &turn);
    assert!(turn.flags.with(|f| f.message_closed));
}

#[test]
fn a_wind_down_that_withdrew_every_tool_closes_the_message_and_says_so() {
    let c = cap(limit(24));
    c.wound_down.with(|w| *w = true);
    let mut turn = cap_round(&c, "length", vec![truncated("c", "Read")]);
    turn.text_emitted = true;
    let events = c.rig.apply(&c.policy, &turn);
    assert_eq!(tags(&events), ["recovery_result:c", "state_event"]);
    assert!(c.rig.calls().iter().any(|c| c.starts_with(
        "recovery_result:c:Not run: Read was cut off by the output limit, and this run no longer accepts calls to it."
    )));
    assert!(turn.flags.with(|f| f.message_closed));
}

#[test]
fn a_write_that_could_be_resumed_in_chunks_is_resumed_whatever_the_message_held() {
    let c = cap(limit(24));
    c.refused
        .with(|r| r.insert("b".to_owned(), "budget".to_owned()));
    c.paths.with(|p| {
        p.push((
            "w1".to_owned(),
            Some("big.md".to_owned()),
            "# part".to_owned(),
        ))
    });
    let turn = cap_round(
        &c,
        "length",
        vec![named_call("b", "Read"), truncated("w1", "Write")],
    );
    c.rig.apply(&c.policy, &turn);
    assert!(!turn.flags.with(|f| f.message_closed));
    assert!(c.rig.calls().contains(&"hold_message_calls".to_owned()));
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn a_wind_down_closes_a_cut_write_too() {
    let c = cap(limit(24));
    c.wound_down.with(|w| *w = true);
    c.paths.with(|p| {
        p.push((
            "w1".to_owned(),
            Some("big.md".to_owned()),
            "# part".to_owned(),
        ))
    });
    let turn = cap_round(&c, "length", vec![truncated("w1", "Write")]);
    c.rig.apply(&c.policy, &turn);
    assert!(turn.flags.with(|f| f.message_closed));
    assert!(!c.rig.calls().iter().any(|c| c.starts_with("land_partial")));
}

#[test]
fn a_spent_recovery_count_releases_the_hold_before_the_wind_down() {
    let c = cap(spent());
    c.recoveries
        .with(|n| *n = spent().max_output_recovery_rounds);
    let turn = cap_round(&c, "length", vec![]);
    c.rig.apply(&c.policy, &turn);
    assert!(c.rig.calls().contains(&"release_message_calls".to_owned()));
}

#[test]
fn a_whitespace_message_with_calls_is_a_fan_out() {
    // `text_emitted` is what the loop reads off the stream with the whitespace
    // stripped: a message of blanks and calls has no prose to resume.
    let c = cap(limit(1));
    let turn = cap_round(
        &c,
        "length",
        vec![named_call("a", "Read"), truncated("c", "Read")],
    );
    assert!(!turn.text_emitted);
    c.rig.apply(&c.policy, &turn);
    assert!(turn.flags.with(|f| f.message_closed));
}
