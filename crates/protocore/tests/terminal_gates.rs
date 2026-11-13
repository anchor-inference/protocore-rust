// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The gates of a terminal dispatch (`terminal_call_gate`): the candidate a
//! veto preserves, the one re-veto of a regressed repair, the host's
//! pre-dispatch verify and its latch.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::ToolCall;
use protocore::ports::HostValue;
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::runtime::query::terminal::{
    PreDispatchVerifyTrigger, SelfVerifyState, TERMINAL_CANDIDATE_REVETO_FALLBACK,
    TerminalVetoKind, count_terminal_answer_cited_refs, pre_dispatch_terminal_verify_applies,
    resolve_terminal_candidate_corrective, terminal_call_gate, terminal_candidate_hash,
};
use protocore::runtime::query_engine::QueryEngine;
use serde_json::json;

fn engine(rc: LoopConstants, trigger: Option<PreDispatchVerifyTrigger>) -> (QueryEngine, CallCx) {
    let rig = harness::rig();
    let mut config = (*rig.engine.config()).clone();
    config.expected_terminal_tool = Some("Finalize".into());
    config.rc = Arc::new(rc);
    if trigger.is_some() {
        config.pre_dispatch_terminal_verify_trigger = Some(HostValue::new(()));
    }
    config.pre_dispatch_terminal_verify_call = trigger;
    rig.engine.set_config(config);
    let (drive, _pull) = NativeDrive::open();
    let cx = rig.engine.call_cx(drive, DriveId::next());
    (rig.engine, cx)
}

fn finalize(message: &str) -> ToolCall {
    serde_json::from_value(json!({
        "id": "c1", "name": "Finalize",
        "arguments": {"message": message, "refs": ["a", " ", 3, "b"]},
    }))
    .unwrap()
}

fn state(engine: &QueryEngine) -> SelfVerifyState {
    engine
        .slots()
        .with_unwitnessed(|s: &mut SelfVerifyState| s.clone())
}

fn preserving() -> LoopConstants {
    LoopConstants {
        terminal_candidate_preserve_enabled: true,
        terminal_answer_min_message_chars: 10,
        finalize_prose_gate_enabled: false,
        ..LoopConstants::default()
    }
}

#[test]
fn a_vetoed_substantive_draft_is_kept_and_a_regression_revetoed_once() {
    let (engine, _cx) = engine(preserving(), None);
    let draft = finalize("  a full answer with enough characters  ");
    let kept = resolve_terminal_candidate_corrective(&engine, &draft, Some("fix the refs".into()));
    assert_eq!(kept.as_deref(), Some("fix the refs"));
    let candidate = state(&engine).candidate.unwrap();
    assert_eq!(candidate["message_chars"], json!(36));
    assert_eq!(
        candidate["candidate_hash"],
        json!(terminal_candidate_hash(
            "a full answer with enough characters"
        ))
    );
    assert_eq!(
        candidate["veto_reason"],
        json!("pre_dispatch_terminal_verify")
    );
    // A regressed repair: re-vetoed once with the fallback, then let through.
    let short = finalize("ok");
    assert_eq!(
        resolve_terminal_candidate_corrective(&engine, &short, None).as_deref(),
        Some(TERMINAL_CANDIDATE_REVETO_FALLBACK)
    );
    assert!(state(&engine).candidate_reveto_used);
    assert_eq!(
        resolve_terminal_candidate_corrective(&engine, &short, None),
        None
    );
    // A substantive repair defers to the verdict.
    assert_eq!(
        resolve_terminal_candidate_corrective(&engine, &draft, Some(String::new())).as_deref(),
        Some("")
    );
}

#[test]
fn the_repair_turn_gate_revetoes_a_regression_with_its_own_kind() {
    let (engine, cx) = engine(preserving(), None);
    resolve_terminal_candidate_corrective(
        &engine,
        &finalize("a full answer with enough characters"),
        Some("no".into()),
    );
    let veto = terminal_call_gate(&engine, &cx, &finalize(""))
        .unwrap()
        .unwrap();
    assert_eq!(veto.kind, TerminalVetoKind::CandidateReveto);
    assert_eq!(veto.error_kind, "terminal_candidate_repair_reveto");
    assert_eq!(veto.recovery, "terminal_candidate_repair");
    assert_eq!(veto.turn, TERMINAL_CANDIDATE_REVETO_FALLBACK);
    assert!(
        terminal_call_gate(&engine, &cx, &finalize(""))
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_pre_dispatch_verify_vetoes_once_and_debits_the_shared_budget() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let trigger: PreDispatchVerifyTrigger = Arc::new(move |_, call: &ToolCall| {
        seen.fetch_add(1, Ordering::SeqCst);
        assert_eq!(call.name, "Finalize");
        Ok(Some("cite what you read".into()))
    });
    let rc = LoopConstants {
        pre_dispatch_terminal_verify_enabled: true,
        pre_terminal_self_verify_max_extra_turns: 1,
        finalize_prose_gate_enabled: false,
        ..LoopConstants::default()
    };
    let (engine, cx) = engine(rc, Some(trigger));
    let call = finalize("answer");
    assert!(pre_dispatch_terminal_verify_applies(&engine, &call));
    let veto = terminal_call_gate(&engine, &cx, &call).unwrap().unwrap();
    assert_eq!(veto.kind, TerminalVetoKind::PreDispatch);
    assert_eq!(veto.turn, "cite what you read");
    assert!(veto.veto_error.contains("It was NOT submitted"));
    let s = state(&engine);
    assert!(s.pre_dispatch_used);
    assert_eq!(s.extra_turns_used, 1);
    assert!(!pre_dispatch_terminal_verify_applies(&engine, &call));
    assert!(terminal_call_gate(&engine, &cx, &call).unwrap().is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(count_terminal_answer_cited_refs(&call), 2);
}

#[test]
fn a_trigger_without_the_bindings_call_is_loud() {
    let rc = LoopConstants {
        pre_dispatch_terminal_verify_enabled: true,
        finalize_prose_gate_enabled: false,
        ..LoopConstants::default()
    };
    let (engine, cx) = engine(rc, None);
    let mut config = (*engine.config()).clone();
    config.pre_dispatch_terminal_verify_trigger = Some(HostValue::new(()));
    engine.set_config(config);
    let error = terminal_call_gate(&engine, &cx, &finalize("x")).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("pre_dispatch_terminal_verify_trigger"),
        "{error}"
    );
}
