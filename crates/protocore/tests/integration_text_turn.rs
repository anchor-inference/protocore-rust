// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The native turn of a text answer without tools, on the crate's in-memory
//! adapters: events, history, states, snapshots, stop and cancellation.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use harness::{collect, kinds, rig, rig_with, start};
use protocore::contracts::llm::{LLMRequest, LLMResponse};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::{PortError, PortFuture, native};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{AdmissionError, TurnError};
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Value, json};

fn user(text: &str) -> Message {
    Message::text_message(MessageRole::User, text)
}

#[tokio::test]
async fn a_text_turn_yields_the_events_of_the_reference_in_order() {
    let rig = rig();
    rig.llm
        .queue_response("hi there", StopReason::EndTurn, 0, 0);
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    assert_eq!(rig.engine.turn_count(), 1);
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    // The reference's sequence for this turn.
    assert_eq!(
        kinds(&events),
        [
            "state_changed",
            "hook_fired",
            "message_start",
            "tool_surface_advertised",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_stop"
        ]
    );
    assert_eq!(
        Value::Object(events[0].payload.clone()),
        json!({"from": "pending", "to": "running"})
    );
    assert_eq!(
        Value::Object(events[1].payload.clone()),
        json!({"hook_event": "user_prompt_submit", "outcome": "success"})
    );
    assert_eq!(
        Value::Object(events[2].payload.clone()),
        json!({"turn_id": "turn-r-1-1", "model": "m", "role": "assistant"})
    );
    // The pin's advertisement of the empty surface; whether it describes the
    // surface depends on what this process told the session before.
    let mut advert = events[3].payload.clone();
    assert!(
        advert
            .remove("tool_surface_described")
            .unwrap()
            .is_boolean()
    );
    assert_eq!(
        Value::Object(advert),
        json!({
            "turn_id": "turn-r-1-1", "tool_count": 0, "tool_names": [],
            "tool_surface_digest": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "discovered_tool_names": [], "configured_pinned_tool_names": [],
            "forced_pinned_tool_names": ["Agent", "Bash", "Edit", "Glob", "Grep", "Read", "Write"],
            "deferred_tool_groups": [], "deferred_tool_count": 0, "tool_deferral_reasons": [],
            "tool_groups": [], "retrieval_top_k": 0, "argument_names": {}, "tools": [],
        })
    );
    assert_eq!(
        Value::Object(events[5].payload.clone()),
        json!({"turn_id": "turn-r-1-1", "block_idx": 0, "delta": {"type": "text_delta", "text": "hi there"}})
    );
    assert_eq!(
        Value::Object(events[7].payload.clone()),
        json!({
            "turn_id": "turn-r-1-1", "stop_reason": "end_turn",
            "tokens_used": {"input": 0, "output": 0, "total": 0, "cache_read": 0, "cache_creation": 0},
            "cache_hit_rate": 0.0, "has_final_answer": true, "refused_tool_calls_count": 0, "outcome": "completed", "cause": null,
            "leftover_queued": [], "recoverable_after": null,
        })
    );
    assert_eq!(rig.engine.state(), LoopState::Completed);
    let history = rig.engine.history();
    assert_eq!(history.len(), 2);
    assert_eq!(history.get(1).unwrap().text(), "hi there");
    // The turn-start and the closing snapshot, both on the event stream.
    assert_eq!(rig.snapshots.taken.load(Ordering::SeqCst), 2);
    let stream = rig.events.stream_for("t", "r");
    assert_eq!(stream.len(), 2);
    assert!(stream.iter().all(|e| e.name == "state_snapshot"));
    assert_eq!(stream[1].payload["snapshot"]["state"], json!("completed"));
    assert!(!rig.engine.drive_active());
    // One request, of the history as it stood.
    assert_eq!(rig.llm.call_count(), 1);
}

#[tokio::test]
async fn a_continuation_needs_something_to_answer() {
    let rig = rig();
    assert_eq!(
        rig.engine.admit(None).unwrap_err(),
        AdmissionError::EmptyHistory
    );
    assert_eq!(rig.engine.turn_count(), 0);
}

#[tokio::test]
async fn a_stop_before_the_start_cancels_without_asking_the_model() {
    let rig = rig();
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    rig.engine.stop();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(kinds(&events), ["state_changed", "message_stop"]);
    assert_eq!(
        Value::Object(events[0].payload.clone()),
        json!({"from": "pending", "to": "cancelled", "reason": "stop_before_start"})
    );
    assert_eq!(events[1].payload["stop_reason"], json!("cancelled"));
    assert_eq!(events[1].payload["outcome"], json!("stopped"));
    assert_eq!(events[1].payload["turn_id"], json!("turn-r-1"));
    assert_eq!(rig.engine.state(), LoopState::Cancelled);
    assert_eq!(rig.llm.call_count(), 0);
}

/// A provider whose stream never opens.
struct Hangs;

impl LlmProvider for Hangs {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        native(std::future::pending())
    }
    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

#[tokio::test]
async fn a_cancel_on_a_native_await_ends_the_drive_with_no_event_and_the_closing_snapshot() {
    let rig = rig_with(Arc::new(Hangs), InMemoryLLMProvider::new());
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, drive, task) = harness::start_keeping(&rig.engine, admitted);
    let mut seen = Vec::new();
    while let Some(ev) = pull.next().await {
        let kind = ev.kind.as_str();
        seen.push(kind);
        if kind == "tool_surface_advertised" {
            break;
        }
    }
    assert!(rig.engine.drive_active());
    // `task.cancel()` of the drive.
    use protocore::ports::drive::DriveScope;
    drive.cancel().request();
    drop(drive);
    let rest = collect(&mut pull).await;
    let out = task.await.unwrap();
    assert!(matches!(out, Err(TurnError::Cancelled)), "{out:?}");
    assert!(rest.is_empty(), "{:?}", kinds(&rest));
    // No state change after the cancellation: RUNNING stays.
    assert_eq!(rig.engine.state(), LoopState::Running);
    assert_eq!(rig.snapshots.taken.load(Ordering::SeqCst), 2);
    assert!(!rig.engine.drive_active());
}

#[tokio::test]
async fn stop_from_another_task_hard_cancels_a_blocked_drive_and_from_inside_only_flags() {
    let rig = rig_with(Arc::new(Hangs), InMemoryLLMProvider::new());
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    while let Some(ev) = pull.next().await {
        if ev.kind.as_str() == "tool_surface_advertised" {
            break;
        }
    }
    let engine = rig.engine.clone();
    tokio::spawn(async move { engine.stop() }).await.unwrap();
    assert!(rig.engine.stop_requested());
    let rest = collect(&mut pull).await;
    assert!(rest.is_empty());
    assert!(matches!(task.await.unwrap(), Err(TurnError::Cancelled)));
}

#[tokio::test]
async fn rearm_returns_a_settled_engine_to_pending_with_its_history() {
    let rig = rig();
    rig.llm.queue_response("one", StopReason::EndTurn, 0, 0);
    let admitted = rig.engine.admit(Some(user("q1"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    rig.engine.rearm().unwrap();
    assert_eq!(rig.engine.state(), LoopState::Pending);
    assert_eq!(rig.engine.history().len(), 2);
    rig.llm.queue_response("two", StopReason::EndTurn, 0, 0);
    let admitted = rig.engine.admit(Some(user("q2"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(
        events.last().unwrap().payload["turn_id"],
        json!("turn-r-1-1")
    );
    assert_eq!(rig.engine.history().len(), 4);
}

#[tokio::test]
async fn the_engine_as_its_view_replaces_its_history_and_says_so() {
    use protocore::ports::drive::{DriveId, NativeDrive};
    use protocore::ports::history::HistorySnapshot;
    let rig = rig();
    rig.engine
        .set_history([user("a"), user("b")].into_iter().collect());
    let view = rig.engine.view();
    assert_eq!(view.config().run_id, "r");
    assert!(view.new_tool_call_id().starts_with("toolu_"));
    assert_eq!(view.new_tool_call_id().len(), 18);
    let (drive, _pull) = NativeDrive::open();
    let cx = rig.engine.call_cx(drive, DriveId::next());
    assert!(
        view.effective_tool_policy(&cx)
            .unwrap()
            .forced_pinned
            .contains("Agent")
    );
    assert!(view.effective_subagent_tool_allowlist().is_none());
    let err = view
        .replace_history(&cx, HistorySnapshot::new(), " ")
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("replace_history needs a reason"),
        "{err}"
    );
    let replacement: HistorySnapshot = [user("c")].into_iter().collect();
    let event = view
        .replace_history(&cx, replacement, "clear")
        .await
        .unwrap();
    assert_eq!(event.payload["messages_before"], json!(2));
    assert_eq!(event.payload["messages_after"], json!(1));
    assert_eq!(view.history(&cx).len(), 1);
    let stream = rig.events.stream_for("t", "r");
    assert_eq!(stream.last().unwrap().name, "history_replaced");
}

fn stream_event(name: &str, payload: Value) -> protocore::contracts::llm::LLMStreamEvent {
    protocore::contracts::llm::LLMStreamEvent {
        name: name.into(),
        payload: match payload {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        },
    }
}

/// `message_start`, a text block of three deltas `a`, `b`, `c`, its stop,
/// `message_stop`, and whatever `tail` adds after it.
fn three_delta_script(tail: &[(&str, Value)]) -> Vec<protocore::contracts::llm::LLMStreamEvent> {
    let mut script = vec![
        stream_event("message_start", json!({})),
        stream_event("content_block_start", json!({"kind": "text"})),
    ];
    for t in ["a", "b", "c"] {
        script.push(stream_event(
            "content_block_delta",
            json!({"kind": "text", "text": t}),
        ));
    }
    script.push(stream_event("content_block_stop", json!({})));
    script.push(stream_event(
        "message_stop",
        json!({"stop_reason": "end_turn"}),
    ));
    for (name, payload) in tail {
        script.push(stream_event(name, payload.clone()));
    }
    script
}

/// A stop made from the drive's own code (the flag alone) on the first
/// delta of three: the reference breaks out of the stream at the next delta
/// (`query.py:5436`), so one delta reaches the reader and `a` the history.
#[tokio::test]
async fn a_stop_flag_raised_during_the_stream_ends_at_the_cancel_checkpoint() {
    let rig = rig();
    rig.llm.queue_scripted_stream(three_delta_script(&[]));
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let mut events = Vec::new();
    while let Some(ev) = pull.next().await {
        let delta = ev.kind.as_str() == "content_block_delta";
        events.push(ev);
        if delta {
            rig.engine.stop_flag().set();
        }
    }
    task.await.unwrap().unwrap();
    let k = kinds(&events);
    let start_at = k.iter().position(|k| *k == "content_block_start").unwrap();
    assert_eq!(
        k[start_at..],
        [
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "state_changed",
            "message_stop"
        ]
    );
    assert_eq!(
        events[start_at + 1].payload["delta"],
        json!({"type": "text_delta", "text": "a"})
    );
    assert_eq!(
        Value::Object(events[start_at + 3].payload.clone()),
        json!({"from": "running", "to": "cancelled", "reason": "stop_requested"})
    );
    assert_eq!(events[start_at + 4].payload["outcome"], json!("stopped"));
    let history: Vec<(MessageRole, String)> = rig
        .engine
        .history()
        .iter()
        .map(|m| (m.role, m.text()))
        .collect();
    assert_eq!(
        history,
        [
            (MessageRole::User, "hello".to_string()),
            (MessageRole::Assistant, "a".to_string())
        ]
    );
    assert_eq!(rig.engine.state(), LoopState::Cancelled);
}

/// The finish delta ends the iteration over the stream (`query.py:5468`):
/// a usage envelope the provider sends after it is never read.
#[tokio::test]
async fn usage_sent_after_the_finish_is_not_read() {
    let rig = rig();
    rig.llm.queue_scripted_stream(three_delta_script(&[(
        "usage",
        json!({"input_tokens": 11, "output_tokens": 7}),
    )]));
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let usage = rig.engine.total_usage();
    assert_eq!((usage.input_tokens, usage.output_tokens), (0, 0));
    assert_eq!(rig.engine.history().last().unwrap().text(), "abc");
    assert_eq!(rig.engine.state(), LoopState::Completed);
}

/// The engine's attributes after a text turn, as the reference leaves them
/// (`ref_snapshot` of the pin: the same engine, provider and message).
#[tokio::test]
async fn a_text_turn_leaves_the_engine_state_the_reference_snapshot_reads() {
    let rig = rig();
    rig.llm
        .queue_response("hi there", StopReason::EndTurn, 0, 0);
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let settings = rig
        .engine
        .with_state_host(|s| s.last_step_settings.clone())
        .unwrap();
    assert_eq!(
        serde_json::to_value(&settings).unwrap(),
        json!({
            "turn_id": "turn-r-1-1", "attempt": 1, "model": "m", "provider_model": null,
            "provider_rung": 0, "thinking_enabled": false, "reasoning_effort": "low",
            "forced_tool": null,
            "tool_surface_digest": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "tool_count": 0,
            "tool_policy_digest": "a28cec3ba962a27d1c374d5a5c5b0ec118ef6ebcef8ef0d16815a717dd1609d8",
            "rules_mark": "1269979c", "execution_profile": "default", "run_mode": "direct",
            "max_output_tokens": 12288, "context_window": 49152, "max_turns_per_run": 200,
            "tool_timeout_seconds": 90.0, "request_manifest_id": null,
            "digest": "89907ce112ebf3fe23fe59206543d024cb2c907b3f32034c2cf9f89bee54e456",
            "changed": [],
        })
    );
    rig.engine.with_state_host(|s| {
        assert_eq!(s.skill_catalog_block.as_deref(), Some(""));
        assert_eq!(
            s.deferral
                .tool_deferral
                .as_ref()
                .map(|d| d.deferred_groups.clone()),
            Some(Vec::<String>::new())
        );
        assert!(s.deferral.restored_deferred_groups.is_none());
        assert_eq!(s.turns_since_last_byte_adding_mutation, 1);
        assert_eq!(s.request_overhead_tokens_raw, 0);
        assert_eq!(s.last_observed_prompt_tokens, 0);
        assert!(s.prompt_anchor.is_none());
        assert_eq!(s.token_estimate_calibration_model, "m");
        assert_eq!(s.deferral.tool_rules_mark, "1269979c");
    });
    assert_eq!(rig.engine.rc().token_estimate_calibration, 1.0);
    let budget = rig
        .engine
        .run_state()
        .with(|d| d.recovery_budget.clone())
        .and_then(|slot| slot.values(None).unwrap())
        .expect("minted by the turn");
    assert_eq!(
        Value::Object(budget.to_dict()),
        json!({"max_attempts": null, "max_seconds": null, "attempts": 0, "by_kind": {}, "started_at": null})
    );
}

/// `replace_history` with a live anchor and without one, against the pin
/// (the same ten messages, the last four kept, overhead 40, anchor 5000).
#[tokio::test]
async fn replace_history_rescales_a_live_anchor_and_resets_as_the_reference() {
    use protocore::ports::drive::{DriveId, NativeDrive};
    use protocore::ports::history::HistorySnapshot;
    use protocore::runtime::query_engine::state::PromptAnchor;
    for (anchored, expected) in [
        (
            true,
            json!({"payload": {"tenant_id": "t", "reason": "clear", "messages_before": 10, "messages_after": 4, "prompt_tokens_before": 5000, "prompt_tokens_after": 2024}, "anchor": ["m", 2024, 4], "backoff": [0, 0], "observed": 0, "epoch": 1, "len": 4, "now": 2024}),
        ),
        (
            false,
            json!({"payload": {"tenant_id": "t", "reason": "clear", "messages_before": 10, "messages_after": 4, "prompt_tokens_before": 1050, "prompt_tokens_after": 444}, "anchor": null, "backoff": [0, 0], "observed": 0, "epoch": 1, "len": 4, "now": 444}),
        ),
    ] {
        let rig = rig();
        let history: HistorySnapshot = (0..10)
            .map(|i| {
                let role = if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                };
                Message::text_message(role, format!("m{i} {}", "x".repeat(400)))
            })
            .collect();
        rig.engine.set_history(history.clone());
        rig.engine.with_state_host(|s| {
            s.request_overhead_tokens_raw = 40;
            s.compaction_backoff_left = 3;
            s.compaction_backoff_prompt_tokens = 7;
            s.last_observed_prompt_tokens = 5000;
            if anchored {
                s.prompt_anchor = Some(PromptAnchor {
                    model: "m".into(),
                    prompt_tokens: 5000,
                    prefix: history.clone(),
                });
            }
        });
        let epoch = rig.engine.with_state_host(|s| s.persisted_history_epoch);
        let kept: HistorySnapshot = (6..10)
            .map(|i| history.get_shared(i).unwrap().clone())
            .collect();
        let (drive, _pull) = NativeDrive::open();
        let cx = rig.engine.call_cx(drive, DriveId::next());
        let event = rig
            .engine
            .replace_history(&cx, kept, "clear")
            .await
            .unwrap();
        let got = rig.engine.with_state_host(|s| {
            json!({
                "payload": Value::Object(event.payload.clone()),
                "anchor": s.prompt_anchor.as_ref().map(|a| json!([a.model, a.prompt_tokens, a.prefix.len()])),
                "backoff": [s.compaction_backoff_left, s.compaction_backoff_prompt_tokens],
                "observed": s.last_observed_prompt_tokens,
                "epoch": s.persisted_history_epoch - epoch,
                "len": s.history.len(),
            })
        });
        let mut got = got;
        got["now"] = json!(rig.engine.prompt_tokens_now());
        assert_eq!(got, expected, "anchored={anchored}");
        assert!(
            rig.engine
                .with_state_host(|s| s.dispatched_history.is_none()
                    && s.compact_checkpoint.is_none()
                    && s.idle_compaction_probe.is_none())
        );
    }
}

/// `test_stop_self_cancel_safe_inside_run_task` of the pin, natively: a
/// provider with nothing queued answers an empty round, the stop flag is
/// raised from the drive's own consumer at the first event, and the turn
/// goes through `empty_model_turn` to the cancel checkpoint.
#[tokio::test]
async fn an_empty_round_after_a_self_stop_ends_at_the_cancel_checkpoint() {
    let rig = rig();
    let admitted = rig.engine.admit(Some(user("hi"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let mut events = Vec::new();
    while let Some(ev) = pull.next().await {
        rig.engine.stop_flag().set();
        events.push(ev);
    }
    task.await.unwrap().unwrap();
    assert_eq!(
        kinds(&events),
        [
            "state_changed",
            "hook_fired",
            "message_start",
            "tool_surface_advertised",
            "state_changed",
            "message_stop"
        ]
    );
    assert_eq!(events[4].payload["reason"], json!("stop_requested"));
    assert_eq!(
        events[5].payload["cause"],
        json!({"kind": "cancelled", "detail": "", "failure": null})
    );
    assert_eq!(events[5].payload["has_final_answer"], json!(false));
    assert_eq!(rig.engine.state(), LoopState::Cancelled);
    assert_eq!(rig.engine.history().len(), 1);
    assert!(!rig.engine.drive_active());
}

/// A usage envelope of the stream: the totals, the observed prompt, the
/// anchor, the calibration and the tree's work ledger, as the reference
/// folds it (`query.py:5470-5510`).
#[tokio::test]
async fn a_usage_envelope_is_folded_into_totals_anchor_calibration_and_ledger() {
    use protocore::contracts::llm::LLMStreamEvent;
    let rig = rig();
    let ev = |name: &str, payload: Value| LLMStreamEvent {
        name: name.into(),
        payload: payload.as_object().cloned().unwrap_or_default(),
    };
    rig.llm.queue_scripted_stream(vec![
        ev("message_start", json!({})),
        ev("content_block_start", json!({"kind": "text"})),
        ev(
            "content_block_delta",
            json!({"text": "answer", "kind": "text"}),
        ),
        ev("content_block_stop", json!({})),
        ev(
            "usage",
            json!({"input_tokens": 40, "output_tokens": 5, "cache_read_input_tokens": 8}),
        ),
        ev("message_stop", json!({"stop_reason": "end_turn"})),
    ]);
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let stop = &events.last().unwrap().payload;
    assert_eq!(
        stop["tokens_used"],
        json!({"input": 40, "output": 5, "total": 45, "cache_read": 8, "cache_creation": 0})
    );
    rig.engine.with_state_host(|s| {
        assert_eq!(s.last_observed_prompt_tokens, 40);
        let anchor = s.prompt_anchor.as_ref().unwrap();
        assert_eq!(
            (
                anchor.model.as_str(),
                anchor.prompt_tokens,
                anchor.prefix.len()
            ),
            ("m", 40, 1)
        );
    });
    let ledger = rig
        .engine
        .run_state()
        .with(|d| d.run_work_ledger.clone())
        .expect("minted at the first usage");
    assert_eq!(
        Value::Object(ledger.to_snapshot()),
        json!({"max_child_runs": 24, "max_tokens": 20000000, "child_runs_started": 0, "tokens_charged": 45, "charged_call_ids": []})
    );
    assert_eq!(rig.engine.rc().token_estimate_calibration, 2.5);
}

/// A provider that raises `RuntimeError("boom")` when asked to stream.
struct Boom;

impl LlmProvider for Boom {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        protocore::ports::ready(Err(PortError::exception(
            ["builtins.RuntimeError", "builtins.Exception"],
            "boom",
        )))
    }
    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

/// A provider crash is not an upstream failure: `provider_failure` takes it
/// to the internal-error terminal, as the pin (`ref_provider_error`).
#[tokio::test]
async fn a_provider_crash_ends_the_run_failed_with_an_internal_error() {
    let rig = rig_with(Arc::new(Boom), InMemoryLLMProvider::new());
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(
        kinds(&events),
        [
            "state_changed",
            "hook_fired",
            "message_start",
            "tool_surface_advertised",
            "state_changed",
            "error",
            "message_stop"
        ]
    );
    assert_eq!(
        Value::Object(events[4].payload.clone()),
        json!({"from": "running", "to": "failed", "reason": "internal_error"})
    );
    assert_eq!(
        Value::Object(events[5].payload.clone()),
        json!({"kind": "internal_error", "message": "boom"})
    );
    assert_eq!(
        Value::Object(events[6].payload.clone()),
        json!({"turn_id": "turn-r-1-1", "stop_reason": "error", "has_final_answer": false, "refused_tool_calls_count": 0, "outcome": "failed",
               "cause": {"kind": "internal_error", "detail": "boom", "failure": null},
               "leftover_queued": [], "recoverable_after": null})
    );
    assert_eq!(rig.engine.state(), LoopState::Failed);
    assert_eq!(rig.engine.history().len(), 1);
}

/// The request of a text turn, as the pin builds it (`ref_request`): the
/// system section first, the cache breakpoints, the reasoning controls and
/// the observability context.
#[tokio::test]
async fn the_request_carries_breakpoints_reasoning_and_observability_as_the_pin() {
    use protocore::tests_support::adapters::RecordedCall;
    let rig = rig();
    let mut config = (*rig.engine.config()).clone();
    config.system_prompt_sections = vec!["SYS".into()];
    rig.engine.set_config(config);
    rig.llm.queue_response("hi", StopReason::EndTurn, 0, 0);
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let calls = rig.llm.calls();
    let RecordedCall::Native(request) = &calls[0] else {
        panic!("a native request");
    };
    assert_eq!(request.model, "m");
    assert_eq!(request.max_tokens, 12288);
    let roles: Vec<&str> = request.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["system", "user"]);
    assert_eq!(request.messages[0].text(), "SYS");
    assert_eq!(
        Value::Object(request.extra.clone()),
        json!({
            "cache_breakpoints": [
                {"message_index": 0, "cache_control_type": "5m", "rationale": "system_prefix"},
                {"message_index": 1, "cache_control_type": "5m", "rationale": "trailing_message"}
            ],
            "enable_thinking": false,
            "reasoning_effort": "low"
        })
    );
    assert_eq!(
        serde_json::to_value(request.observability.as_ref().unwrap()).unwrap(),
        json!({"tenant_id": "t", "run_id": "r", "parent_run_id": null, "session_id": "s",
               "principal_id": null, "agent_id": null, "call_purpose": "run",
               "call_category": "agent_call", "cache_key": null})
    );
}

fn with_rc(rig: &harness::Rig, key: &str, value: Value) {
    use protocore::contracts::runtime_constants::LoopConstants;
    let mut config = (*rig.engine.config()).clone();
    let mut update = serde_json::Map::new();
    update.insert(key.into(), value);
    config.rc = Arc::new(LoopConstants::default().with_update(update).unwrap());
    rig.engine.set_config(config);
}

/// An empty finish with the re-drive budget at 0: the empty-completion
/// terminal, as the pin (`ref_empty`, max_redrives=0).
#[tokio::test]
async fn an_empty_finish_without_redrives_fails_with_no_answer() {
    let rig = rig();
    with_rc(&rig, "empty_completion_guard_max_redrives", json!(0));
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(
        kinds(&events),
        [
            "state_changed",
            "hook_fired",
            "message_start",
            "tool_surface_advertised",
            "state_changed",
            "error",
            "message_stop"
        ]
    );
    assert_eq!(
        events[4].payload["reason"],
        json!("no_answer_empty_completion")
    );
    assert_eq!(
        Value::Object(events[6].payload.clone()),
        json!({"turn_id": "turn-r-1-1", "stop_reason": "error", "has_final_answer": false, "refused_tool_calls_count": 0, "outcome": "failed",
               "cause": {"kind": "error", "detail": "", "failure": null}, "leftover_queued": [], "recoverable_after": null})
    );
    assert_eq!(rig.engine.state(), LoopState::Failed);
}

/// With a re-drive left the guard appends the pin's nudge pair and restarts
/// the turn from the rebuilt context; the second empty finish has no
/// re-drive left and fails with no answer.
#[tokio::test]
async fn an_empty_finish_with_a_redrive_appends_the_nudge_and_restarts() {
    let rig = rig();
    with_rc(&rig, "empty_completion_guard_max_redrives", json!(1));
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    let out = task.await.unwrap();
    assert!(out.is_ok(), "{out:?}");
    let reasons: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == protocore::runtime::events::types::EventType::StateChanged)
        .filter_map(|e| e.payload.get("reason"))
        .collect();
    assert!(
        reasons.contains(&&json!("empty_completion_redrive")),
        "{reasons:?}"
    );
    assert_eq!(
        **reasons.last().unwrap(),
        json!("no_answer_empty_completion")
    );
    let history = rig.engine.history();
    assert_eq!(history.get(1).unwrap().text(), "(empty)");
    assert_eq!(history.get(2).unwrap().text(), "Please continue.");
    assert_eq!(
        history.get(2).unwrap().metadata["protocore.synthetic_recovery"],
        json!("post_tool_empty_nudge")
    );
    assert_eq!(rig.engine.state(), LoopState::Failed);
}

/// A host cache observer that records every call, and raises when asked to.
struct Observer {
    seen: protocore::exec::lock::LevelLock<Vec<(String, i64, i64, i64)>>,
    raises: bool,
}

impl protocore::ports::policy::CacheObserver for Observer {
    fn record_run_cache_hit_rate(
        &self,
        _cx: &CallCx,
        tenant_id: &str,
        cache_read_tokens: i64,
        prompt_tokens: i64,
        cache_breakpoint_count: i64,
    ) -> Result<(), PortError> {
        self.seen.with(|seen| {
            seen.push((
                tenant_id.to_string(),
                cache_read_tokens,
                prompt_tokens,
                cache_breakpoint_count,
            ))
        });
        if self.raises {
            return Err(PortError::exception(
                [
                    "builtins.RuntimeError",
                    "builtins.Exception",
                    "builtins.BaseException",
                ],
                "observer down",
            ));
        }
        Ok(())
    }
}

fn observed_rig(raises: bool) -> (harness::Rig, Arc<Observer>) {
    let rig = rig();
    let observer = Arc::new(Observer {
        seen: protocore::exec::lock::LevelLock::new(protocore::exec::lock::Level::Cell, Vec::new()),
        raises,
    });
    let mut config = (*rig.engine.config()).clone();
    config.cache_observer = Some(observer.clone());
    rig.engine.set_config(config);
    rig.llm
        .queue_scripted_stream(three_delta_script_with_usage());
    (rig, observer)
}

/// The three deltas with a usage envelope after them, before the finish.
fn three_delta_script_with_usage() -> Vec<protocore::contracts::llm::LLMStreamEvent> {
    let mut script = three_delta_script(&[]);
    let at = script
        .iter()
        .position(|e| e.name == "content_block_stop")
        .unwrap();
    script.insert(
        at,
        stream_event(
            "usage",
            json!({"input_tokens": 400, "output_tokens": 7, "cache_read_input_tokens": 300}),
        ),
    );
    script
}

/// One observation per usage envelope, with the reference's arguments
/// (`query.py:5515-5525`; the pin gives `t`, 300, 400, 1 for this run).
#[tokio::test]
async fn the_cache_observer_sees_every_usage_envelope() {
    let (rig, observer) = observed_rig(false);
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(
        observer.seen.with(|seen| seen.clone()),
        [("t".to_string(), 300, 400, 1)]
    );
    assert_eq!(
        events.last().unwrap().payload["outcome"],
        json!("completed")
    );
}

/// An observer that raises fails the attempt like any raise inside the
/// stream: the reference ends the run on an internal error, with the text
/// streamed so far kept as a partial attempt.
#[tokio::test]
async fn a_cache_observer_that_raises_fails_the_attempt() {
    let (rig, observer) = observed_rig(true);
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(observer.seen.with(|seen| seen.len()), 1);
    let k = kinds(&events);
    assert_eq!(
        k[k.len() - 6..],
        [
            "content_block_delta",
            "content_block_delta",
            "content_block_delta",
            "state_changed",
            "error",
            "message_stop"
        ]
    );
    let n = events.len();
    assert_eq!(
        Value::Object(events[n - 3].payload.clone()),
        json!({"from": "running", "to": "failed", "reason": "internal_error"})
    );
    assert_eq!(
        Value::Object(events[n - 2].payload.clone()),
        json!({"kind": "internal_error", "message": "observer down"})
    );
    assert_eq!(
        events[n - 1].payload["cause"],
        json!({"kind": "internal_error", "detail": "observer down", "failure": null})
    );
    assert_eq!(rig.engine.history().last().unwrap().text(), "abc");
    assert_eq!(rig.engine.state(), LoopState::Failed);
}

/// A stream that sends one text delta and then nothing, for ever: a hung
/// provider with its connection still open.
struct OneThenSilence {
    sent: bool,
}

impl protocore::ports::drive::PortStream<protocore::ports::llm::StreamItem> for OneThenSilence {
    fn next<'a>(
        &'a mut self,
        _: &CallCx,
    ) -> PortFuture<'a, Option<protocore::ports::llm::StreamItem>> {
        if self.sent {
            return native(std::future::pending());
        }
        self.sent = true;
        protocore::ports::ready(Ok(Some(protocore::ports::llm::StreamItem::Event(
            stream_event("content_block_delta", json!({"kind": "text", "text": "a"})),
        ))))
    }
    fn aclose<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, ()> {
        protocore::ports::ready(Ok(()))
    }
}

struct GoesSilent;

impl LlmProvider for GoesSilent {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        protocore::ports::ready(Ok(
            Box::new(OneThenSilence { sent: false }) as ProviderStream
        ))
    }
    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

fn with_rc_values(rig: &harness::Rig, values: Value) {
    use protocore::contracts::runtime_constants::LoopConstants;
    let mut config = (*rig.engine.config()).clone();
    config.rc = Arc::new(
        LoopConstants::default()
            .with_update(values.as_object().cloned().unwrap())
            .unwrap(),
    );
    rig.engine.set_config(config);
}

const IDLE_MESSAGE: &str = "LLM stream idle for >0.2s (window=baseline, last_delta_seen=thinking=False) \u{2014} terminating";

/// A provider that goes silent after its first delta: the idle watchdog
/// ends the attempt with `LLMStreamIdleError`, classified as a timeout, and
/// with neither a retry nor a wind-down left the run fails on it with the
/// pin's events (`idle_without_retries_or_wind_down` of the binding's probe).
#[tokio::test]
async fn a_provider_that_goes_silent_fails_the_run_on_the_idle_watchdog() {
    let rig = rig_with(Arc::new(GoesSilent), InMemoryLLMProvider::new());
    with_rc_values(
        &rig,
        json!({
            "llm_stream_idle_timeout_seconds": 0.2,
            "llm_stream_stall_threshold_seconds": 0.05,
            "llm_transient_error_retry_max_attempts": 0,
            "soft_stop_enabled": false,
        }),
    );
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let k = kinds(&events);
    assert_eq!(
        k[3..],
        [
            "tool_surface_advertised",
            "content_block_start",
            "content_block_delta",
            "state_changed",
            "error",
            "message_stop"
        ]
    );
    let n = events.len();
    assert_eq!(
        Value::Object(events[n - 3].payload.clone()),
        json!({"from": "running", "to": "failed", "reason": "llm_stream_idle"})
    );
    assert_eq!(
        Value::Object(events[n - 2].payload.clone()),
        json!({"kind": "llm_stream_idle", "message": IDLE_MESSAGE, "classified_reason": "timeout",
               "retryable": true, "should_fallback": false})
    );
    let stop = &events[n - 1].payload;
    assert_eq!(
        stop["cause"],
        json!({"kind": "llm_stream_idle", "detail": IDLE_MESSAGE,
               "failure": {"reason": "timeout", "retryable": true, "should_fallback": false,
                           "retry_after_seconds": null, "provider_message": ""}})
    );
    assert_eq!(stop["recoverable_after"], json!(30.0));
    assert_eq!(rig.engine.state(), LoopState::Failed);
}

/// The budget is per wait: a provider that answers within it is never cut,
/// however long the round as a whole takes.
#[tokio::test]
async fn the_idle_budget_is_per_delta_and_spares_a_live_stream() {
    let rig = rig();
    with_rc_values(
        &rig,
        json!({"llm_stream_idle_timeout_seconds": 0.2, "llm_stream_stall_threshold_seconds": 0.05}),
    );
    rig.llm.queue_scripted_stream(three_delta_script(&[]));
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let mut events = Vec::new();
    while let Some(ev) = pull.next().await {
        // The consumer's time between deltas is not the stream's.
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        events.push(ev);
    }
    task.await.unwrap().unwrap();
    assert_eq!(rig.engine.state(), LoopState::Completed);
    assert_eq!(rig.engine.history().last().unwrap().text(), "abc");
}

/// A stream that ends without a finish is a cut round the reference resumes
/// (`OutputCapRecoveryPolicy`): the run asks the model to carry on rather
/// than complete on the partial.
#[tokio::test]
async fn a_round_without_a_finish_is_resumed() {
    let rig = rig();
    rig.llm.queue_scripted_stream(vec![stream_event(
        "content_block_delta",
        json!({"kind": "text", "text": "The total is EUR 12"}),
    )]);
    rig.llm.queue_response(".50", StopReason::EndTurn, 1, 1);
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert!(events.iter().any(|e| e.kind.as_str() == "state_changed"
        && e.payload.get("reason") == Some(&json!("max_output_token_recovery"))));
    assert_eq!(rig.llm.call_count(), 2);
    assert_eq!(rig.engine.state(), LoopState::Completed);
}

/// A provider that raises an `LLMProviderError` whose verdict a host read
/// field by field (an adapter's own taxonomy).
struct RaisesForeignVerdict;

impl LlmProvider for RaisesForeignVerdict {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        use protocore::contracts::llm::{ClassifiedFields, LlmError, LlmErrorKind, lift_verdict};
        let verdict = json!({"reason": "insufficient_quota", "retryable": "yes",
                             "retry_after_seconds": "2.5", "should_fallback": true,
                             "provider_message": "over capacity"});
        let mut error = LlmError::new(
            LlmErrorKind::Provider,
            "upstream refused",
            None,
            lift_verdict(true, verdict.as_object().unwrap()),
        );
        error.classified_fields = Some(Box::new(ClassifiedFields {
            reason: Some(json!("insufficient_quota")),
            retryable: Some(true),
            should_compress: Some(true),
            should_fallback: Some(true),
        }));
        protocore::ports::ready(Err(PortError::Exception(
            protocore::ports::Raised::new(LlmErrorKind::Provider.class_chain(), "upstream refused")
                .with_native(Arc::new(error)),
        )))
    }
    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

/// The error event carries the verdict as the raised error carried it, and
/// the cause the verdict lifted onto the contract (`foreign_verdict` of the
/// binding's probe, against the pin).
#[tokio::test]
async fn a_verdict_outside_the_enumeration_reaches_the_terminal_as_the_pins() {
    let rig = rig_with(Arc::new(RaisesForeignVerdict), InMemoryLLMProvider::new());
    with_rc_values(
        &rig,
        json!({"llm_transient_error_retry_max_attempts": 0, "soft_stop_enabled": false}),
    );
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let n = events.len();
    assert_eq!(
        Value::Object(events[n - 2].payload.clone()),
        json!({"kind": "llm_provider_error", "message": "upstream refused",
               "classified_reason": "insufficient_quota", "retryable": true,
               "should_compress": true, "should_fallback": true})
    );
    assert_eq!(
        events[n - 1].payload["cause"],
        json!({"kind": "llm_provider_error", "detail": "upstream refused",
               "failure": {"reason": "unknown", "retryable": true, "should_fallback": true,
                           "retry_after_seconds": 2.5, "provider_message": "over capacity"}})
    );
}

/// Usage counts read as `int(x)` reads them: floats truncated, strings
/// parsed, bools as 0 or 1, `a or b or c` by truthiness; a value `int()`
/// refuses fails the attempt with its error. The expected totals and errors
/// are the pin's for the same envelopes.
#[tokio::test]
async fn usage_counts_are_read_as_the_reference_converts_them() {
    let cases = [
        (
            json!({"input_tokens": 12.0, "output_tokens": "7",
                   "cache_read_input_tokens": " 3 ", "cache_read_tokens": 5}),
            Ok((12, 7, 3)),
        ),
        (
            json!({"input_tokens": 12.9, "output_tokens": true,
                   "cache_read_input_tokens": "0", "cache_read_tokens": 5}),
            Ok((12, 1, 0)),
        ),
        (json!({"input_tokens": "1_000"}), Ok((1000, 0, 0))),
        (
            json!({"input_tokens": "abc"}),
            Err("invalid literal for int() with base 10: 'abc'"),
        ),
        (
            json!({"input_tokens": null}),
            Err(
                "int() argument must be a string, a bytes-like object or a real number, not 'NoneType'",
            ),
        ),
    ];
    for (usage, expected) in cases {
        let rig = rig();
        rig.llm.queue_scripted_stream(vec![
            stream_event("content_block_delta", json!({"kind": "text", "text": "a"})),
            stream_event("usage", usage.clone()),
            stream_event("message_stop", json!({"stop_reason": "end_turn"})),
        ]);
        let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
        let (mut pull, task) = start(&rig.engine, admitted);
        let events = collect(&mut pull).await;
        task.await.unwrap().unwrap();
        match expected {
            Ok((input, output, cache_read)) => {
                let tokens = &events.last().unwrap().payload["tokens_used"];
                assert_eq!(
                    (&tokens["input"], &tokens["output"], &tokens["cache_read"]),
                    (&json!(input), &json!(output), &json!(cache_read)),
                    "{usage}"
                );
            }
            Err(message) => {
                let error = events
                    .iter()
                    .find(|e| e.kind.as_str() == "error")
                    .expect("an error event");
                assert_eq!(
                    Value::Object(error.payload.clone()),
                    json!({"kind": "internal_error", "message": message}),
                    "{usage}"
                );
            }
        }
    }
}

/// A provider whose stream is a fixed list of provider deltas.
struct Deltas(Vec<protocore::contracts::llm::ProviderDelta>);

struct DeltaStream(std::vec::IntoIter<protocore::contracts::llm::ProviderDelta>);

impl protocore::ports::drive::PortStream<protocore::ports::llm::StreamItem> for DeltaStream {
    fn next<'a>(
        &'a mut self,
        _: &CallCx,
    ) -> PortFuture<'a, Option<protocore::ports::llm::StreamItem>> {
        protocore::ports::ready(Ok(self
            .0
            .next()
            .map(protocore::ports::llm::StreamItem::Delta)))
    }
    fn aclose<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, ()> {
        protocore::ports::ready(Ok(()))
    }
}

impl LlmProvider for Deltas {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        let deltas = self.0.clone();
        protocore::ports::ready(Ok(
            Box::new(DeltaStream(deltas.into_iter())) as ProviderStream
        ))
    }
    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

fn reasoning(item: Value) -> Option<Vec<serde_json::Map<String, Value>>> {
    Some(vec![item.as_object().cloned().unwrap()])
}

async fn reasoning_after(deltas: Vec<protocore::contracts::llm::ProviderDelta>) -> Value {
    let rig = rig_with(Arc::new(Deltas(deltas)), InMemoryLLMProvider::new());
    let admitted = rig.engine.admit(Some(user("hello"))).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(rig.engine.state(), LoopState::Completed);
    let history = rig.engine.history();
    let answer = history.last().unwrap();
    assert_eq!(
        (answer.role, answer.text()),
        (MessageRole::Assistant, "hi".to_string())
    );
    serde_json::to_value(&answer.reasoning_items).unwrap()
}

/// The reasoning records a provider puts on its deltas reach the assistant
/// message, whichever delta carries them (`query.py:5439`, `:4003`), as the
/// pin keeps them: `[{"type": "reasoning", "encrypted_content": "zz"}]`.
#[tokio::test]
async fn reasoning_records_on_any_delta_reach_the_assistant_message() {
    use protocore::contracts::llm::{ProviderDelta, ProviderDeltaKind};
    let mut finish = ProviderDelta::new(ProviderDeltaKind::Finish);
    finish.finish_reason = Some(protocore::contracts::llm::FinishReason::Stop);
    let mut on_finish = finish.clone();
    on_finish.reasoning_items = reasoning(json!({"type": "reasoning", "encrypted_content": "zz"}));
    assert_eq!(
        reasoning_after(vec![ProviderDelta::text("hi"), on_finish]).await,
        json!([{"type": "reasoning", "encrypted_content": "zz"}])
    );
    let mut on_text = ProviderDelta::text("hi");
    on_text.reasoning_items = reasoning(json!({"type": "reasoning", "id": "r1"}));
    assert_eq!(
        reasoning_after(vec![on_text, finish.clone()]).await,
        json!([{"type": "reasoning", "id": "r1"}])
    );
    assert_eq!(
        reasoning_after(vec![ProviderDelta::text("hi"), finish]).await,
        Value::Null
    );
}
