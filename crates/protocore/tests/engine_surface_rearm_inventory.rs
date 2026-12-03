// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every attribute of the native engine has a lifetime across a re-arm.
//!
//! The reference's inventory test reads the engine's constructor source and
//! the package's text to find every attribute, then requires each to be
//! either continuity a re-armed engine keeps (`_REARM_PRESERVED_ATTRS`) or
//! a per-run allowance it starts over, and every attribute attached outside
//! the constructor to be dropped. The native engine declares its attributes
//! as types, so the same property is asked of them:
//!
//! * every field of the engine's state is classified, kept or started over,
//!   by an exhaustive pattern (a new field does not compile until it is), and
//!   a kept field translates an attribute the pin's `_REARM_PRESERVED_ATTRS`
//!   names;
//! * a re-arm keeps the preserved fields and puts the run's counters, clocks
//!   and latches back to their constructor values;
//! * what other modules attach to the engine (its `EngineSlots`) is dropped
//!   by a re-arm, with the stop flag.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::EngineState;
use protocore::runtime::query_engine::rearm::{PerTurnState, rearm_state};
use protocore::runtime::usage::TokenUsage;

fn message(text: &str) -> Arc<Message> {
    Arc::new(Message::text_message(MessageRole::User, text))
}

fn history_of(texts: &[&str]) -> HistorySnapshot {
    let mut history = HistorySnapshot::new();
    for text in texts {
        history.push(message(text));
    }
    history
}

/// A spent state: every field moved away from its constructor value, so a
/// field a re-arm keeps and one it starts over can be told apart.
fn spent() -> EngineState {
    use protocore::contracts::interrupt::{InterruptKind, PendingInterrupt};
    use protocore::contracts::outcome::RunCause;
    use protocore::contracts::runtime_constants::LoopConstants;
    use protocore::contracts::step_settings::StepSettings;
    use protocore::ports::PortError;
    use protocore::runtime::compact_checkpoint::{CompactCheckpoint, SharedCheckpoint};
    use protocore::runtime::context::compaction::CompactionState;
    use protocore::runtime::query_engine::state::{
        HistoryEstimateMemo, IdleCompactionProbe, PromptAnchor,
    };
    use protocore::runtime::tool_deferral::{DeferralState, ToolDeferral};

    let history = history_of(&["hi", "there"]);
    let rc = Arc::new(LoopConstants::default());
    let settings: StepSettings = serde_json::from_value(serde_json::json!({
        "turn_id": "turn-r-1-1", "attempt": 1, "model": "m", "provider_model": null,
        "provider_rung": 0, "thinking_enabled": false, "reasoning_effort": "low",
        "forced_tool": null, "tool_surface_digest": "d", "tool_count": 0,
        "tool_policy_digest": "p", "rules_mark": "r", "execution_profile": "default",
        "run_mode": "direct", "max_output_tokens": 10, "context_window": 100,
        "max_turns_per_run": 2, "tool_timeout_seconds": 1.0, "request_manifest_id": null,
        "digest": "x", "changed": [],
    }))
    .unwrap();
    EngineState {
        history: history.clone().into(),
        state: LoopState::Completed,
        turn_count: 3,
        block_idx: 4,
        wire_round_seq: 2,
        run_started_monotonic: 1.5,
        run_started_epoch: 2.5,
        total_usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            ..TokenUsage::default()
        },
        live_model_name: Some("rung-2".into()),
        restored_model_change: Some(("a".into(), "b".into())),
        pending_interrupts: vec![PendingInterrupt {
            interrupt_id: "i-1".into(),
            kind: InterruptKind::Approval,
            tool_call_id: "c-1".into(),
            tool_name: "Bash".into(),
            payload: serde_json::Map::new(),
            created_at_ms: 1,
            expires_at_ms: None,
        }],
        compaction_backoff_left: 1,
        compaction_backoff_prompt_tokens: 100,
        terminal_only_active: true,
        last_step_settings: Some(settings),
        skill_catalog_block: Some("catalogue".into()),
        deferral: DeferralState {
            tool_deferral: Some(ToolDeferral {
                deferred_groups: vec!["g".into()],
                ..ToolDeferral::default()
            }),
            restored_deferred_groups: Some(vec!["g".into()]),
            tool_rules_mark: "mark".into(),
            tool_group_rules_given: ["g".to_string()].into_iter().collect(),
            seeded_tool_names: vec!["Seeded".into()],
            pending_seed_tool_groups: vec!["g".into()],
            catalogue_takes_loaded_rules: true,
            ..DeferralState::default()
        },
        open_intents: vec![protocore::runtime::intent::IntentRecord::new(
            "op",
            "Send",
            "c-1",
            Vec::new(),
            "safe",
        )],
        turns_since_last_byte_adding_mutation: 2,
        longfile_turn_added_bytes: true,
        request_overhead_tokens_raw: 9,
        last_observed_prompt_tokens: 77,
        dispatched_history: Some(history.clone()),
        prompt_anchor: Some(PromptAnchor {
            model: "m".into(),
            prompt_tokens: 40,
            prefix: history.clone(),
        }),
        token_estimate_calibration_baseline: 1.5,
        token_estimate_calibration_model: "m-2".into(),
        last_fitted_request_max_tokens: Some(12),
        last_dispatched_prompt: Some(("m".into(), 30)),
        compact_checkpoint: Some(SharedCheckpoint::new(CompactCheckpoint {
            entry_id: "e".into(),
            summary: "s".into(),
            retained_from_index: 1,
            file_op_facts: vec![],
            instructions: String::new(),
            reason: "r".into(),
        })),
        compaction_state: CompactionState {
            retry_count: 2,
            reactive_retry_count: 1,
            summarised_turn_ids: ["t-1".to_string()].into_iter().collect(),
            blob_refs_created: vec!["b".into()],
            ..CompactionState::default()
        },
        proactive_suspension_gates_left: 3,
        proactive_suspension_prompt_tokens: 50,
        idle_compaction_probe: Some(IdleCompactionProbe {
            key: (true, Some(1), false),
            rc: rc.clone(),
            history: history.clone(),
        }),
        persisted_history: Some(protocore::runtime::history_persist::marker_of(&history)),
        persisted_history_epoch: 2,
        tool_call_ids_used: ["functions.Write:0".to_string()].into_iter().collect(),
        history_estimate: Some(HistoryEstimateMemo {
            history: history.clone(),
            rc,
            calibrated: 7,
            uncalibrated: 6,
        }),
        consecutive_empty_responses: 2,
        reasoning_length_cut_count: 1,
        skip_terminal_hooks: true,
        run_cause: Some(RunCause {
            kind: "internal_error".into(),
            detail: "boom".into(),
            failure: None,
        }),
        stored_stream_error: Some((
            PortError::exception(["builtins.RuntimeError"], "boom"),
            "internal_error".into(),
        )),
        live_queues: protocore::runtime::live_control::LiveQueues {
            steer: vec![protocore::runtime::live_control::QueueEntry::Dict(
                serde_json::json!({"id": "s1", "text": "look left"})
                    .as_object()
                    .cloned()
                    .unwrap(),
            )],
            follow_up: Vec::new(),
            sync: protocore::runtime::live_control::QueueSync {
                withdrawn: vec!["w1".into()],
                ..Default::default()
            },
        },
        resumed_skill_catalog_sha256: Some("digest".into()),
        resumed_background_task_ids: vec!["bg-1".into()],
        provider_chain_advances: 2,
        run_delegated: true,
        last_heartbeat_ms: 1_700_000_000_000,
        exact_token_counts: {
            let mut cache = protocore::runtime::request_budget::ExactTokenCountCache::new();
            cache.put("k", 7, 4);
            let lock =
                protocore::exec::lock::LevelLock::with_default(protocore::exec::lock::Level::Cell);
            lock.with(|c| *c = cache);
            std::sync::Arc::new(lock)
        },
        exact_count_model: Some("m".into()),
        live_reasoning_effort: Some("xhigh".into()),
        live_thinking_enabled: Some(true),
        classified_reasoning_effort: Some("high".into()),
        reasoning_effort_classified: true,
        run_settled_emitted: true,
        tool_call_ledger: vec![
            serde_json::json!({"seq": 1, "name": "Note", "ok": true})
                .as_object()
                .cloned()
                .unwrap(),
        ],
        tool_call_ledger_seq: 1,
        tool_call_ledger_truncated: true,
        circuit_broken_tools: ["Bash".to_string()].into_iter().collect(),
        circuit_breaker_trip_caps: [("Bash".to_string(), 4)].into_iter().collect(),
        refused_tool_call_ids: ["call-1".to_string()].into_iter().collect(),
        refused_calls_unreported: 1,
        finalize_prose_gate_used: true,
        pointer_answer_repair_attempts: 1,
        pointer_answer_repair_released: true,
        identical_tool_counts: vec![("Read:{}".to_string(), 2)],
        loop_guard_nudge_count: 1,
        active_rule_paths: vec!["docs/AGENTS.md".into()],
        discovered_rules: vec![protocore::runtime::rules_activation::RuleFile {
            path: "docs/AGENTS.md".into(),
            body: "be brief".into(),
            origin: "project_mount".into(),
        }],
        session_grants: vec![
            protocore::runtime::permission_widen::CommandGrant::new("program", "git").into(),
        ],
        profile_audit: vec![
            serde_json::json!({"actor": "user", "profile": "careful"})
                .as_object()
                .cloned()
                .unwrap(),
        ],
        usage_rows: vec![protocore::runtime::usage_ledger::UsageRow {
            seq: 1,
            kind: "inference".into(),
            run_id: "r".into(),
            operation_id: None,
            input_tokens: 3,
            output_tokens: 4,
            success: true,
        }],
        lanes: vec![protocore::runtime::lanes::Lane {
            lane_id: "main".into(),
            cursor: 0,
            model: "m".into(),
            toolset: Vec::new(),
            locked_by: None,
            diverged: false,
        }],
        spans: vec![protocore::runtime::telemetry::Span {
            name: "tool".into(),
            attributes: serde_json::Map::new(),
        }],
        compaction_attempted_for_current_turn: true,
        reactive_compaction_attempted_for_current_turn: true,
        proactive_compaction_attempted_for_next_message: true,
        context_overflow_retry_max_tokens: Some(64),
        context_overflow_corrective_retry_count: 1,
        max_output_recovery_count: 2,
        terminal_backstop_turn_active: true,
        last_request_manifest:
            serde_json::json!({"manifest_id": "m-1", "manifest_schema_version": 1})
                .as_object()
                .cloned(),
        per_turn: PerTurnState {
            tool_call_truncated_recovery_count: 1,
            post_tool_empty_nudge_count: 1,
            empty_completion_redrive_count: 1,
            terminal_call_forced: true,
            terminal_call_forced_attempts: 2,
            terminal_call_forced_mode: Some("required".into()),
            transient_stream_retry_count: 1,
        },
        pinned_tool_result_ids: ["c1".to_string()].into_iter().collect(),
        trimmed_tool_result_ids: ["c2".to_string()].into_iter().collect(),
        verification_lifecycle: protocore::contracts::evidence::VerificationLifecycle {
            repair_cycles: 1,
            ..Default::default()
        },
    }
}

/// The texts of a history, which is what a kept history must still say.
fn texts(history: &HistorySnapshot) -> Vec<String> {
    history.iter().map(|m| m.text()).collect()
}

/// One field of the state as something comparable. Every field the
/// inventory names has an arm; a field without one fails the behaviour
/// test, so classifying a new field also asks how to compare it.
fn field(state: &EngineState, name: &str) -> String {
    let s = state;
    match name {
        "history" => format!("{:?}", texts(s.history.held_for_look())),
        "state" => format!("{:?}", s.state),
        "turn_count" => s.turn_count.to_string(),
        "block_idx" => s.block_idx.to_string(),
        "wire_round_seq" => s.wire_round_seq.to_string(),
        "run_started_monotonic" => s.run_started_monotonic.to_string(),
        "run_started_epoch" => s.run_started_epoch.to_string(),
        "total_usage" => format!("{:?}", s.total_usage),
        "live_model_name" => format!("{:?}", s.live_model_name),
        "restored_model_change" => format!("{:?}", s.restored_model_change),
        "pending_interrupts" => format!("{:?}", s.pending_interrupts),
        "compaction_backoff_left" => s.compaction_backoff_left.to_string(),
        "compaction_backoff_prompt_tokens" => s.compaction_backoff_prompt_tokens.to_string(),
        "per_turn" => format!("{:?}", s.per_turn),
        "terminal_only_active" => s.terminal_only_active.to_string(),
        "last_step_settings" => format!("{:?}", s.last_step_settings),
        "skill_catalog_block" => format!("{:?}", s.skill_catalog_block),
        "deferral" => format!("{:?}", s.deferral),
        "open_intents" => format!("{:?}", s.open_intents),
        "turns_since_last_byte_adding_mutation" => {
            s.turns_since_last_byte_adding_mutation.to_string()
        }
        "longfile_turn_added_bytes" => s.longfile_turn_added_bytes.to_string(),
        "request_overhead_tokens_raw" => s.request_overhead_tokens_raw.to_string(),
        "last_observed_prompt_tokens" => s.last_observed_prompt_tokens.to_string(),
        "dispatched_history" => format!("{:?}", s.dispatched_history.as_ref().map(texts)),
        "prompt_anchor" => format!(
            "{:?}",
            s.prompt_anchor
                .as_ref()
                .map(|a| (a.model.clone(), a.prompt_tokens, texts(&a.prefix)))
        ),
        "token_estimate_calibration_baseline" => s.token_estimate_calibration_baseline.to_string(),
        "token_estimate_calibration_model" => s.token_estimate_calibration_model.clone(),
        "last_fitted_request_max_tokens" => format!("{:?}", s.last_fitted_request_max_tokens),
        "last_dispatched_prompt" => format!("{:?}", s.last_dispatched_prompt),
        "compact_checkpoint" => format!("{:?}", s.compact_checkpoint),
        // A re-arm keeps what the pass did and clears its retry budgets
        // (`reset_retries`); those are asked of separately.
        "compaction_state" => {
            let mut ids: Vec<&String> = s.compaction_state.summarised_turn_ids.iter().collect();
            ids.sort();
            format!(
                "{ids:?} {:?} {:?}",
                s.compaction_state.blob_refs_created, s.compaction_state.failed_anchor_keys
            )
        }
        "proactive_suspension_gates_left" => s.proactive_suspension_gates_left.to_string(),
        "proactive_suspension_prompt_tokens" => s.proactive_suspension_prompt_tokens.to_string(),
        "idle_compaction_probe" => format!(
            "{:?}",
            s.idle_compaction_probe.as_ref().map(|p| (
                p.key,
                Arc::as_ptr(&p.rc),
                texts(&p.history)
            ))
        ),
        "persisted_history" => format!(
            "{:?}",
            s.persisted_history.as_ref().map(|marker| marker
                .iter()
                .map(|weak| weak.upgrade().map(|m| m.text()))
                .collect::<Vec<_>>())
        ),
        "persisted_history_epoch" => s.persisted_history_epoch.to_string(),
        "tool_call_ids_used" => {
            let mut ids: Vec<&String> = s.tool_call_ids_used.iter().collect();
            ids.sort();
            format!("{ids:?}")
        }
        "history_estimate" => format!(
            "{:?}",
            s.history_estimate.as_ref().map(|e| (
                texts(&e.history),
                Arc::as_ptr(&e.rc),
                e.calibrated,
                e.uncalibrated
            ))
        ),
        "live_queues" => format!("{:?}", s.live_queues),
        "provider_chain_advances" => s.provider_chain_advances.to_string(),
        "run_delegated" => s.run_delegated.to_string(),
        "last_heartbeat_ms" => s.last_heartbeat_ms.to_string(),
        "exact_token_counts" => s.exact_token_counts.with(|cache| {
            format!(
                "{} {:?}",
                cache.len(),
                cache.anchor.as_ref().map(|a| a.measured)
            )
        }),
        "exact_count_model" => format!("{:?}", s.exact_count_model),
        "live_reasoning_effort" => format!("{:?}", s.live_reasoning_effort),
        "live_thinking_enabled" => format!("{:?}", s.live_thinking_enabled),
        "last_request_manifest" => format!("{:?}", s.last_request_manifest),
        "classified_reasoning_effort" => format!("{:?}", s.classified_reasoning_effort),
        "reasoning_effort_classified" => s.reasoning_effort_classified.to_string(),
        "run_settled_emitted" => s.run_settled_emitted.to_string(),
        "tool_call_ledger" => format!("{:?}", s.tool_call_ledger),
        "tool_call_ledger_seq" => s.tool_call_ledger_seq.to_string(),
        "tool_call_ledger_truncated" => s.tool_call_ledger_truncated.to_string(),
        "circuit_broken_tools" => format!("{:?}", s.circuit_broken_tools),
        "circuit_breaker_trip_caps" => format!("{:?}", s.circuit_breaker_trip_caps),
        "refused_tool_call_ids" => format!("{:?}", s.refused_tool_call_ids),
        "refused_calls_unreported" => s.refused_calls_unreported.to_string(),
        "finalize_prose_gate_used" => s.finalize_prose_gate_used.to_string(),
        "pointer_answer_repair_attempts" => s.pointer_answer_repair_attempts.to_string(),
        "pointer_answer_repair_released" => s.pointer_answer_repair_released.to_string(),
        "identical_tool_counts" => format!("{:?}", s.identical_tool_counts),
        "loop_guard_nudge_count" => s.loop_guard_nudge_count.to_string(),
        "active_rule_paths" => format!("{:?}", s.active_rule_paths),
        "discovered_rules" => format!("{:?}", s.discovered_rules),
        "session_grants" => format!("{:?}", s.session_grants),
        "profile_audit" => format!("{:?}", s.profile_audit),
        "usage_rows" => format!("{:?}", s.usage_rows),
        "lanes" => format!("{:?}", s.lanes),
        "spans" => format!("{:?}", s.spans),
        "pinned_tool_result_ids" => format!("{:?}", s.pinned_tool_result_ids),
        "trimmed_tool_result_ids" => format!("{:?}", s.trimmed_tool_result_ids),
        "compaction_attempted_for_current_turn" => {
            s.compaction_attempted_for_current_turn.to_string()
        }
        "reactive_compaction_attempted_for_current_turn" => {
            s.reactive_compaction_attempted_for_current_turn.to_string()
        }
        "proactive_compaction_attempted_for_next_message" => s
            .proactive_compaction_attempted_for_next_message
            .to_string(),
        "context_overflow_retry_max_tokens" => format!("{:?}", s.context_overflow_retry_max_tokens),
        "context_overflow_corrective_retry_count" => {
            s.context_overflow_corrective_retry_count.to_string()
        }
        "max_output_recovery_count" => s.max_output_recovery_count.to_string(),
        "terminal_backstop_turn_active" => s.terminal_backstop_turn_active.to_string(),
        "resumed_skill_catalog_sha256" => format!("{:?}", s.resumed_skill_catalog_sha256),
        "resumed_background_task_ids" => format!("{:?}", s.resumed_background_task_ids),
        "consecutive_empty_responses" => s.consecutive_empty_responses.to_string(),
        "reasoning_length_cut_count" => s.reasoning_length_cut_count.to_string(),
        "skip_terminal_hooks" => s.skip_terminal_hooks.to_string(),
        "verification_lifecycle" => format!("{:?}", s.verification_lifecycle),
        "run_cause" => format!("{:?}", s.run_cause),
        "stored_stream_error" => format!(
            "{:?}",
            s.stored_stream_error
                .as_ref()
                .map(|(error, kind)| (error.to_string(), kind.clone()))
        ),
        other => panic!("no comparison for the state field {other}: add an arm to field()"),
    }
}

/// A list of the pin's engine inventory, recorded from the pinned checkout
/// (`export/gate/golden/engine_inventory.json`, `golden_cases/
/// engine_inventory.py --check` in the gate).
fn pin_list(key: &str) -> Vec<String> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join("export/gate/golden/engine_inventory.json"))
        .expect("the engine inventory golden file");
    let inventory: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    inventory[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not in the inventory"))
        .iter()
        .map(|v| v.as_str().expect("a name").to_owned())
        .collect()
}

/// `QueryEngine._REARM_PRESERVED_ATTRS` of the pin.
fn pin_preserved() -> Vec<String> {
    pin_list("preserved")
}

/// Every field of the engine's state, each in one of two lists: kept by a
/// re-arm (with the pin attribute it translates, which must be one the pin
/// preserves) or started over. The pattern is exhaustive: a field added to
/// the state does not compile until it is put in one of them.
macro_rules! inventory {
    (preserved: [$($kept:ident => $pin:expr),* $(,)?], started_over: [$($reset:ident),* $(,)?] $(,)?) => {{
        let EngineState { $($kept: _,)* $($reset: _,)* } = EngineState::default();
        (
            vec![$((stringify!($kept), $pin)),*],
            vec![$(stringify!($reset)),*],
        )
    }};
}

/// The inventory: every field kept (with the pin attribute it translates)
/// and every field started over.
type Inventory = (Vec<(&'static str, Option<&'static str>)>, Vec<&'static str>);

fn classified() -> Inventory {
    inventory! {
    preserved: [
        history => Some("history"),
        persisted_history => Some("_persisted_history"),
        persisted_history_epoch => Some("_persisted_history_epoch"),
        tool_call_ids_used => Some("_tool_call_ids_used"),
        compaction_state => Some("compaction_state"),
        compact_checkpoint => Some("compact_checkpoint"),
        last_observed_prompt_tokens => Some("last_observed_prompt_tokens"),
        prompt_anchor => Some("_prompt_anchor"),
        dispatched_history => Some("_dispatched_history"),
        token_estimate_calibration_baseline => Some("_token_estimate_calibration_baseline"),
        token_estimate_calibration_model => Some("_token_estimate_calibration_model"),
        request_overhead_tokens_raw => Some("_request_overhead_tokens_raw"),
        skill_catalog_block => Some("_skill_catalog_block"),
        // `_tool_deferral` and the seven attributes of `tool_deferral` beside it.
        deferral => Some("_tool_deferral"),
        open_intents => Some("open_intents"),
        restored_model_change => Some("_restored_model_change"),
        live_model_name => Some("_live_model_name"),
        last_step_settings => Some("_last_step_settings"),
        // The running estimate of the history: no attribute of the pin,
        // it goes with the history it sizes.
        history_estimate => None,
        // `_steer_queue`, `_follow_up_queue` and `_queue_sync`, together.
        live_queues => Some("_steer_queue"),
        resumed_skill_catalog_sha256 => Some("_resumed_skill_catalog_sha256"),
        resumed_background_task_ids => Some("_resumed_background_task_ids"),
        exact_token_counts => Some("_exact_token_counts"),
        live_reasoning_effort => Some("_live_reasoning_effort"),
        live_thinking_enabled => Some("_live_thinking_enabled"),
        last_request_manifest => Some("_last_request_manifest"),
        pinned_tool_result_ids => Some("_pinned_tool_result_ids"),
        trimmed_tool_result_ids => Some("_trimmed_tool_result_ids"),
        active_rule_paths => Some("active_rule_paths"),
        discovered_rules => Some("discovered_rules"),
        session_grants => Some("session_grants"),
        profile_audit => Some("profile_audit"),
        usage_rows => Some("usage_rows"),
        lanes => Some("lanes"),
        spans => Some("spans"),
        last_heartbeat_ms => Some("last_heartbeat_ms"),
    ],
    started_over: [
        state, turn_count, block_idx, wire_round_seq, run_started_monotonic,
        run_started_epoch, total_usage, pending_interrupts, compaction_backoff_left,
        compaction_backoff_prompt_tokens, per_turn, terminal_only_active,
        turns_since_last_byte_adding_mutation, longfile_turn_added_bytes,
        last_fitted_request_max_tokens, last_dispatched_prompt,
        proactive_suspension_gates_left, proactive_suspension_prompt_tokens,
        idle_compaction_probe, consecutive_empty_responses, reasoning_length_cut_count,
        skip_terminal_hooks, run_cause, stored_stream_error, provider_chain_advances, run_delegated,
        exact_count_model, classified_reasoning_effort, reasoning_effort_classified,
        run_settled_emitted, tool_call_ledger, tool_call_ledger_seq, tool_call_ledger_truncated, circuit_broken_tools,
        circuit_breaker_trip_caps, refused_tool_call_ids, refused_calls_unreported,
        compaction_attempted_for_current_turn, reactive_compaction_attempted_for_current_turn,
        proactive_compaction_attempted_for_next_message, context_overflow_retry_max_tokens,
        context_overflow_corrective_retry_count, max_output_recovery_count,
        terminal_backstop_turn_active, finalize_prose_gate_used, pointer_answer_repair_attempts,
        pointer_answer_repair_released, identical_tool_counts, loop_guard_nudge_count,
        verification_lifecycle,
    ],
    }
}

/// The engine's own copy, which the binding publishes as the class
/// attribute, is the pin's list.
#[test]
fn the_engine_publishes_the_pins_preserved_attributes() {
    let mut native: Vec<String> = protocore::runtime::query_engine::rearm::REARM_PRESERVED_ATTRS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    native.sort();
    assert_eq!(native, pin_preserved());
}

#[test]
fn every_state_field_is_classified_for_a_rearm() {
    let (preserved, started_over) = classified();
    for (field, pin) in &preserved {
        if let Some(pin) = pin {
            assert!(
                pin_preserved().iter().any(|p| p == pin),
                "{field} is kept by a re-arm, but the pin does not preserve {pin}"
            );
        }
    }
    let kept: Vec<&str> = preserved.iter().map(|(f, _)| *f).collect();
    for field in &started_over {
        assert!(!kept.contains(field), "{field} is in both lists");
    }
}

/// A re-arm, field by field over the whole inventory: every kept field
/// comes back as it was, every other one as the constructor leaves it, and
/// `spent()` moved each away from that value so the two are told apart.
#[test]
fn a_rearm_keeps_the_continuity_and_starts_the_run_over() {
    let (preserved, started_over) = classified();
    let before = spent();
    let fresh = EngineState::default();
    let mut after = before.clone();
    rearm_state(&mut after);
    for (name, _) in &preserved {
        assert_ne!(
            field(&before, name),
            field(&fresh, name),
            "spent() leaves {name} at its constructor value"
        );
        assert_eq!(
            field(&after, name),
            field(&before, name),
            "{name} is classified as kept, and a re-arm changed it"
        );
    }
    for name in &started_over {
        assert_ne!(
            field(&before, name),
            field(&fresh, name),
            "spent() leaves {name} at its constructor value"
        );
        assert_eq!(
            field(&after, name),
            field(&fresh, name),
            "{name} is classified as started over, and a re-arm kept it"
        );
    }
    // The compaction state is kept with its retry budgets cleared.
    assert_eq!(
        (
            after.compaction_state.retry_count,
            after.compaction_state.reactive_retry_count
        ),
        (0, 0)
    );
}

#[derive(Default)]
struct Attached {
    cached: Option<String>,
}

#[test]
fn what_other_modules_attach_is_dropped_by_a_rearm() {
    let rig = harness::rig();
    let engine = &rig.engine;
    engine
        .slots()
        .with_unwitnessed::<Attached, _>(|a| a.cached = Some("loop cache".into()));
    engine.with_state_host(|s| *s = spent());
    engine.stop_flag().set();
    engine.rearm().expect("a terminal engine re-arms");
    assert_eq!(
        engine
            .slots()
            .with_unwitnessed::<Attached, _>(|a| a.cached.clone()),
        None
    );
    assert!(!engine.stop_requested());
    assert_eq!(engine.state(), LoopState::Pending);
    assert_eq!(engine.history().len(), 2);
}

/// Every attribute the pin's package attaches to an engine outside the
/// constructor is one its re-arm classifies (kept by the host, or dropped),
/// and every attribute the constructor assigns is preserved or started over
/// by the pin's lists: a new attribute of the pin that its own lists leave
/// out, or a list that names one no longer there, fails here before the
/// native classification is read.
#[test]
fn the_pins_attributes_are_each_in_one_of_its_lists() {
    use std::collections::BTreeSet;
    let set = |key: &str| pin_list(key).into_iter().collect::<BTreeSet<String>>();
    let attached = set("attached");
    let kept_or_dropped: BTreeSet<String> = set("attached_kept")
        .union(&set("attached_dropped"))
        .cloned()
        .collect();
    assert_eq!(
        attached, kept_or_dropped,
        "attached outside the constructor"
    );
    let constructor = set("constructor");
    let preserved = set("preserved");
    let reset = set("reset_on_rearm");
    assert!(preserved.is_disjoint(&reset));
    let classified: BTreeSet<String> = preserved.union(&reset).cloned().collect();
    assert_eq!(
        constructor.difference(&classified).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "assigned by the constructor and classified nowhere"
    );
}

/// What the pin's re-arm drops of the attached attributes, the native re-arm
/// drops with the slots other modules attach (the test above), and every
/// preserved attribute of the pin is one a native field keeps or one the
/// engine holds outside its state (its ports, config and run state).
#[test]
fn every_preserved_attribute_of_the_pin_has_a_native_home() {
    let (preserved, _) = classified();
    let kept: Vec<&str> = preserved.iter().filter_map(|(_, pin)| *pin).collect();
    // Held by the engine outside `EngineState`: the ports and the objects the
    // engine was built with, the run state, and the parts of one native field
    // that the pin keeps as separate attributes.
    const ELSEWHERE: &[&str] = &[
        "_catalogue_takes_loaded_rules",
        "_follow_up_queue",
        "_pending_seed_tool_groups",
        "_queue_sync",
        "_restored_deferred_groups",
        "_seeded_tool_names",
        "_tool_deferral_key",
        "_tool_group_rules_given",
        "_tool_rules_mark",
        "_tool_shared_state_lock",
        "background_pool",
        "blobs",
        "compaction_llm",
        "config",
        "context_manager",
        "events",
        "hooks",
        "last_heartbeat_ms",
        "lifecycle_hooks",
        "llm",
        "provider_chain",
        "run_state",
        "skills",
        "tool_outcome_store",
        "tool_safety_policies",
        "tools",
        "turn_policies",
    ];
    for pin in pin_preserved() {
        assert!(
            kept.contains(&pin.as_str()) || ELSEWHERE.contains(&pin.as_str()),
            "{pin} is preserved by the pin and has no native home"
        );
    }
    for name in ELSEWHERE {
        assert!(
            pin_preserved().iter().any(|p| p == name),
            "{name} is named as held elsewhere but the pin does not preserve it"
        );
    }
}

/// Where the native engine keeps an attribute the pin's re-arm starts over.
#[derive(Clone, Copy, Debug)]
enum Home {
    /// A field of the state the re-arm starts over (`started_over`).
    State(&'static str),
    /// A field of the state's `per_turn`, started over with it.
    PerTurn(&'static str),
    /// A module's state in the engine's slots, which a re-arm drops whole
    /// (`what_other_modules_attach_is_dropped_by_a_rearm`); named by its
    /// type, so the home has to exist to compile.
    Slot(&'static str),
    /// Held by the engine beside its state and started over by its re-arm:
    /// the stop flag (`what_other_modules_attach_is_dropped_by_a_rearm`), or
    /// by the binding's `rearm` (`QueryEngineCore::rearm`: the current turn
    /// task, the held values it lets go of; its tests
    /// `test_engine_surface_rearm_reset.py`).
    Engine(&'static str),
}

/// The name of a module's slot type, which must be an `EngineSlot`.
fn slot<T: protocore::ports::engine_view::EngineSlot>() -> &'static str {
    std::any::type_name::<T>()
}

/// Every attribute of the pin's `_RESET_ON_REARM` (recorded from the pin as
/// `reset_on_rearm`) by its native home. Pin attribute -> home; the two
/// directions are held by the tests below.
fn reset_homes() -> Vec<(&'static str, Home)> {
    use Home::{Engine, PerTurn, Slot, State};
    use protocore::runtime::longfile_convergence::LongfileState;
    use protocore::runtime::pending_reads::PendingReadsState;
    use protocore::runtime::query::background::BackgroundDetachReported;
    use protocore::runtime::query::dispatch::public_delivery::PublicDeliveryState;
    use protocore::runtime::query::recovery::ReasoningRecovery;
    use protocore::runtime::query::skills::SkillLoadedBundles;
    use protocore::runtime::query::stream::PendingToolCallNames;
    use protocore::runtime::query::terminal::SelfVerifyState;
    use protocore::runtime::query_engine::live::SessionStateNotice;
    use protocore::runtime::run_tool_preconditions::RunPreconditionState;
    use protocore::runtime::soft_stop::SoftStopState;
    use protocore::runtime::tool_deferral::DeferralSlots;
    let deferral = slot::<DeferralSlots>();
    // A module-private type of the dispatch round (`query::dispatch::serial`),
    // which an integration test cannot name.
    let round = "protocore::runtime::query::dispatch::serial::RoundState";
    let delivery = slot::<PublicDeliveryState>();
    let longfile = slot::<LongfileState>();
    let reads = slot::<PendingReadsState>();
    let verify = slot::<SelfVerifyState>();
    let recovery = slot::<ReasoningRecovery>();
    let soft_stop = slot::<SoftStopState>();
    let preconditions = slot::<RunPreconditionState>();
    vec![
        ("_advertised_tool_names", Slot(deferral)),
        (
            "_background_detach_reported",
            Slot(slot::<BackgroundDetachReported>()),
        ),
        ("_block_idx", State("block_idx")),
        (
            "_candidate_delivery_gate",
            Engine("a value of the config, read as built; one assigned is held and let go"),
        ),
        ("_circuit_breaker_notified_tools", Slot(round)),
        ("_circuit_breaker_streak", Slot(round)),
        (
            "_circuit_breaker_trip_caps",
            State("circuit_breaker_trip_caps"),
        ),
        ("_circuit_broken_tools", State("circuit_broken_tools")),
        (
            "_classified_reasoning_effort",
            State("classified_reasoning_effort"),
        ),
        (
            "_compaction_attempted_for_current_turn",
            State("compaction_attempted_for_current_turn"),
        ),
        (
            "_consecutive_empty_responses",
            State("consecutive_empty_responses"),
        ),
        (
            "_context_overflow_corrective_retry_count",
            State("context_overflow_corrective_retry_count"),
        ),
        (
            "_context_overflow_retry_max_tokens",
            State("context_overflow_retry_max_tokens"),
        ),
        (
            "_current_turn_task",
            Engine("the binding's current turn task, cleared by its rearm"),
        ),
        ("_discovered_when_advertised", Slot(deferral)),
        (
            "_empty_completion_redrive_count",
            PerTurn("empty_completion_redrive_count"),
        ),
        ("_exact_count_model", State("exact_count_model")),
        (
            "_finalize_prose_gate_used",
            State("finalize_prose_gate_used"),
        ),
        ("_holding_reader_message", Slot(delivery)),
        ("_identical_tool_counts", State("identical_tool_counts")),
        ("_idle_compaction_probe", State("idle_compaction_probe")),
        ("_last_dispatched_prompt", State("last_dispatched_prompt")),
        (
            "_last_fitted_request_max_tokens",
            State("last_fitted_request_max_tokens"),
        ),
        ("_longfile_active_file_bytes", Slot(longfile)),
        ("_longfile_active_file_lines", Slot(longfile)),
        ("_longfile_active_path", Slot(longfile)),
        ("_longfile_appends_per_path", Slot(longfile)),
        ("_longfile_finalized", Slot(longfile)),
        ("_longfile_forced_appends", Slot(longfile)),
        ("_longfile_forced_finalizes", Slot(longfile)),
        ("_longfile_last_mutation_truncated", Slot(longfile)),
        ("_longfile_mutation_deltas", Slot(longfile)),
        ("_longfile_salvage_seq", Slot(longfile)),
        ("_longfile_truncated_paths", Slot(longfile)),
        ("_longfile_voluntary_seal_used", Slot(longfile)),
        ("_loop_guard_nudge_count", State("loop_guard_nudge_count")),
        (
            "_max_output_recovery_count",
            State("max_output_recovery_count"),
        ),
        ("_mid_chunked_write_paths", Slot(round)),
        ("_message_calls_admitted", Slot(round)),
        ("_message_calls_carried", Slot(round)),
        ("_unadmitted_tool_calls", Slot(round)),
        ("_pending_interrupts", State("pending_interrupts")),
        ("_pending_public_message_start", Slot(delivery)),
        ("_pending_public_reader_turn_events", Slot(delivery)),
        ("_pending_read_paths", Slot(reads)),
        ("_pending_reads_abandoned", Slot(reads)),
        ("_pending_reads_forced_attempts", Slot(reads)),
        ("_pending_reads_satisfied", Slot(reads)),
        (
            "_pending_rules_activated",
            Engine("read as empty; one assigned is held and let go"),
        ),
        (
            "_pending_tool_call_names",
            Slot(slot::<PendingToolCallNames>()),
        ),
        (
            "_pointer_answer_repair_attempts",
            State("pointer_answer_repair_attempts"),
        ),
        (
            "_pointer_answer_repair_released",
            State("pointer_answer_repair_released"),
        ),
        (
            "_post_tool_empty_nudge_count",
            PerTurn("post_tool_empty_nudge_count"),
        ),
        ("_pre_dispatch_terminal_verify_used", Slot(verify)),
        ("_pre_terminal_self_verify_used", Slot(verify)),
        (
            "_proactive_compaction_attempted_for_next_message",
            State("proactive_compaction_attempted_for_next_message"),
        ),
        (
            "_proactive_suspension_gates_left",
            State("proactive_suspension_gates_left"),
        ),
        (
            "_proactive_suspension_prompt_tokens",
            State("proactive_suspension_prompt_tokens"),
        ),
        ("_provider_chain_advances", State("provider_chain_advances")),
        (
            "_reactive_compaction_attempted_for_current_turn",
            State("reactive_compaction_attempted_for_current_turn"),
        ),
        (
            "_reasoning_effort_classified",
            State("reasoning_effort_classified"),
        ),
        (
            "_reasoning_length_cut_count",
            State("reasoning_length_cut_count"),
        ),
        ("_reasoning_recovery_effort", Slot(recovery)),
        ("_reasoning_recovery_thinking_enabled", Slot(recovery)),
        (
            "_refused_calls_unreported",
            State("refused_calls_unreported"),
        ),
        ("_refused_tool_call_ids", State("refused_tool_call_ids")),
        ("_rules_first_tool_call_ids", Slot(round)),
        ("_run_cause", State("run_cause")),
        ("_run_delegated", State("run_delegated")),
        ("_run_settled_emitted", State("run_settled_emitted")),
        ("_run_started_epoch", State("run_started_epoch")),
        ("_run_started_monotonic", State("run_started_monotonic")),
        ("_self_verify_extra_turns_used", Slot(verify)),
        ("_session_state_dirty", Slot(slot::<SessionStateNotice>())),
        ("_skill_loaded_bundles", Slot(slot::<SkillLoadedBundles>())),
        ("_soft_stop_cause", Slot(soft_stop)),
        ("_soft_stop_stage", Slot(soft_stop)),
        (
            "_stop_requested",
            Engine("the engine's stop flag, lowered by its rearm"),
        ),
        (
            "_terminal_backstop_turn_active",
            State("terminal_backstop_turn_active"),
        ),
        ("_terminal_call_forced", PerTurn("terminal_call_forced")),
        (
            "_terminal_call_forced_attempts",
            PerTurn("terminal_call_forced_attempts"),
        ),
        (
            "_terminal_call_forced_mode",
            PerTurn("terminal_call_forced_mode"),
        ),
        ("_terminal_candidate", Slot(verify)),
        ("_terminal_candidate_reveto_used", Slot(verify)),
        ("_terminal_only_active", State("terminal_only_active")),
        ("_tool_call_ledger", State("tool_call_ledger")),
        ("_tool_call_ledger_seq", State("tool_call_ledger_seq")),
        (
            "_tool_call_ledger_truncated",
            State("tool_call_ledger_truncated"),
        ),
        (
            "_tool_call_truncated_recovery_count",
            PerTurn("tool_call_truncated_recovery_count"),
        ),
        ("_tool_precondition_attempts", Slot(preconditions)),
        ("_tool_precondition_calls", Slot(preconditions)),
        ("_tool_precondition_index", Slot(preconditions)),
        ("_tool_precondition_last_error", Slot(preconditions)),
        (
            "_transient_stream_retry_count",
            PerTurn("transient_stream_retry_count"),
        ),
        ("_truncation_recovery_prompt_counts", Slot(round)),
        (
            "_turns_since_last_byte_adding_mutation",
            State("turns_since_last_byte_adding_mutation"),
        ),
        ("_verification_lifecycle", State("verification_lifecycle")),
        ("_wire_round_seq", State("wire_round_seq")),
        ("compaction_backoff_left", State("compaction_backoff_left")),
        (
            "compaction_backoff_prompt_tokens",
            State("compaction_backoff_prompt_tokens"),
        ),
        ("skip_terminal_hooks", State("skip_terminal_hooks")),
        ("state", State("state")),
        ("total_usage", State("total_usage")),
        ("turn_count", State("turn_count")),
    ]
}

/// Fields of the state the re-arm starts over that translate no attribute
/// of the pin's `_RESET_ON_REARM`, each with what it is instead.
const STARTED_OVER_NATIVE_ONLY: &[(&str, &str)] = &[
    (
        "longfile_turn_added_bytes",
        "`_longfile_turn_added_bytes`, which the pin's longfile module sets on the engine \
         outside the constructor (`longfile_convergence.py:165`) and clears each turn",
    ),
    (
        "stored_stream_error",
        "the `stored_stream_error` argument the pin's turn passes between its own functions \
         (`query.py:939`), held by the native turn on the state",
    ),
];

/// Every attribute the pin's re-arm starts over has a native home, and every
/// home named is one the native re-arm starts over: an attribute added to the
/// pin's `_RESET_ON_REARM` without a native home, or a home that is not
/// started over, fails here by name.
#[test]
fn every_reset_attribute_of_the_pin_has_a_native_home() {
    use std::collections::BTreeSet;
    let homes = reset_homes();
    let pin: BTreeSet<String> = pin_list("reset_on_rearm").into_iter().collect();
    let mapped: BTreeSet<String> = homes.iter().map(|(name, _)| (*name).to_owned()).collect();
    assert_eq!(homes.len(), mapped.len(), "an attribute is mapped twice");
    assert_eq!(
        pin.difference(&mapped).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "started over by the pin's re-arm and given no native home"
    );
    assert_eq!(
        mapped.difference(&pin).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "mapped here but not in the pin's _RESET_ON_REARM"
    );
    let (preserved, started_over) = classified();
    let per_turn = format!("{:?}", PerTurnState::default());
    for (name, home) in &homes {
        match home {
            Home::State(field) => {
                assert!(
                    started_over.contains(field),
                    "{name} is mapped to the state field {field}, which a re-arm does not start over"
                );
                assert!(
                    !preserved.iter().any(|(kept, _)| kept == field),
                    "{name} is mapped to the kept field {field}"
                );
            }
            Home::PerTurn(field) => {
                assert!(started_over.contains(&"per_turn"));
                assert!(
                    per_turn.contains(&format!("{field}:")),
                    "{name} is mapped to per_turn.{field}, which PerTurnState does not have"
                );
            }
            Home::Slot(type_name) => assert!(!type_name.is_empty()),
            Home::Engine(what) => assert!(!what.is_empty()),
        }
    }
    // The other way: every field the native re-arm starts over is the home
    // of an attribute of the pin's list, or named as a native one.
    for field in &started_over {
        let home_of_some = homes.iter().any(|(_, home)| match home {
            Home::State(f) => f == field,
            Home::PerTurn(_) => *field == "per_turn",
            _ => false,
        });
        let native = STARTED_OVER_NATIVE_ONLY.iter().any(|(f, _)| f == field);
        assert!(
            home_of_some ^ native,
            "the started-over field {field} is the home of no reset attribute of the pin \
             and not named as native (or is both)"
        );
    }
}

/// Each field of `per_turn` a pin attribute maps to is moved by `spent()`
/// and put back by the re-arm, as `a_rearm_keeps_the_continuity_and_starts_the_run_over`
/// does for the state's own fields.
#[test]
fn a_rearm_starts_every_mapped_per_turn_field_over() {
    let PerTurnState {
        tool_call_truncated_recovery_count,
        post_tool_empty_nudge_count,
        empty_completion_redrive_count,
        terminal_call_forced,
        terminal_call_forced_attempts,
        terminal_call_forced_mode,
        transient_stream_retry_count,
    } = spent().per_turn;
    assert!(tool_call_truncated_recovery_count != 0);
    assert!(post_tool_empty_nudge_count != 0);
    assert!(empty_completion_redrive_count != 0);
    assert!(terminal_call_forced);
    assert!(terminal_call_forced_attempts != 0);
    assert!(terminal_call_forced_mode.is_some());
    assert!(transient_stream_retry_count != 0);
    let mut after = spent();
    rearm_state(&mut after);
    assert_eq!(after.per_turn, PerTurnState::default());
}
