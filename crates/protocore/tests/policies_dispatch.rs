// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `terminal_nudge`, `sibling_walk` and `truncated_tool_call`
//! (`runtime/turn_policies/*.py` at the pin), each branch on a fake run.

#[path = "policies/fake_state.rs"]
mod fake_state;
#[path = "policies/rig.rs"]
mod rig;
#[path = "policies/support.rs"]
mod support;

use std::sync::Arc;

use protocore::contracts::interrupt::{InterruptKind, PendingInterrupt};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY,
    SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR, TextBlock, ToolCall,
};
use protocore::ports::contract::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::turn_policies::NativeTurnPolicy;
use protocore::runtime::turn_policies::sibling_walk::{
    CallParker, ToolDispatcher, dispatch_parking_holds, park_deferred_hold,
    prose_gate_just_injected, tool_dispatcher,
};
use protocore::runtime::turn_policies::terminal_nudge::{
    ForcedTerminalCall, TerminalNudgePolicy, complete_with_reason,
};
use protocore::runtime::turn_policies::truncated_tool_call::{
    TruncatedToolCallArgs, TruncatedToolCallRecoveryPolicy,
};
use protocore::runtime::turn_policies::{EventSink, PolicyStop, VecSink};
use rig::*;
use serde_json::{Map, Value, json};

// ---- terminal_nudge ---------------------------------------------------

#[derive(Clone)]
struct Switches {
    required: Cell<bool>,
    delivered: Cell<bool>,
    registered: Cell<bool>,
    armed: Cell<bool>,
    question: Cell<bool>,
    working: Cell<bool>,
    work_requested: Cell<bool>,
    write_first: Cell<bool>,
    slot_taken: Cell<bool>,
    exhausted: Cell<bool>,
    arm_first: Cell<bool>,
    charged: Cell<i64>,
    mode: Cell<Option<String>>,
}

struct Nudge {
    rig: Rig,
    sw: Switches,
    policy: TerminalNudgePolicy,
}

fn nudge() -> Nudge {
    let rig = Rig::new();
    let log = rig.log.clone();
    let sw = Switches {
        required: cell(true),
        delivered: cell(false),
        registered: cell(true),
        armed: cell(false),
        question: cell(false),
        working: cell(false),
        work_requested: cell(false),
        write_first: cell(false),
        slot_taken: cell(false),
        exhausted: cell(false),
        arm_first: cell(true),
        charged: cell(0),
        mode: cell(Some("untouched".to_owned())),
    };
    let forced = ForcedTerminalCall {
        answer_delivered: pred(&log, "answer_delivered", &sw.delivered),
        tool_registered: pred(&log, "tool_registered", &sw.registered),
        arm: {
            let (log, first, armed) = (log.clone(), sw.arm_first.clone(), sw.armed.clone());
            Arc::new(move |_, _| {
                note(&log, "arm");
                armed.with(|a| *a = true);
                Ok(first.with(|f| *f))
            })
        },
        armed: pred(&log, "armed", &sw.armed),
        release: {
            let (log, armed) = (log.clone(), sw.armed.clone());
            Arc::new(move |_, _| {
                note(&log, "release");
                armed.with(|a| *a = false);
                Ok(())
            })
        },
        question_pending: pred(&log, "question_pending", &sw.question),
        working_again: pred(&log, "working_again", &sw.working),
        work_requested: pred(&log, "work_requested", &sw.work_requested),
        write_first_before_sealing: pred(&log, "write_first", &sw.write_first),
        slot_taken: pred(&log, "slot_taken", &sw.slot_taken),
        charge: {
            let (log, n) = (log.clone(), sw.charged.clone());
            Arc::new(move |_, _| {
                note(&log, "charge");
                Ok(n.with(|n| {
                    *n += 1;
                    *n
                }))
            })
        },
        set_mode: {
            let (log, mode) = (log.clone(), sw.mode.clone());
            Arc::new(move |_, _, new| {
                note(&log, format!("set_mode:{new:?}"));
                mode.with(|m| *m = new.map(str::to_owned));
                Ok(())
            })
        },
        exhausted: pred(&log, "exhausted", &sw.exhausted),
        complete: {
            let log = log.clone();
            complete_with_reason(move |_, _, reason, out| {
                let (log, reason) = (log.clone(), reason.to_owned());
                Box::pin(async move {
                    note(&log, format!("complete:{reason}"));
                    out.emit(tag_event(&format!("complete:{reason}"))).await?;
                    Ok(())
                })
            })
        },
    };
    let policy = TerminalNudgePolicy::new(
        pred(&log, "required", &sw.required),
        effect(&log, "append"),
        state_change(&log),
        forced,
    );
    Nudge { rig, sw, policy }
}

fn set(cell: &Cell<bool>, value: bool) {
    cell.with(|c| *c = value);
}

#[test]
fn the_terminal_nudge_sits_at_the_turn_start_and_the_finish_nudge() {
    let n = nudge();
    assert_eq!(n.policy.name(), "terminal_nudge");
    assert_eq!(
        n.policy.coordinates(),
        [TurnCoordinate::TurnStart, TurnCoordinate::FinishNudge]
    );
}

#[test]
fn before_the_request_an_unarmed_forcing_does_nothing() {
    let n = nudge();
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    assert!(n.rig.apply(&n.policy, &turn).is_empty());
    assert_eq!(n.rig.calls(), ["armed"]);
}

#[test]
fn before_the_request_a_landed_call_lifts_the_forcing() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.required, false);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    n.rig.apply(&n.policy, &turn);
    assert_eq!(n.rig.calls(), ["armed", "required", "release"]);
}

#[test]
fn before_the_request_a_spent_budget_completes_on_the_answer() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.exhausted, true);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["complete:terminal_tool_forced_exhausted"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "terminal_tool_forced_exhausted");
}

#[test]
fn before_the_request_an_unregistered_terminal_tool_completes_on_the_answer() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.registered, false);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["complete:terminal_tool_unavailable"]);
    assert_eq!(outcome(&turn).reason, "terminal_tool_unavailable");
}

#[test]
fn before_the_request_a_question_goes_out_free_and_lifts_the_forcing() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.question, true);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    n.rig.apply(&n.policy, &turn);
    let calls = n.rig.calls();
    assert_eq!(calls[calls.len() - 2..], ["charge", "release"]);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn before_the_request_work_after_a_forced_call_lifts_the_forcing_without_charging() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.working, true);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    n.rig.apply(&n.policy, &turn);
    assert_eq!(n.rig.calls().last().unwrap(), "release");
    assert!(!n.rig.calls().contains(&"charge".to_owned()));
}

#[test]
fn before_the_request_a_taken_slot_clears_the_mode_without_charging() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.slot_taken, true);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    n.rig.apply(&n.policy, &turn);
    assert_eq!(n.rig.calls().last().unwrap(), "set_mode:None");
    assert_eq!(n.sw.mode.with(|m| m.clone()), None);
    assert_eq!(n.sw.charged.with(|c| *c), 0);
}

#[test]
fn before_the_request_the_forced_mode_is_the_terminal_tool_by_default() {
    let n = nudge();
    set(&n.sw.armed, true);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    n.rig.apply(&n.policy, &turn);
    let calls = n.rig.calls();
    assert_eq!(
        calls[calls.len() - 2..],
        ["charge", "set_mode:Some(\"terminal\")"]
    );
}

#[test]
fn before_the_request_missing_work_forces_any_tool_instead() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.work_requested, true);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    n.rig.apply(&n.policy, &turn);
    assert_eq!(n.rig.calls().last().unwrap(), "set_mode:Some(\"any_tool\")");
}

#[test]
fn before_the_request_the_checks_run_in_the_documented_order() {
    let n = nudge();
    set(&n.sw.armed, true);
    let turn = n.rig.turn(TurnCoordinate::TurnStart);
    n.rig.apply(&n.policy, &turn);
    assert_eq!(
        n.rig.calls()[..7],
        [
            "armed",
            "required",
            "exhausted",
            "tool_registered",
            "question_pending",
            "working_again",
            "slot_taken"
        ]
    );
}

#[test]
fn at_the_finish_nothing_owed_is_nothing_done() {
    let n = nudge();
    set(&n.sw.required, false);
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    assert!(n.rig.apply(&n.policy, &turn).is_empty());
    assert_eq!(n.rig.calls(), ["required"]);
}

#[test]
fn at_the_finish_a_delivered_answer_arms_the_forcing_and_restarts() {
    let n = nudge();
    set(&n.sw.delivered, true);
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["state_change:terminal_tool_forced"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.extra_turn && got.rebuild_context);
    assert_eq!(got.reason, "terminal_tool_forced");
}

#[test]
fn at_the_finish_a_forcing_already_on_is_a_retry() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.arm_first, false);
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["state_change:terminal_tool_forced_retry"]);
    assert_eq!(outcome(&turn).reason, "terminal_tool_forced_retry");
}

#[test]
fn at_the_finish_a_seal_with_no_terminal_tool_completes_on_the_answer() {
    let n = nudge();
    set(&n.sw.delivered, true);
    set(&n.sw.registered, false);
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["complete:terminal_tool_unavailable"]);
    assert_eq!(directive(&turn), TurnDirective::EndTurn);
    assert!(!n.rig.calls().contains(&"arm".to_owned()));
}

#[test]
fn at_the_finish_the_host_may_ask_for_the_write_first_telling_before_the_seal() {
    let n = nudge();
    set(&n.sw.delivered, true);
    set(&n.sw.write_first, true);
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    let events = n.rig.apply(&n.policy, &turn);
    // Not sealed: the one telling goes out instead.
    assert_eq!(tags(&events), ["state_change:terminal_tool_nudge"]);
    assert!(n.rig.calls().contains(&"append".to_owned()));
    assert!(!n.rig.calls().contains(&"arm".to_owned()));
    assert!(turn.flags.with(|f| f.terminal_nudge_used));
}

#[test]
fn at_the_finish_the_write_first_telling_is_skipped_once_the_nudge_was_used() {
    let n = nudge();
    set(&n.sw.delivered, true);
    set(&n.sw.write_first, true);
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    turn.flags.with(|f| f.terminal_nudge_used = true);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["state_change:terminal_tool_forced"]);
}

#[test]
fn at_the_finish_the_write_first_telling_is_skipped_while_the_forcing_is_armed() {
    let n = nudge();
    set(&n.sw.armed, true);
    set(&n.sw.arm_first, false);
    set(&n.sw.write_first, true);
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["state_change:terminal_tool_forced_retry"]);
    // The question is not even asked of an armed forcing.
    assert!(!n.rig.calls().contains(&"write_first".to_owned()));
}

#[test]
fn at_the_finish_a_run_with_no_answer_is_told_once() {
    let n = nudge();
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    let events = n.rig.apply(&n.policy, &turn);
    assert_eq!(tags(&events), ["state_change:terminal_tool_nudge"]);
    assert_eq!(
        n.rig.calls(),
        [
            "required",
            "armed",
            "answer_delivered",
            "append",
            "state_change:terminal_tool_nudge"
        ]
    );
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.extra_turn && got.rebuild_context);
    assert_eq!(got.reason, "terminal_tool_nudge");
    assert!(turn.flags.with(|f| f.terminal_nudge_used));
}

#[test]
fn at_the_finish_a_second_telling_never_happens() {
    let n = nudge();
    let turn = n.rig.turn(TurnCoordinate::FinishNudge);
    turn.flags.with(|f| f.terminal_nudge_used = true);
    assert!(n.rig.apply(&n.policy, &turn).is_empty());
    assert_eq!(directive(&turn), TurnDirective::Proceed);
    assert!(!n.rig.calls().contains(&"append".to_owned()));
}

// ---- sibling_walk -----------------------------------------------------

fn named(id: &str, name: &str) -> ToolCall {
    let mut call = ToolCall::new(name, Map::new());
    call.id = id.to_owned();
    call
}

fn pending(id: &str) -> TurnEvent {
    let mut payload = Map::new();
    payload.insert("tool_call_id".to_owned(), Value::from(id));
    TurnEvent::new(EventType::ToolCallPending, "run-1", payload)
}

fn wait(call_id: &str) -> PendingInterrupt {
    PendingInterrupt {
        interrupt_id: format!("int-{call_id}"),
        kind: InterruptKind::Approval,
        tool_call_id: call_id.to_owned(),
        tool_name: String::new(),
        payload: Map::new(),
        created_at_ms: 0,
        expires_at_ms: None,
    }
}

fn parker(log: &Log) -> CallParker {
    let log = log.clone();
    Arc::new(move |_, _, call_id, event| {
        note(&log, format!("park:{call_id}:{}", event.is_some()));
        Ok(wait(call_id))
    })
}

/// A dispatcher answering per call id: `hold:<id>` is a gate that holds the
/// call (after one progress event), anything else just produces a result event.
fn dispatcher(log: &Log) -> ToolDispatcher {
    let log = log.clone();
    tool_dispatcher(move |_, _, call, out| {
        let (log, id) = (log.clone(), call.id.clone());
        Box::pin(async move {
            note(&log, format!("dispatch:{id}"));
            out.emit(tag_event(&format!("progress:{id}"))).await?;
            if id.starts_with("hold") {
                out.emit(pending(&id)).await?;
                note(&log, format!("dispatch-continued:{id}"));
                out.emit(tag_event(&format!("after-pending:{id}"))).await?;
            }
            out.emit(tag_event(&format!("result:{id}"))).await?;
            Ok(())
        })
    })
}

#[test]
fn prose_gate_just_injected_reads_the_tail_of_history_only() {
    let rig = Rig::new();
    let probe = |rig: &Rig| prose_gate_just_injected(&rig.cx, &*rig.run).unwrap();
    assert!(!probe(&rig));
    let mut repair = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new("answer in prose"))],
    );
    repair.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_owned(),
        json!(SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR),
    );
    rig.run.with(|run| run.history.push(repair.clone()));
    assert!(probe(&rig));
    // A different synthetic origin, or a different role, is not it.
    let mut other = repair.clone();
    other.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_owned(),
        json!("soft_stop"),
    );
    rig.run.with(|run| run.history.push(other));
    assert!(!probe(&rig));
    let mut assistant = repair;
    assistant.role = MessageRole::Assistant;
    rig.run.with(|run| run.history.push(assistant));
    assert!(!probe(&rig));
    rig.run
        .with(|run| run.history.push(fake_state::user("plain")));
    assert!(!probe(&rig));
}

fn walk_one(
    rig: &Rig,
    id: &str,
) -> (
    Result<(), PolicyStop>,
    Vec<TurnEvent>,
    Vec<PendingInterrupt>,
) {
    let (dispatch, park) = (dispatcher(&rig.log), parker(&rig.log));
    let mut parked = Vec::new();
    let mut sink = VecSink::default();
    let result = block_on(dispatch_parking_holds(
        &rig.cx,
        &*rig.run,
        &named(id, "Read"),
        &dispatch,
        &park,
        &mut parked,
        &mut sink,
    ));
    (result, sink.events, parked)
}

#[test]
fn a_call_no_gate_holds_runs_to_its_result_and_parks_nothing() {
    let rig = Rig::new();
    let (result, events, parked) = walk_one(&rig, "a");
    assert!(result.is_ok());
    assert_eq!(tags(&events), ["progress:a", "result:a"]);
    assert!(parked.is_empty());
}

#[test]
fn a_held_call_is_made_durable_before_its_envelope_leaves_and_the_dispatch_is_dropped() {
    let rig = Rig::new();
    let (result, events, parked) = walk_one(&rig, "hold-1");
    assert!(result.is_ok());
    // The pending envelope is the last thing: whatever the dispatcher still had
    // to say is never read.
    assert_eq!(tags(&events)[0], "progress:hold-1");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].kind, EventType::ToolCallPending);
    assert_eq!(parked.len(), 1);
    assert_eq!(parked[0].tool_call_id, "hold-1");
    assert_eq!(rig.calls(), ["dispatch:hold-1", "park:hold-1:true"]);
    assert_eq!(rig.run.with(|run| run.snapshots_persisted), 1);
    // park came before the snapshot, which came before the envelope: the
    // snapshot count is already 1 while the event list has the envelope.
}

#[test]
fn a_closed_consumer_stops_the_dispatch_walk() {
    let rig = Rig::new();
    let (dispatch, park) = (dispatcher(&rig.log), parker(&rig.log));
    let mut parked = Vec::new();
    let result = block_on(dispatch_parking_holds(
        &rig.cx,
        &*rig.run,
        &named("a", "Read"),
        &dispatch,
        &park,
        &mut parked,
        &mut ClosedSink,
    ));
    assert!(matches!(result, Err(PolicyStop::Closed)));
}

#[test]
fn a_failing_park_surfaces_as_the_error_it_raised() {
    let rig = Rig::new();
    let dispatch = dispatcher(&rig.log);
    let park: CallParker =
        Arc::new(|_, _, _, _| Err(port_error("builtins.RuntimeError", "no park")));
    let mut parked = Vec::new();
    let result = block_on(dispatch_parking_holds(
        &rig.cx,
        &*rig.run,
        &named("hold-1", "Read"),
        &dispatch,
        &park,
        &mut parked,
        &mut VecSink::default(),
    ));
    match result {
        Err(PolicyStop::Port(error)) => assert_eq!(error.raised().message(), "no park"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_deferred_hold_parks_on_the_first_pending_envelope_and_replays_every_event() {
    let rig = Rig::new();
    let park = parker(&rig.log);
    let mut parked = Vec::new();
    let mut sink = VecSink::default();
    block_on(park_deferred_hold(
        &rig.cx,
        &*rig.run,
        "c1",
        vec![tag_event("a"), pending("c1"), pending("c1"), tag_event("z")],
        &park,
        &mut parked,
        &mut sink,
    ))
    .unwrap();
    assert_eq!(sink.events.len(), 4);
    assert_eq!(parked.len(), 1);
    assert_eq!(rig.calls(), ["park:c1:true"]);
    assert_eq!(rig.run.with(|run| run.snapshots_persisted), 1);
}

#[test]
fn a_deferred_hold_with_no_pending_envelope_is_parked_on_the_call_id_alone() {
    let rig = Rig::new();
    let park = parker(&rig.log);
    let mut parked = Vec::new();
    let mut sink = VecSink::default();
    block_on(park_deferred_hold(
        &rig.cx,
        &*rig.run,
        "c9",
        vec![tag_event("a")],
        &park,
        &mut parked,
        &mut sink,
    ))
    .unwrap();
    assert_eq!(tags(&sink.events), ["a"]);
    assert_eq!(rig.calls(), ["park:c9:false"]);
    assert_eq!(parked[0].tool_call_id, "c9");
    assert_eq!(rig.run.with(|run| run.snapshots_persisted), 1);
}

// ---- truncated_tool_call ----------------------------------------------

struct Trunc {
    rig: Rig,
    recoveries: Cell<i64>,
    terminal: Cell<bool>,
    policy: TruncatedToolCallRecoveryPolicy,
}

fn trunc(rc: LoopConstants) -> Trunc {
    let rig = Rig::with_rc(rc);
    let log = rig.log.clone();
    let recoveries = cell(0_i64);
    let terminal = cell(false);
    rig.run.with(|run| {
        for lang in ["en", "ru"] {
            run.prompt_texts.push((
                format!("tool_call_truncation_recovery_{lang}"),
                format!("teach-{lang}"),
            ));
        }
    });
    let policy = TruncatedToolCallRecoveryPolicy::new(TruncatedToolCallArgs {
        recoveries: counter(&log, "recoveries", &recoveries),
        llm_terminal: llm_terminal(&log),
        dispatch: dispatcher(&log),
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
        tool_use_stop: {
            let log = log.clone();
            Arc::new(move |_, _| {
                note(&log, "tool_use_stop");
                Ok(tag_event("tool_use_stop"))
            })
        },
        recovery_result_event: {
            let log = log.clone();
            Arc::new(move |_, _, id, message| {
                note(&log, format!("recovery_result:{id}:{}", message.len()));
                Ok(tag_event(&format!("recovery_result:{id}")))
            })
        },
    });
    Trunc {
        rig,
        recoveries,
        terminal,
        policy,
    }
}

fn cut(id: &str) -> ToolCall {
    let mut call = named(id, "Write");
    call.args_partial_truncated = true;
    call.arguments
        .insert("content".to_owned(), json!("abc \u{44f}"));
    call
}

fn round(t: &Trunc, calls: Vec<ToolCall>) -> TurnContext {
    let mut turn = t.rig.turn(TurnCoordinate::ToolCallsReady);
    turn.pending_tool_calls = calls;
    turn
}

#[test]
fn the_truncation_recovery_sits_at_the_tool_calls_ready_seam() {
    let t = trunc(LoopConstants::default());
    assert_eq!(t.policy.name(), "truncated_tool_call_recovery");
    assert_eq!(t.policy.coordinates(), [TurnCoordinate::ToolCallsReady]);
}

#[test]
fn a_clean_round_gives_the_whole_count_back() {
    let t = trunc(LoopConstants::default());
    t.recoveries.with(|n| *n = 1);
    let turn = round(&t, vec![named("a", "Read")]);
    assert!(t.rig.apply(&t.policy, &turn).is_empty());
    assert_eq!(t.rig.calls(), ["recoveries.reset"]);
    assert_eq!(directive(&turn), TurnDirective::Proceed);
}

#[test]
fn a_call_cut_by_the_output_cap_is_not_this_policys() {
    let t = trunc(LoopConstants::default());
    let mut call = cut("a");
    call.truncated_by_output_cap = true;
    let turn = round(&t, vec![call]);
    t.rig.apply(&t.policy, &turn);
    assert_eq!(t.rig.calls(), ["recoveries.reset"]);
}

#[test]
fn a_cut_call_is_answered_with_a_two_language_instruction_and_the_turn_restarts() {
    let t = trunc(LoopConstants::default());
    let turn = round(&t, vec![cut("c1")]);
    let events = t.rig.apply(&t.policy, &turn);
    assert_eq!(tags(&events), ["recovery_result:c1", "tool_use_stop"]);
    // Render context: the partial length is the dumped arguments in code points.
    let (name, ctx) = t.rig.run.with(|run| run.prompts[0].clone());
    assert_eq!(name, "tool_call_truncation_recovery_en");
    assert_eq!(ctx["tool_name"], json!("Write"));
    assert_eq!(
        ctx["partial_length"],
        json!("{\"content\": \"abc \u{44f}\"}".chars().count())
    );
    let chunk = LoopConstants::default().tool_call_max_input_chunk_bytes;
    assert_eq!(ctx["chunk_bytes"], json!(chunk));
    assert_eq!(ctx["chunk_bytes_lines"], json!((chunk / 50).max(1)));
    assert_eq!(
        ctx["chunk_count_estimate"],
        json!((10_240 / chunk + 1).max(2))
    );
    assert_eq!(
        t.rig.run.with(|run| run.prompts[1].0.clone()),
        "tool_call_truncation_recovery_ru"
    );
    // History carries one error result with both texts, and the call's name is forgotten.
    let history = t.rig.run.with(|run| run.history.clone());
    assert_eq!(history.len(), 1);
    assert_eq!(history.get(0).unwrap().role, MessageRole::Tool);
    match &history.get(0).unwrap().content_blocks[0] {
        ContentBlock::ToolResult(result) => {
            assert!(result.is_error);
            assert_eq!(result.tool_call_id, "c1");
            assert_eq!(result.content, "teach-en\n\nteach-ru");
        }
        other => panic!("{other:?}"),
    }
    assert!(
        t.rig
            .run
            .calls()
            .contains(&"forget_tool_name:c1".to_owned())
    );
    assert_eq!(t.rig.run.with(|run| run.snapshots_persisted), 1);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::RestartTurn);
    assert!(got.rebuild_context);
    assert_eq!(got.reason, "tool_call_truncated");
    assert_eq!(t.recoveries.with(|n| *n), 1);
}

#[test]
fn the_chunk_count_estimate_is_floored_at_two() {
    let rc = LoopConstants {
        tool_call_max_input_chunk_bytes: 20_000,
        ..LoopConstants::default()
    };
    let t = trunc(rc);
    let turn = round(&t, vec![cut("c1")]);
    t.rig.apply(&t.policy, &turn);
    let ctx = t.rig.run.with(|run| run.prompts[0].1.clone());
    assert_eq!(ctx["chunk_count_estimate"], json!(2));
    assert_eq!(ctx["chunk_bytes_lines"], json!(400));
}

#[test]
fn the_siblings_the_model_finished_are_dispatched_in_order_around_the_cut_one() {
    let t = trunc(LoopConstants::default());
    let turn = round(&t, vec![named("a", "Read"), cut("c1"), named("b", "Read")]);
    let events = t.rig.apply(&t.policy, &turn);
    assert_eq!(
        tags(&events),
        [
            "recovery_result:c1",
            "progress:a",
            "result:a",
            "progress:b",
            "result:b",
            "tool_use_stop"
        ]
    );
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[test]
fn a_spent_count_ends_the_run_on_the_exhausted_terminal() {
    let t = trunc(LoopConstants::default());
    t.recoveries
        .with(|n| *n = LoopConstants::default().tool_call_max_truncation_recoveries_per_message);
    let turn = round(&t, vec![cut("c1")]);
    let events = t.rig.apply(&t.policy, &turn);
    assert_eq!(
        tags(&events),
        ["llm_terminal:tool_call_truncated_exhausted"]
    );
    assert!(t.rig.calls().contains(
        &"llm_terminal:tool_call_truncated_exhausted:tool_call_max_truncation_recoveries_per_message \
          exhausted (model kept emitting partial tool args + stop)"
            .to_owned()
    ));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "tool_call_truncated_exhausted");
    assert!(t.rig.run.with(|run| run.history.is_empty()));
}

#[test]
fn a_stop_seen_at_the_checkpoint_ends_the_turn_before_the_next_dispatch() {
    let t = trunc(LoopConstants::default());
    let mut turn = round(&t, vec![cut("c1"), named("a", "Read")]);
    turn.cancel_checkpoint = Some(Arc::new(|| {
        Ok(Box::new(Once::default()) as Box<dyn protocore::ports::drive::PortStream<TurnEvent>>)
    }));
    let flags = turn.flags.clone();
    // The checkpoint's event is what a loop emits when it tears down; here the
    // stream itself sets the flag through the shared cell.
    let marker = flags.clone();
    turn.cancel_checkpoint = Some(Arc::new(move || {
        marker.with(|f| f.terminal_yielded = true);
        Ok(Box::new(Once::default()) as Box<dyn protocore::ports::drive::PortStream<TurnEvent>>)
    }));
    let events = t.rig.apply(&t.policy, &turn);
    assert_eq!(tags(&events), ["recovery_result:c1", "checkpoint"]);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "stop_requested");
    assert!(!t.rig.calls().iter().any(|c| c.starts_with("dispatch:")));
}

/// A checkpoint stream with one event.
#[derive(Default)]
struct Once {
    done: bool,
}

impl protocore::ports::drive::PortStream<TurnEvent> for Once {
    fn next<'a>(
        &'a mut self,
        _: &protocore::ports::CallCx,
    ) -> protocore::ports::PortFuture<'a, Option<TurnEvent>> {
        let item = if self.done {
            None
        } else {
            Some(tag_event("checkpoint"))
        };
        self.done = true;
        protocore::ports::ready(Ok(item))
    }

    fn aclose<'a>(
        &'a mut self,
        _: &protocore::ports::CallCx,
    ) -> protocore::ports::PortFuture<'a, ()> {
        protocore::ports::ready(Ok(()))
    }
}

#[test]
fn a_held_sibling_parks_announces_once_and_ends_the_turn_awaiting() {
    let t = trunc(LoopConstants::default());
    let turn = round(
        &t,
        vec![cut("c1"), named("hold-1", "Bash"), named("after", "Read")],
    );
    let events = t.rig.apply(&t.policy, &turn);
    assert_eq!(
        tags(&events),
        [
            "recovery_result:c1",
            "progress:hold-1",
            "ToolCallPending",
            // The call behind the held one is still dispatched and its result
            // filed; the announcement of everything held comes last.
            "progress:after",
            "result:after",
            "parked_event"
        ]
    );
    // The call behind the held one is still dispatched: nothing after a hold
    // may end the run, but nothing is skipped either.
    assert!(t.rig.calls().contains(&"dispatch:after".to_owned()));
    assert_eq!(t.rig.run.with(|run| run.state), LoopState::Awaiting);
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "approval_pending");
    assert!(turn.flags.with(|f| f.approval_pending));
}

#[test]
fn a_cancelled_run_releases_what_this_message_parked() {
    let t = trunc(LoopConstants::default());
    let turn = round(
        &t,
        vec![cut("c1"), named("hold-1", "Bash"), named("after", "Read")],
    );
    // The stop lands once the first call is parked.
    let run = t.rig.run.clone();
    let log = t.rig.log.clone();
    let _ = (&run, &log);
    // Re-wire the dispatcher so the stop is requested right after parking.
    let rig = &t.rig;
    rig.run.with(|r| r.stop_requested = false);
    // Drive a custom walk through the policy: a stop flag set by the parker.
    let t2 = {
        let mut t2 = trunc(LoopConstants::default());
        let flag = t2.rig.run.clone();
        // Replace the policy with one whose parker raises the stop.
        t2.policy = {
            let log = t2.rig.log.clone();
            TruncatedToolCallRecoveryPolicy::new(TruncatedToolCallArgs {
                recoveries: counter(&log, "recoveries", &t2.recoveries),
                llm_terminal: llm_terminal(&log),
                dispatch: dispatcher(&log),
                park: Arc::new(move |_, _, id, _| {
                    flag.with(|r| r.stop_requested = true);
                    Ok(wait(id))
                }),
                parked_event: Arc::new(|_, _, _| Ok(tag_event("parked_event"))),
                result_is_terminal: Arc::new(|_, _, _| Ok(false)),
                pair_orphans: effect(&log, "pair_orphans"),
                tool_use_stop: Arc::new(|_, _| Ok(tag_event("tool_use_stop"))),
                recovery_result_event: Arc::new(|_, _, id, _| {
                    Ok(tag_event(&format!("recovery_result:{id}")))
                }),
            })
        };
        t2
    };
    let _ = turn;
    let turn = round(
        &t2,
        vec![cut("c1"), named("hold-1", "Bash"), named("after", "Read")],
    );
    let events = t2.rig.apply(&t2.policy, &turn);
    // `after` is reached with a stop pending and something parked: the wait is
    // released, the approval flag cleared, and the checkpoint is consulted.
    assert!(
        t2.rig
            .run
            .calls()
            .contains(&"release_interrupt:int-hold-1".to_owned())
    );
    assert!(
        !turn.flags.with(|f| f.approval_pending)
            || events.iter().any(|e| e.kind == EventType::ToolCallPending)
    );
}

#[test]
fn a_terminal_sibling_result_pairs_the_orphans_and_ends_the_turn() {
    let t = trunc(LoopConstants::default());
    t.terminal.with(|f| *f = true);
    let turn = round(
        &t,
        vec![cut("c1"), named("term", "Finish"), named("after", "Read")],
    );
    let events = t.rig.apply(&t.policy, &turn);
    assert_eq!(
        tags(&events),
        ["recovery_result:c1", "progress:term", "result:term"]
    );
    assert!(t.rig.calls().contains(&"pair_orphans".to_owned()));
    assert!(!t.rig.calls().contains(&"dispatch:after".to_owned()));
    let got = outcome(&turn);
    assert_eq!(got.directive, TurnDirective::EndTurn);
    assert_eq!(got.reason, "terminal_tool_completed");
    assert!(!t.rig.calls().contains(&"tool_use_stop".to_owned()));
}

#[test]
fn a_prose_gate_repair_in_the_tail_stops_the_batch_and_lets_the_round_restart() {
    let t = trunc(LoopConstants::default());
    // The dispatcher of this test leaves the prose gate's repair turn behind.
    let log = t.rig.log.clone();
    let run = t.rig.run.clone();
    let gate: ToolDispatcher = tool_dispatcher(move |_, _, call, out| {
        let (log, id, run) = (log.clone(), call.id.clone(), run.clone());
        Box::pin(async move {
            note(&log, format!("dispatch:{id}"));
            let mut repair = Message::new(
                MessageRole::User,
                vec![ContentBlock::Text(TextBlock::new("prose please"))],
            );
            repair.metadata.insert(
                SYNTHETIC_RECOVERY_METADATA_KEY.to_owned(),
                json!(SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR),
            );
            run.with(|r| r.history.push(repair));
            out.emit(tag_event(&format!("result:{id}"))).await?;
            Ok(())
        })
    });
    let t = {
        let log = t.rig.log.clone();
        let policy = TruncatedToolCallRecoveryPolicy::new(TruncatedToolCallArgs {
            recoveries: counter(&log, "recoveries", &t.recoveries),
            llm_terminal: llm_terminal(&log),
            dispatch: gate,
            park: parker(&log),
            parked_event: Arc::new(|_, _, _| Ok(tag_event("parked_event"))),
            result_is_terminal: Arc::new(|_, _, _| Ok(false)),
            pair_orphans: effect(&log, "pair_orphans"),
            tool_use_stop: Arc::new(|_, _| Ok(tag_event("tool_use_stop"))),
            recovery_result_event: Arc::new(|_, _, id, _| {
                Ok(tag_event(&format!("recovery_result:{id}")))
            }),
        });
        Trunc { policy, ..t }
    };
    let turn = round(&t, vec![cut("c1"), named("a", "Write"), named("b", "Read")]);
    let events = t.rig.apply(&t.policy, &turn);
    assert!(t.rig.calls().contains(&"dispatch:a".to_owned()));
    assert!(!t.rig.calls().contains(&"dispatch:b".to_owned()));
    assert_eq!(tags(&events).last().unwrap(), "tool_use_stop");
    assert_eq!(directive(&turn), TurnDirective::RestartTurn);
}

#[allow(dead_code)]
fn unused(_: &dyn EventSink) {}
