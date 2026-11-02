// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `QueryEngine` state — the mutable per-conversation record of one run.
//!
//! One engine per active run. It owns the conversation, the phase machine, the
//! recovery latches and the token totals; the turn itself is executed by the
//! loop, which reads and writes this state as it goes.
//!
//! Persistence is a snapshot and a resume. The snapshot's JSON shape is a wire
//! contract: keys are written in declaration order, an optional field with no
//! value writes `null`, and a set is written as a sorted list so two processes
//! agree byte for byte.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::runtime_constants::RuntimeConstants;
use crate::contracts::tool_registry::ToolVisibilityPolicy;
use crate::contracts::types::{Message, ToolPrecondition};
use crate::contracts::verification::{
    CandidateBundle, EvidenceLedger, EvidenceProducerBinding, EvidenceRecord, RunTreeOrigin,
    VerificationDelivery, VerificationLifecycle, VerificationState,
};
use crate::runtime::candidate_delivery::CandidateDeliveryGate;
use crate::runtime::context::compaction::CompactionState;
use crate::runtime::deadline_clock::{DeadlineField, restore_deadline_clock};
use crate::runtime::events::{EventType, TurnEvent};
use crate::runtime::loop_state::{
    InvalidStateTransition, LoopState, assert_transition, is_terminal,
};
use crate::runtime::usage::TokenUsage;

/// The two orthogonal loop axes, declared once.
pub const RUN_MODES: [&str; 2] = ["direct", "deep"];
pub const REASONING_EFFORTS: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];

/// The envelopes that are structurally children of an assistant reader turn.
///
/// In gated mode they cannot precede the withheld `message_start`; retaining
/// the typed events until the matching stop lets a genuinely tool-only turn
/// keep its ordinary stream shape without guessing from any payload.
pub const READER_TURN_INTERIOR_EVENT_TYPES: [EventType; 6] = [
    EventType::ToolSurfaceAdvertised,
    EventType::ToolUseStart,
    EventType::ToolUseInputDelta,
    EventType::ToolUseStop,
    EventType::ToolResult,
    EventType::ToolCallPending,
];

// ---------------------------------------------------------------------------
// config
// ---------------------------------------------------------------------------

/// The immutable per-conversation config bound at engine construction.
///
/// `model_name` is required and comes from the provider row the host resolves
/// at admission time; there is no baked-in default.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryEngineConfigData {
    pub run_id: String,
    pub tenant_id: String,
    pub session_id: String,
    pub model_name: String,
    pub account_id: String,
    pub subagent_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub root_run_id: String,
    pub run_depth: i64,
    pub verification_delivery: Option<VerificationDelivery>,
    pub system_prompt_sections: Vec<String>,
    pub tool_visibility_policy: ToolVisibilityPolicy,
    pub pinned_skill_names: Vec<String>,
    pub rc: RuntimeConstants,
    pub execution_profile: String,
    pub run_mode: String,
    pub thinking_enabled: bool,
    pub reasoning_effort: String,
    pub expected_terminal_tool: Option<String>,
    pub subagent_tool_allowlist: Vec<String>,
    pub tool_preconditions: Vec<ToolPrecondition>,
}

impl Default for QueryEngineConfigData {
    fn default() -> Self {
        Self {
            run_id: String::new(),
            tenant_id: String::new(),
            session_id: String::new(),
            model_name: String::new(),
            account_id: String::new(),
            subagent_id: None,
            parent_run_id: None,
            root_run_id: String::new(),
            run_depth: 0,
            verification_delivery: None,
            system_prompt_sections: Vec::new(),
            tool_visibility_policy: ToolVisibilityPolicy::default(),
            pinned_skill_names: Vec::new(),
            rc: RuntimeConstants::default(),
            execution_profile: "default".to_string(),
            run_mode: "direct".to_string(),
            thinking_enabled: false,
            reasoning_effort: "low".to_string(),
            expected_terminal_tool: None,
            subagent_tool_allowlist: Vec::new(),
            tool_preconditions: Vec::new(),
        }
    }
}

/// Whether a metadata flag reads as true the way the reference reads it.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn padded(value: &str) -> bool {
    value.trim() != value
}

impl QueryEngineConfigData {
    /// Validate the run-tree topology, the loop axes and the precondition bounds.
    ///
    /// The config is frozen, so the field-level pattern validation the
    /// reference declares is enforced here instead. Every check names the
    /// offending field so a caller gets an actionable error rather than a
    /// silent bad value flowing into the loop.
    ///
    /// The precondition bounds are validated here as well as at the
    /// caller-facing boundary on purpose: an over-long list or an inflated
    /// call count multiplies the forced provider calls a run spends before it
    /// may answer, and refusing it late is still better than truncating it
    /// silently.
    pub fn validate(&mut self) -> Result<(), String> {
        if self.run_id.is_empty() || padded(&self.run_id) {
            return Err("run_id must be a non-padded, non-empty identifier".into());
        }
        if self.root_run_id.is_empty() {
            if self.parent_run_id.is_some() || self.subagent_id.is_some() {
                return Err("child run config requires root_run_id".into());
            }
            self.root_run_id = self.run_id.clone();
        } else if padded(&self.root_run_id) {
            return Err("root_run_id must be a non-padded, non-empty identifier".into());
        }
        let has_parent = self.parent_run_id.is_some();
        let has_subagent = self.subagent_id.is_some();
        if has_parent != has_subagent {
            return Err(
                "parent_run_id and subagent_id must either both be set or both be absent".into(),
            );
        }
        if self.root_run_id == self.run_id {
            if has_parent {
                return Err("root run config must not declare parent_run_id or subagent_id".into());
            }
        } else if !has_parent {
            return Err("child run config requires both parent_run_id and subagent_id".into());
        } else {
            let parent = self.parent_run_id.clone().unwrap_or_default();
            let subagent = self.subagent_id.clone().unwrap_or_default();
            if parent.is_empty() || padded(&parent) || subagent.is_empty() || padded(&subagent) {
                return Err(
                    "child run config requires non-padded, non-empty parent_run_id and subagent_id"
                        .into(),
                );
            }
            if parent == self.run_id {
                return Err("child run config must not declare itself as parent_run_id".into());
            }
        }
        if self.run_depth < 0 {
            return Err("run_depth must not be negative".into());
        }
        // The ids and the depth state one position between them; a disagreement
        // means the dispatcher's count and this config came from two sources.
        if self.root_run_id == self.run_id {
            if self.run_depth != 0 {
                return Err("root run config must declare run_depth 0".into());
            }
        } else if self.run_depth == 0 {
            return Err("child run config must declare a run_depth below the root".into());
        }
        if self.execution_profile != "default" && self.execution_profile != "plan" {
            return Err(format!(
                "execution_profile must be 'default' or 'plan', got {}",
                py_repr(&self.execution_profile)
            ));
        }
        if !RUN_MODES.contains(&self.run_mode.as_str()) {
            return Err(format!(
                "run_mode must be one of {}, got {}",
                tuple_repr(&RUN_MODES),
                py_repr(&self.run_mode)
            ));
        }
        if !REASONING_EFFORTS.contains(&self.reasoning_effort.as_str()) {
            return Err(format!(
                "reasoning_effort must be one of {}, got {}",
                tuple_repr(&REASONING_EFFORTS),
                py_repr(&self.reasoning_effort)
            ));
        }
        let max_entries = self.rc.run_tool_precondition_max_entries;
        if self.tool_preconditions.len() as i64 > max_entries {
            return Err(format!(
                "tool_preconditions carries {} entries, which exceeds \
                 run_tool_precondition_max_entries ({max_entries})",
                self.tool_preconditions.len()
            ));
        }
        let max_calls = self.rc.run_tool_precondition_max_calls;
        for entry in &self.tool_preconditions {
            if entry.tool.is_empty() {
                return Err("tool_preconditions entry has an empty tool name".into());
            }
            if entry.calls > max_calls {
                return Err(format!(
                    "tool_preconditions entry {} asks for {} calls, which exceeds \
                     run_tool_precondition_max_calls ({max_calls})",
                    py_repr(&entry.tool),
                    entry.calls
                ));
            }
        }
        Ok(())
    }

    /// This execution attempt's immutable typed identity.
    pub fn evidence_origin(&self) -> RunTreeOrigin {
        RunTreeOrigin {
            run_id: self.run_id.clone(),
            root_run_id: self.root_run_id.clone(),
            depth: self.run_depth,
            parent_run_id: self.parent_run_id.clone(),
            subagent_id: self.subagent_id.clone(),
        }
    }
}

/// Render a string the way the reference's `!r` conversion does.
fn py_repr(value: &str) -> String {
    if value.contains('\'') && !value.contains('"') {
        format!("\"{value}\"")
    } else {
        format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Render a tuple of names the way the reference's `!r` conversion does.
fn tuple_repr(items: &[&str]) -> String {
    if items.len() == 1 {
        return format!("({},)", py_repr(items[0]));
    }
    let inner: Vec<String> = items.iter().map(|item| py_repr(item)).collect();
    format!("({})", inner.join(", "))
}

// ---------------------------------------------------------------------------
// state
// ---------------------------------------------------------------------------

/// One entry in the run's record of the tool calls it dispatched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallLedgerEntry {
    pub seq: i64,
    pub name: String,
    pub ok: bool,
}

impl ToolCallLedgerEntry {
    pub fn to_map(&self) -> IndexMap<String, Value> {
        let mut out = IndexMap::new();
        out.insert("seq".into(), Value::from(self.seq));
        out.insert("name".into(), Value::from(self.name.clone()));
        out.insert("ok".into(), Value::from(self.ok));
        out
    }
}

/// The mutable per-conversation state one engine owns.
///
/// The collaborators, the helper bag and the loose per-run collections the host
/// reads and writes stay with the binding layer: holding the caller's own
/// object is what keeps a host mutation visible. Everything the loop reads on
/// every turn lives here.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineState {
    pub history: Vec<Message>,
    pub state: LoopState,
    pub turn_count: i64,
    pub last_observed_prompt_tokens: i64,
    pub last_heartbeat_ms: i64,
    pub verification_lifecycle: VerificationLifecycle,
    pub candidate_delivery_gate: CandidateDeliveryGate,
    pub pending_public_message_start: Option<TurnEvent>,
    pub pending_public_reader_turn_events: Vec<TurnEvent>,
    pub holding_reader_message: bool,
    pub block_idx: i64,
    pub wire_round_seq: i64,
    pub pending_tool_call_names: IndexMap<String, String>,
    pub pending_approval_tool_call_id: Option<String>,
    pub compaction_attempted_for_current_turn: bool,
    pub max_output_recovery_count: i64,
    pub terminal_backstop_turn_active: bool,
    pub tool_call_truncated_recovery_count: i64,
    pub provider_chain_advances: i64,
    pub consecutive_empty_responses: i64,
    pub post_tool_empty_nudge_count: i64,
    pub transient_stream_retry_count: i64,
    pub empty_completion_redrive_count: i64,
    pub skip_terminal_hooks: bool,
    pub terminal_only_active: bool,
    pub run_started_monotonic: f64,
    pub run_started_epoch: f64,
    pub pre_terminal_self_verify_used: bool,
    pub self_verify_extra_turns_used: i64,
    pub pre_dispatch_terminal_verify_used: bool,
    pub terminal_candidate_reveto_used: bool,
    pub finalize_prose_gate_used: bool,
    pub pointer_answer_repair_attempts: i64,
    pub pointer_answer_repair_released: bool,
    pub loop_guard_nudge_count: i64,
    pub live_model_name: Option<String>,
    pub live_thinking_enabled: Option<bool>,
    pub live_reasoning_effort: Option<String>,
    pub run_settled_emitted: bool,
    pub tool_call_ledger: Vec<ToolCallLedgerEntry>,
    pub tool_call_ledger_seq: i64,
    pub tool_call_ledger_truncated: bool,
    pub soft_stop_cause: Option<String>,
    pub soft_stop_stage: String,
    pub run_delegated: bool,
    pub tool_precondition_index: i64,
    pub tool_precondition_calls: i64,
    pub tool_precondition_attempts: i64,
    pub tool_precondition_last_error: Option<String>,
    pub pending_reads_forced_attempts: i64,
    pub turns_since_last_byte_adding_mutation: i64,
    pub longfile_forced_appends: i64,
    pub longfile_forced_finalizes: i64,
    pub longfile_active_path: Option<String>,
    pub longfile_active_file_bytes: i64,
    pub longfile_active_file_lines: i64,
    pub longfile_last_mutation_truncated: bool,
    pub longfile_finalized: bool,
    pub longfile_salvage_seq: i64,
    pub longfile_voluntary_seal_used: bool,
    pub skill_catalog_block: Option<String>,
}

impl EngineState {
    /// The state a freshly-constructed engine carries, for one config.
    pub fn new(config: &QueryEngineConfigData) -> Result<Self, String> {
        let gated = config.verification_delivery == Some(VerificationDelivery::Gated);
        let gate = CandidateDeliveryGate::new(
            config.verification_delivery,
            if gated {
                Some(config.run_id.clone())
            } else {
                None
            },
            if gated {
                Some(config.root_run_id.clone())
            } else {
                None
            },
        )?;
        Ok(Self {
            history: Vec::new(),
            state: LoopState::Pending,
            turn_count: 0,
            last_observed_prompt_tokens: 0,
            last_heartbeat_ms: 0,
            verification_lifecycle: VerificationLifecycle::default(),
            candidate_delivery_gate: gate,
            pending_public_message_start: None,
            pending_public_reader_turn_events: Vec::new(),
            holding_reader_message: false,
            block_idx: 0,
            wire_round_seq: 0,
            pending_tool_call_names: IndexMap::new(),
            pending_approval_tool_call_id: None,
            compaction_attempted_for_current_turn: false,
            max_output_recovery_count: 0,
            terminal_backstop_turn_active: false,
            tool_call_truncated_recovery_count: 0,
            provider_chain_advances: 0,
            consecutive_empty_responses: 0,
            post_tool_empty_nudge_count: 0,
            transient_stream_retry_count: 0,
            empty_completion_redrive_count: 0,
            skip_terminal_hooks: false,
            terminal_only_active: false,
            run_started_monotonic: 0.0,
            run_started_epoch: 0.0,
            pre_terminal_self_verify_used: false,
            self_verify_extra_turns_used: 0,
            pre_dispatch_terminal_verify_used: false,
            terminal_candidate_reveto_used: false,
            finalize_prose_gate_used: false,
            pointer_answer_repair_attempts: 0,
            pointer_answer_repair_released: false,
            loop_guard_nudge_count: 0,
            live_model_name: None,
            live_thinking_enabled: None,
            live_reasoning_effort: None,
            run_settled_emitted: false,
            tool_call_ledger: Vec::new(),
            tool_call_ledger_seq: 0,
            tool_call_ledger_truncated: false,
            soft_stop_cause: None,
            soft_stop_stage: String::new(),
            run_delegated: false,
            tool_precondition_index: 0,
            tool_precondition_calls: 0,
            tool_precondition_attempts: 0,
            tool_precondition_last_error: None,
            pending_reads_forced_attempts: 0,
            turns_since_last_byte_adding_mutation: 0,
            longfile_forced_appends: 0,
            longfile_forced_finalizes: 0,
            longfile_active_path: None,
            longfile_active_file_bytes: 0,
            longfile_active_file_lines: 0,
            longfile_last_mutation_truncated: false,
            longfile_finalized: false,
            longfile_salvage_seq: 0,
            longfile_voluntary_seal_used: false,
            skill_catalog_block: None,
        })
    }

    /// Put the per-turn counters and latches back to their turn-start value.
    ///
    /// Named for what it contains rather than for the whole of "state a turn
    /// must not inherit": `consecutive_empty_responses` is per-turn in spirit
    /// too and is deliberately not reset here, because the empty-budget path
    /// leaves it at its exhausted value on purpose.
    ///
    /// Idempotent — every statement is an assignment to a constant.
    #[allow(non_snake_case)]
    pub fn _reset_per_turn_state(&mut self) {
        self.tool_call_truncated_recovery_count = 0;
        self.post_tool_empty_nudge_count = 0;
        self.empty_completion_redrive_count = 0;
        // Lower the terminal-only finalisation latch at the same boundary. The
        // latch means "the terminal-tool nudge has fired IN THIS TURN", and a
        // turn opened on an engine nudged in an EARLIER turn would begin
        // already finalising: its visible text classified as post-answer
        // narration and dropped from both the live stream and history, so the
        // turn would answer and deliver nothing.
        //
        // The wind-down's own latch is NOT cleared here and must not be: it is
        // a fact about the RUN rather than about the turn.
        self.terminal_only_active = false;
        self.transient_stream_retry_count = 0;
    }

    /// Reset the per-message recovery flags.
    ///
    /// The forced-terminal backstop is the exception: while it is armed the
    /// output-recovery budget is preserved at its exhausted value, so the
    /// backstop turn is a strictly single bounded attempt. The flag is
    /// consumed here so the constraint applies to exactly that one message.
    pub fn reset_recovery_state(&mut self) {
        self.compaction_attempted_for_current_turn = false;
        if self.terminal_backstop_turn_active {
            self.terminal_backstop_turn_active = false;
        } else {
            self.max_output_recovery_count = 0;
        }
    }

    /// Validate then apply a phase transition.
    pub fn transition_to(&mut self, new_state: LoopState) -> Result<(), InvalidStateTransition> {
        assert_transition(self.state, new_state)?;
        self.state = new_state;
        Ok(())
    }

    pub fn is_terminal(&self) -> bool {
        is_terminal(self.state)
    }

    /// The wire turn identifier for the assistant-message round now in flight.
    ///
    /// Before the first round the id collapses to the pre-loop shape, which is
    /// what a terminal emitted before any round carries.
    pub fn turn_id(&self, run_id: &str) -> String {
        if self.wire_round_seq <= 0 {
            format!("turn-{run_id}-{}", self.turn_count)
        } else {
            format!("turn-{run_id}-{}-{}", self.turn_count, self.wire_round_seq)
        }
    }

    pub fn begin_wire_round(&mut self) {
        self.wire_round_seq += 1;
        self.block_idx = 0;
    }

    pub fn next_block_idx(&mut self) -> i64 {
        let idx = self.block_idx;
        self.block_idx += 1;
        idx
    }

    pub fn reset_block_idx(&mut self) {
        self.block_idx = 0;
    }

    /// Append one dispatched tool call to the run's ledger.
    ///
    /// Past the configured cap the entry is dropped and the truncation latches;
    /// the ordinal still advances so `seq` keeps meaning "the Nth call this run
    /// made".
    pub fn record_tool_call(&mut self, name: &str, ok: bool, limit: i64) {
        self.tool_call_ledger_seq += 1;
        if self.tool_call_ledger.len() as i64 >= limit {
            self.tool_call_ledger_truncated = true;
            return;
        }
        self.tool_call_ledger.push(ToolCallLedgerEntry {
            seq: self.tool_call_ledger_seq,
            name: name.to_string(),
            ok,
        });
    }

    /// Whether evidence carries this engine's complete identity.
    pub fn evidence_origin_belongs_to_exact_engine(
        origin: &RunTreeOrigin,
        config: &QueryEngineConfigData,
    ) -> bool {
        origin.run_id == config.run_id
            && origin.root_run_id == config.root_run_id
            && origin.depth == config.run_depth
            && origin.parent_run_id == config.parent_run_id
            && origin.subagent_id == config.subagent_id
    }

    /// Whether typed evidence belongs to this engine's full tree.
    pub fn evidence_origin_belongs_to_engine_tree(
        origin: &RunTreeOrigin,
        config: &QueryEngineConfigData,
    ) -> bool {
        origin.belongs_to_root(&config.root_run_id)
    }

    /// Install a restored lifecycle after validating its run binding.
    ///
    /// A record is admitted on tree membership whether the ledger is open or
    /// sealed. Demanding the exact engine identity of an open ledger's records
    /// would reject a run resuming with evidence a descendant produced, which
    /// it can neither re-observe nor drop.
    pub fn replace_verification_lifecycle(
        &mut self,
        value: VerificationLifecycle,
        config: &QueryEngineConfigData,
    ) -> Result<(), String> {
        if let Some(candidate) = &value.candidate {
            if candidate.run_id != config.run_id {
                return Err("verification candidate run_id does not match engine run_id".into());
            }
        }
        if let Some(ledger) = &value.ledger {
            let owner = &ledger.attempt_owner;
            if value.candidate.is_none() {
                if !Self::evidence_origin_belongs_to_exact_engine(owner, config) {
                    return Err(
                        "open verification evidence attempt owner does not match engine identity"
                            .into(),
                    );
                }
            } else if !Self::evidence_origin_belongs_to_engine_tree(owner, config) {
                return Err(
                    "verification evidence attempt owner is outside the candidate run tree".into(),
                );
            }
            for record in &ledger.records {
                if !Self::evidence_origin_belongs_to_engine_tree(&record.origin, config) {
                    return Err(
                        "verification evidence origin is outside this engine's run tree".into(),
                    );
                }
            }
        }
        self.verification_lifecycle = value;
        Ok(())
    }

    /// Open one new append-only evidence ledger for this execution attempt.
    pub fn begin_evidence_collection(
        &mut self,
        ledger_id: &str,
        config: &QueryEngineConfigData,
    ) -> Result<(), String> {
        if ledger_id.is_empty() || padded(ledger_id) {
            return Err("ledger_id must not be empty or padded".into());
        }
        let current = self.verification_lifecycle.clone();
        if !matches!(
            current.state,
            VerificationState::NotRequested | VerificationState::RepairRequested
        ) {
            return Err("evidence collection can begin only for a new execution attempt".into());
        }
        self.verification_lifecycle = VerificationLifecycle {
            state: VerificationState::Executing,
            ledger: Some(EvidenceLedger {
                ledger_id: ledger_id.to_string(),
                attempt_owner: config.evidence_origin(),
                records: Vec::new(),
                inherited: None,
            }),
            repair_cycles: current.repair_cycles,
            ..Default::default()
        };
        Ok(())
    }

    /// Atomically append trusted typed observations to the open ledger.
    ///
    /// Records are accepted only from this exact engine identity. Aggregating
    /// evidence from descendant engines is a separate orchestration concern; no
    /// ancestry, subject or citation is inferred from text-shaped state here.
    pub fn append_tool_evidence(
        &mut self,
        records: &[EvidenceRecord],
        producer: Option<&EvidenceProducerBinding>,
        config: &QueryEngineConfigData,
    ) -> Result<(), String> {
        let lifecycle = self.verification_lifecycle.clone();
        let ledger = match (&lifecycle.state, &lifecycle.ledger) {
            (VerificationState::Executing, Some(ledger)) => ledger.clone(),
            _ => return Err("tool evidence requires an open executing ledger".into()),
        };
        if lifecycle.candidate.is_some() {
            return Err("tool evidence cannot be appended after candidate sealing".into());
        }
        if ledger.attempt_owner != config.evidence_origin() {
            return Err("open evidence ledger attempt owner does not match engine identity".into());
        }
        let mut new_ids: Vec<String> = Vec::new();
        let existing_ids: Vec<String> = ledger
            .records
            .iter()
            .map(|record| record.record_id.clone())
            .collect();
        for record in records {
            let origin = &record.origin;
            if origin.run_id != config.run_id {
                return Err("evidence origin run_id does not match engine run_id".into());
            }
            if origin.root_run_id != config.root_run_id {
                return Err("evidence origin root_run_id does not match engine root_run_id".into());
            }
            if origin.depth != config.run_depth {
                return Err("evidence origin depth does not match engine run_depth".into());
            }
            if origin.parent_run_id != config.parent_run_id {
                return Err(
                    "evidence origin parent_run_id does not match engine parent_run_id".into(),
                );
            }
            if origin.subagent_id != config.subagent_id {
                return Err("evidence origin subagent_id does not match engine subagent_id".into());
            }
            if let Some(producer) = producer {
                if record.producer_id != producer.producer_id
                    || record.producer_revision != producer.producer_revision
                {
                    return Err("evidence producer does not match registered tool binding".into());
                }
            }
            if existing_ids.contains(&record.record_id) || new_ids.contains(&record.record_id) {
                return Err(format!(
                    "evidence record already exists: {}",
                    record.record_id
                ));
            }
            new_ids.push(record.record_id.clone());
        }
        // Build the replacement first: a validation failure above leaves the
        // current immutable ledger untouched, a duplicate mid-batch included.
        let mut updated = ledger;
        for record in records {
            updated = updated.append(record.clone())?;
        }
        let mut next = lifecycle;
        next.ledger = Some(updated);
        self.verification_lifecycle = next;
        Ok(())
    }

    /// Pin a candidate to the exact current evidence ledger and seal it.
    pub fn seal_candidate(
        &mut self,
        candidate: CandidateBundle,
        config: &QueryEngineConfigData,
    ) -> Result<(), String> {
        let lifecycle = self.verification_lifecycle.clone();
        let ledger = match (&lifecycle.state, &lifecycle.ledger) {
            (VerificationState::Executing, Some(ledger)) => ledger.clone(),
            _ => return Err("candidate sealing requires an open executing ledger".into()),
        };
        if candidate.run_id != config.run_id {
            return Err("verification candidate run_id does not match engine run_id".into());
        }
        if ledger.attempt_owner != config.evidence_origin() {
            return Err("open evidence ledger attempt owner does not match engine identity".into());
        }
        let reference = &candidate.evidence_ledger;
        if reference.ledger_id != ledger.ledger_id || reference.digest != ledger.digest() {
            return Err("candidate evidence ledger reference does not match current ledger".into());
        }
        self.verification_lifecycle = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ledger: Some(ledger),
            candidate: Some(candidate),
            repair_cycles: lifecycle.repair_cycles,
            ..Default::default()
        };
        Ok(())
    }

    /// The messages that belong to this run, in history order.
    ///
    /// The run boundary itself is stated once, beside the loop's other
    /// run-scoped questions; this only walks the conversation through it.
    pub fn this_run_messages(&self) -> impl Iterator<Item = &Message> {
        self.history
            .iter()
            .filter(|message| crate::runtime::query::is_this_run_message(message))
    }

    /// The assistant turns carrying this run's model's own words.
    pub fn this_run_model_turns(&self) -> impl Iterator<Item = &Message> {
        self.history
            .iter()
            .filter(|message| crate::runtime::query::is_this_run_model_turn(message))
    }

    /// Whether this run has produced a visible assistant answer in prose.
    ///
    /// The question a caller downstream of the run actually has: was the user
    /// answered? Neither the phase nor the stop reason carries it — a run can
    /// finish cleanly having said nothing the user can read, and a run that
    /// ended in error may have delivered its answer before the failure. Turns
    /// seeded from earlier runs of the session, and the runtime's own recovery
    /// scaffolding, are excluded: an earlier run's fluent reply is the exact
    /// thing that would make an unanswered run look answered.
    ///
    /// The rule itself is stated beside the loop's other run-scoped
    /// questions; the engine reads it because the snapshot carries the answer
    /// on every write.
    pub fn run_has_final_answer(&self) -> bool {
        crate::runtime::query::run_has_final_answer(self.this_run_model_turns())
    }

    /// Apply the authoritative public delivery boundary to one turn event.
    ///
    /// In gated mode a reader envelope is deferred until its terminal shape is
    /// known. Once a content block appears the whole envelope is discarded; a
    /// tool-only envelope is released in its original, well-formed order at
    /// `message_stop`. Independent state progress still passes through.
    pub fn project_public_turn_event(&mut self, event: TurnEvent) -> Vec<TurnEvent> {
        if !self.candidate_delivery_gate.is_gated() {
            return vec![event];
        }
        if event.kind == EventType::MessageStart {
            // A malformed producer may send consecutive starts. Neither
            // envelope is proven tool-only, so fail closed for the unfinished
            // one rather than exposing a reader frame before a later content
            // block makes it unauthorized.
            self.pending_public_reader_turn_events.clear();
            if self.pending_public_message_start.is_some() {
                self.pending_public_message_start = Some(event);
                self.holding_reader_message = false;
                return Vec::new();
            }
            self.pending_public_message_start = Some(event);
            return Vec::new();
        }
        if matches!(
            event.kind,
            EventType::ContentBlockStart
                | EventType::ContentBlockDelta
                | EventType::ContentBlockStop
        ) {
            self.pending_public_message_start = None;
            self.pending_public_reader_turn_events.clear();
            self.holding_reader_message = true;
            return Vec::new();
        }
        if event.kind == EventType::MessageStop {
            if self.holding_reader_message {
                self.holding_reader_message = false;
                self.pending_public_message_start = None;
                self.pending_public_reader_turn_events.clear();
                return Vec::new();
            }
            if let Some(pending) = self.pending_public_message_start.take() {
                let mut out = vec![pending];
                out.append(&mut self.pending_public_reader_turn_events);
                out.push(event);
                return out;
            }
            return if self.candidate_delivery_gate.permits(&event) {
                vec![event]
            } else {
                Vec::new()
            };
        }
        if READER_TURN_INTERIOR_EVENT_TYPES.contains(&event.kind) {
            if self.pending_public_message_start.is_some() {
                self.pending_public_reader_turn_events.push(event);
                return Vec::new();
            }
            if self.holding_reader_message {
                return Vec::new();
            }
        }
        if self.candidate_delivery_gate.permits(&event) {
            vec![event]
        } else {
            Vec::new()
        }
    }
}

// ---------------------------------------------------------------------------
// snapshot / resume
// ---------------------------------------------------------------------------

/// The compaction fields a snapshot carries, read off the live state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionSnapshot {
    pub retry_count: i64,
    pub summarised_turn_ids: Vec<String>,
    pub blob_refs_created: Vec<String>,
}

impl CompactionSnapshot {
    pub fn from_state(state: &CompactionState) -> Self {
        Self {
            retry_count: state.retry_count,
            summarised_turn_ids: state.summarised_turn_ids.iter().cloned().collect(),
            blob_refs_created: state.blob_refs_created.clone(),
        }
    }
}

/// Everything the binding layer supplies that this crate does not own.
///
/// The loose per-run collections stay with the caller's own Python objects, so
/// they arrive here already read out in the shape the snapshot writes.
#[derive(Debug, Clone, Default)]
pub struct SnapshotExtras {
    pub usage: TokenUsage,
    pub compaction: CompactionSnapshot,
    pub deadline_elapsed_seconds: f64,
    pub has_final_answer: bool,
    /// Keyed by the snapshot's own field name.
    pub containers: IndexMap<String, Value>,
}

fn optional(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::from(text.clone()),
        None => Value::Null,
    }
}

fn container(extras: &SnapshotExtras, key: &str) -> Value {
    extras.containers.get(key).cloned().unwrap_or(Value::Null)
}

impl EngineState {
    /// Serialise the engine state for the host's hot store.
    ///
    /// The key order is the declaration order the reference writes, because a
    /// consumer diffs two snapshots byte for byte.
    pub fn snapshot(
        &self,
        config: &QueryEngineConfigData,
        extras: &SnapshotExtras,
    ) -> IndexMap<String, Value> {
        let mut out: IndexMap<String, Value> = IndexMap::new();
        out.insert("run_id".into(), Value::from(config.run_id.clone()));
        out.insert("tenant_id".into(), Value::from(config.tenant_id.clone()));
        out.insert("session_id".into(), Value::from(config.session_id.clone()));
        out.insert("subagent_id".into(), optional(&config.subagent_id));
        out.insert("parent_run_id".into(), optional(&config.parent_run_id));
        out.insert(
            "root_run_id".into(),
            Value::from(config.root_run_id.clone()),
        );
        // This binding decides whether provider frames are reader-visible. It
        // is durable admission state, not an executor-local default that a
        // recovering process may choose for itself.
        out.insert(
            "verification_delivery".into(),
            match config.verification_delivery {
                Some(delivery) => Value::from(delivery.as_str()),
                None => Value::Null,
            },
        );
        out.insert("model_name".into(), Value::from(config.model_name.clone()));
        out.insert(
            "history".into(),
            Value::Array(
                self.history
                    .iter()
                    .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
                    .collect(),
            ),
        );
        out.insert("state".into(), Value::from(self.state.as_str()));
        out.insert("turn_count".into(), Value::from(self.turn_count));
        out.insert(
            "pending_approval_tool_call_id".into(),
            optional(&self.pending_approval_tool_call_id),
        );
        out.insert(
            "usage".into(),
            serde_json::to_value(extras.usage.to_map()).unwrap_or(Value::Null),
        );
        out.insert(
            "last_observed_prompt_tokens".into(),
            Value::from(self.last_observed_prompt_tokens),
        );
        let mut compaction = Map::new();
        compaction.insert(
            "retry_count".into(),
            Value::from(extras.compaction.retry_count),
        );
        compaction.insert(
            "summarised_turn_ids".into(),
            Value::from(extras.compaction.summarised_turn_ids.clone()),
        );
        compaction.insert(
            "blob_refs_created".into(),
            Value::from(extras.compaction.blob_refs_created.clone()),
        );
        out.insert("compaction".into(), Value::Object(compaction));
        out.insert(
            "last_heartbeat_ms".into(),
            Value::from(self.last_heartbeat_ms),
        );
        out.insert(
            "terminal_only_active".into(),
            Value::from(self.terminal_only_active),
        );
        out.insert("run_delegated".into(), Value::from(self.run_delegated));
        out.insert(
            "run_started_epoch".into(),
            serde_json::json!(self.run_started_epoch),
        );
        out.insert(
            "run_deadline_elapsed_seconds".into(),
            serde_json::json!(extras.deadline_elapsed_seconds),
        );
        out.insert(
            "pre_terminal_self_verify_used".into(),
            Value::from(self.pre_terminal_self_verify_used),
        );
        out.insert(
            "self_verify_extra_turns_used".into(),
            Value::from(self.self_verify_extra_turns_used),
        );
        out.insert(
            "pre_dispatch_terminal_verify_used".into(),
            Value::from(self.pre_dispatch_terminal_verify_used),
        );
        out.insert(
            "terminal_candidate".into(),
            container(extras, "terminal_candidate"),
        );
        out.insert(
            "terminal_candidate_reveto_used".into(),
            Value::from(self.terminal_candidate_reveto_used),
        );
        out.insert(
            "finalize_prose_gate_used".into(),
            Value::from(self.finalize_prose_gate_used),
        );
        out.insert(
            "pointer_answer_repair_attempts".into(),
            Value::from(self.pointer_answer_repair_attempts),
        );
        out.insert(
            "pointer_answer_repair_released".into(),
            Value::from(self.pointer_answer_repair_released),
        );
        out.insert(
            "circuit_broken_tools".into(),
            container(extras, "circuit_broken_tools"),
        );
        out.insert(
            "circuit_breaker_notified_tools".into(),
            container(extras, "circuit_breaker_notified_tools"),
        );
        out.insert(
            "circuit_breaker_streak".into(),
            container(extras, "circuit_breaker_streak"),
        );
        out.insert(
            "tool_precondition_index".into(),
            Value::from(self.tool_precondition_index),
        );
        out.insert(
            "tool_precondition_calls".into(),
            Value::from(self.tool_precondition_calls),
        );
        out.insert(
            "tool_precondition_attempts".into(),
            Value::from(self.tool_precondition_attempts),
        );
        out.insert(
            "tool_precondition_last_error".into(),
            optional(&self.tool_precondition_last_error),
        );
        out.insert(
            "pending_read_paths".into(),
            container(extras, "pending_read_paths"),
        );
        out.insert(
            "pending_reads_satisfied".into(),
            container(extras, "pending_reads_satisfied"),
        );
        out.insert(
            "pending_reads_abandoned".into(),
            container(extras, "pending_reads_abandoned"),
        );
        out.insert(
            "pending_reads_forced_attempts".into(),
            Value::from(self.pending_reads_forced_attempts),
        );
        out.insert(
            "turns_since_last_byte_adding_mutation".into(),
            Value::from(self.turns_since_last_byte_adding_mutation),
        );
        out.insert(
            "longfile_forced_appends".into(),
            Value::from(self.longfile_forced_appends),
        );
        out.insert(
            "longfile_forced_finalizes".into(),
            Value::from(self.longfile_forced_finalizes),
        );
        out.insert(
            "longfile_active_path".into(),
            optional(&self.longfile_active_path),
        );
        out.insert(
            "longfile_active_file_bytes".into(),
            Value::from(self.longfile_active_file_bytes),
        );
        out.insert(
            "longfile_active_file_lines".into(),
            Value::from(self.longfile_active_file_lines),
        );
        out.insert(
            "longfile_mutation_deltas".into(),
            container(extras, "longfile_mutation_deltas"),
        );
        out.insert(
            "longfile_last_mutation_truncated".into(),
            Value::from(self.longfile_last_mutation_truncated),
        );
        out.insert(
            "longfile_finalized".into(),
            Value::from(self.longfile_finalized),
        );
        out.insert(
            "longfile_truncated_paths".into(),
            container(extras, "longfile_truncated_paths"),
        );
        out.insert(
            "longfile_appends_per_path".into(),
            container(extras, "longfile_appends_per_path"),
        );
        out.insert(
            "longfile_salvage_seq".into(),
            Value::from(self.longfile_salvage_seq),
        );
        out.insert(
            "longfile_voluntary_seal_used".into(),
            Value::from(self.longfile_voluntary_seal_used),
        );
        out.insert(
            "pinned_tool_result_ids".into(),
            container(extras, "pinned_tool_result_ids"),
        );
        out.insert(
            "identical_tool_counts".into(),
            container(extras, "identical_tool_counts"),
        );
        out.insert(
            "loop_guard_nudge_count".into(),
            Value::from(self.loop_guard_nudge_count),
        );
        out.insert("steer_queue".into(), container(extras, "steer_queue"));
        out.insert(
            "follow_up_queue".into(),
            container(extras, "follow_up_queue"),
        );
        out.insert("live_model_name".into(), optional(&self.live_model_name));
        out.insert(
            "live_thinking_enabled".into(),
            match self.live_thinking_enabled {
                Some(flag) => Value::from(flag),
                None => Value::Null,
            },
        );
        out.insert(
            "live_reasoning_effort".into(),
            optional(&self.live_reasoning_effort),
        );
        out.insert(
            "run_settled_emitted".into(),
            Value::from(self.run_settled_emitted),
        );
        out.insert(
            "tool_call_ledger".into(),
            Value::Array(
                self.tool_call_ledger
                    .iter()
                    .map(|entry| serde_json::to_value(entry.to_map()).unwrap_or(Value::Null))
                    .collect(),
            ),
        );
        out.insert(
            "tool_call_ledger_seq".into(),
            Value::from(self.tool_call_ledger_seq),
        );
        out.insert(
            "tool_call_ledger_truncated".into(),
            Value::from(self.tool_call_ledger_truncated),
        );
        out.insert("soft_stop_cause".into(), optional(&self.soft_stop_cause));
        out.insert(
            "soft_stop_stage".into(),
            Value::from(self.soft_stop_stage.clone()),
        );
        out.insert(
            "has_final_answer".into(),
            Value::from(extras.has_final_answer),
        );
        if self.verification_lifecycle != VerificationLifecycle::default() {
            out.insert(
                "verification".into(),
                self.verification_lifecycle.snapshot(),
            );
        }
        out.insert("open_intents".into(), container(extras, "open_intents"));
        out.insert("usage_rows".into(), container(extras, "usage_rows"));
        out.insert("lanes".into(), container(extras, "lanes"));
        out
    }
}

// --- restore ---------------------------------------------------------------

fn read_bool(snapshot: &Map<String, Value>, key: &str) -> bool {
    match snapshot.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn read_i64(snapshot: &Map<String, Value>, key: &str, fallback: i64) -> i64 {
    match snapshot.get(key) {
        None | Some(Value::Null) => fallback,
        Some(Value::Bool(flag)) => i64::from(*flag),
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(fallback),
        Some(Value::String(text)) => text.parse::<i64>().unwrap_or(fallback),
        _ => fallback,
    }
}

fn read_string(snapshot: &Map<String, Value>, key: &str) -> Option<String> {
    match snapshot.get(key) {
        Some(Value::String(text)) => Some(text.clone()),
        _ => None,
    }
}

fn string_list(value: Option<&Value>, drop_empty: bool) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .filter(|item| !drop_empty || !item.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// The counted maps a resume rebuilds: a bool is not an int here.
fn int_map(value: Option<&Value>) -> IndexMap<String, i64> {
    let mut out = IndexMap::new();
    if let Some(Value::Object(map)) = value {
        for (key, item) in map {
            if let Value::Number(n) = item {
                if let Some(count) = n.as_i64() {
                    out.insert(key.clone(), count);
                }
            }
        }
    }
    out
}

/// What a resume hands back for the binding layer to write into its own objects.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RestoredContainers {
    pub terminal_candidate: Option<Value>,
    pub circuit_broken_tools: Vec<String>,
    pub circuit_breaker_notified_tools: Vec<String>,
    pub circuit_breaker_streak: Option<IndexMap<String, Value>>,
    pub pending_read_paths: Vec<String>,
    pub pending_reads_satisfied: Vec<String>,
    pub pending_reads_abandoned: Vec<String>,
    pub longfile_mutation_deltas: Vec<i64>,
    pub longfile_truncated_paths: Vec<String>,
    pub longfile_appends_per_path: IndexMap<String, i64>,
    pub pinned_tool_result_ids: Vec<String>,
    pub identical_tool_counts: IndexMap<String, i64>,
    pub steer_queue: Vec<Value>,
    pub follow_up_queue: Vec<Value>,
    pub open_intents: Vec<Value>,
    pub usage_rows: Vec<Value>,
    pub lanes: Vec<Value>,
}

/// What a resume rehydrates, alongside the state it wrote in place.
#[derive(Debug, Clone, PartialEq)]
pub struct Restored {
    pub usage: TokenUsage,
    pub compaction: CompactionSnapshot,
    pub containers: RestoredContainers,
}

impl EngineState {
    /// Rehydrate the engine from a snapshot.
    ///
    /// The delivery binding and the deadline clock are validated before any
    /// mutation: a delivery downgrade would make held provider content visible
    /// after recovery, and a malformed clock must not half-restore a run.
    pub fn resume_from_snapshot(
        &mut self,
        snapshot: &Map<String, Value>,
        config: &QueryEngineConfigData,
        now_wall: f64,
        now_monotonic: f64,
    ) -> Result<Restored, String> {
        let expected_delivery = match config.verification_delivery {
            Some(delivery) => Value::from(delivery.as_str()),
            None => Value::Null,
        };
        match snapshot.get("verification_delivery") {
            Some(persisted) if *persisted == expected_delivery => {}
            _ => return Err("verification delivery snapshot binding does not match engine".into()),
        }

        // A future epoch is legal (clock skew); NaN, infinity, a negative and a
        // non-numeric value are not.
        let restored_deadline = restore_deadline_clock(
            &DeadlineField::from_value(snapshot.get("run_started_epoch")),
            &DeadlineField::from_value(snapshot.get("run_deadline_elapsed_seconds")),
            now_wall,
            now_monotonic,
        )
        .map_err(|e| e.0)?;

        let mut history: Vec<Message> = Vec::new();
        if let Some(Value::Array(items)) = snapshot.get("history") {
            for item in items {
                history.push(
                    serde_json::from_value(item.clone()).map_err(|e| format!("history: {e}"))?,
                );
            }
        }
        self.history = history;
        let state_value = read_string(snapshot, "state").unwrap_or_else(|| "pending".to_string());
        self.state = LoopState::parse(&state_value)
            .ok_or_else(|| format!("invalid LoopState: {state_value}"))?;
        self.turn_count = read_i64(snapshot, "turn_count", 0);
        self.pending_approval_tool_call_id = read_string(snapshot, "pending_approval_tool_call_id");
        let usage = TokenUsage::from_value(snapshot.get("usage").unwrap_or(&Value::Null));
        self.last_observed_prompt_tokens = read_i64(snapshot, "last_observed_prompt_tokens", 0);

        let compaction_value = snapshot.get("compaction").cloned().unwrap_or(Value::Null);
        let compaction_map = compaction_value.as_object().cloned().unwrap_or_default();
        let compaction = CompactionSnapshot {
            retry_count: read_i64(&compaction_map, "retry_count", 0),
            summarised_turn_ids: string_list(compaction_map.get("summarised_turn_ids"), false),
            blob_refs_created: string_list(compaction_map.get("blob_refs_created"), false),
        };
        self.last_heartbeat_ms = read_i64(snapshot, "last_heartbeat_ms", 0);

        let snapshot_root_run_id = read_string(snapshot, "root_run_id");
        let root_binding_matches = matches!(
            &snapshot_root_run_id,
            Some(value) if !value.is_empty() && *value == config.root_run_id
        );
        let snapshot_run_id = read_string(snapshot, "run_id");
        let run_binding_matches = matches!(
            &snapshot_run_id,
            Some(value) if !value.is_empty() && *value == config.run_id
        );
        let parent_matches = snapshot.contains_key("parent_run_id")
            && snapshot
                .get("parent_run_id")
                .cloned()
                .unwrap_or(Value::Null)
                == optional(&config.parent_run_id);
        let subagent_matches = snapshot.contains_key("subagent_id")
            && snapshot.get("subagent_id").cloned().unwrap_or(Value::Null)
                == optional(&config.subagent_id);
        let snapshot_identity_matches = parent_matches && subagent_matches;
        if let Some(persisted) = snapshot.get("verification") {
            let lifecycle = VerificationLifecycle::from_snapshot(persisted);
            let bound = root_binding_matches && run_binding_matches && snapshot_identity_matches;
            let installed = if bound {
                self.replace_verification_lifecycle(lifecycle, config)
            } else {
                Err("verification snapshot run binding does not match engine".to_string())
            };
            if installed.is_err() {
                self.verification_lifecycle = VerificationLifecycle {
                    state: VerificationState::Failed,
                    restore_error: Some("verification snapshot run binding failed".into()),
                    ..Default::default()
                };
            }
        } else {
            self.verification_lifecycle = VerificationLifecycle::default();
        }

        self.terminal_only_active = read_bool(snapshot, "terminal_only_active");
        self.run_delegated = read_bool(snapshot, "run_delegated");
        // The synthetic monotonic start can legitimately be negative when the
        // persisted elapsed exceeds this process's uptime; zero alone is the
        // unstamped sentinel, so a run preserves every non-zero re-anchor.
        self.run_started_epoch = restored_deadline.epoch;
        self.run_started_monotonic = restored_deadline.monotonic_anchor;
        self.pre_terminal_self_verify_used = read_bool(snapshot, "pre_terminal_self_verify_used");
        self.self_verify_extra_turns_used = read_i64(snapshot, "self_verify_extra_turns_used", 0);
        self.pre_dispatch_terminal_verify_used =
            read_bool(snapshot, "pre_dispatch_terminal_verify_used");
        let terminal_candidate = match snapshot.get("terminal_candidate") {
            Some(Value::Object(map)) => Some(Value::Object(map.clone())),
            _ => None,
        };
        self.terminal_candidate_reveto_used = read_bool(snapshot, "terminal_candidate_reveto_used");
        self.finalize_prose_gate_used = read_bool(snapshot, "finalize_prose_gate_used");
        self.pointer_answer_repair_attempts =
            read_i64(snapshot, "pointer_answer_repair_attempts", 0);
        self.pointer_answer_repair_released = read_bool(snapshot, "pointer_answer_repair_released");

        // Coerce defensively: only a string entry survives, so a corrupted
        // snapshot cannot block a non-string "tool".
        let circuit_broken_tools = string_list(snapshot.get("circuit_broken_tools"), false);
        let circuit_breaker_notified_tools =
            string_list(snapshot.get("circuit_breaker_notified_tools"), false);
        // Only a well-shaped streak survives; anything else resumes with none.
        // A bool is an int in the reference's type system, so it is refused
        // explicitly rather than restored as a count.
        let circuit_breaker_streak = match snapshot.get("circuit_breaker_streak") {
            Some(Value::Object(map)) => {
                let tool_name = map.get("tool_name").and_then(Value::as_str);
                let error_class = map.get("error_class").and_then(Value::as_str);
                let count = match map.get("count") {
                    Some(Value::Number(n)) => n.as_i64(),
                    _ => None,
                };
                match (tool_name, error_class, count) {
                    (Some(tool_name), Some(error_class), Some(count)) if count >= 0 => {
                        let mut streak = IndexMap::new();
                        streak.insert("tool_name".to_string(), Value::from(tool_name));
                        streak.insert("error_class".to_string(), Value::from(error_class));
                        streak.insert("count".to_string(), Value::from(count));
                        Some(streak)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        self.tool_precondition_index = read_i64(snapshot, "tool_precondition_index", 0);
        self.tool_precondition_calls = read_i64(snapshot, "tool_precondition_calls", 0);
        self.tool_precondition_attempts = read_i64(snapshot, "tool_precondition_attempts", 0);
        self.tool_precondition_last_error = read_string(snapshot, "tool_precondition_last_error");

        let pending_read_paths = string_list(snapshot.get("pending_read_paths"), true);
        let pending_reads_satisfied = string_list(snapshot.get("pending_reads_satisfied"), true);
        let pending_reads_abandoned = string_list(snapshot.get("pending_reads_abandoned"), true);
        self.pending_reads_forced_attempts = read_i64(snapshot, "pending_reads_forced_attempts", 0);

        self.turns_since_last_byte_adding_mutation =
            read_i64(snapshot, "turns_since_last_byte_adding_mutation", 0);
        self.longfile_forced_appends = read_i64(snapshot, "longfile_forced_appends", 0);
        self.longfile_forced_finalizes = read_i64(snapshot, "longfile_forced_finalizes", 0);
        self.longfile_active_path = read_string(snapshot, "longfile_active_path");
        self.longfile_active_file_bytes = read_i64(snapshot, "longfile_active_file_bytes", 0);
        self.longfile_active_file_lines = read_i64(snapshot, "longfile_active_file_lines", 0);
        let longfile_mutation_deltas = match snapshot.get("longfile_mutation_deltas") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| match item {
                    Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
                    Value::Bool(flag) => Some(i64::from(*flag)),
                    _ => None,
                })
                .collect::<Option<Vec<i64>>>()
                .ok_or_else(|| String::from("longfile_mutation_deltas holds a non-integer"))?,
            _ => Vec::new(),
        };
        self.longfile_last_mutation_truncated =
            read_bool(snapshot, "longfile_last_mutation_truncated");
        self.longfile_finalized = read_bool(snapshot, "longfile_finalized");
        let longfile_truncated_paths = string_list(snapshot.get("longfile_truncated_paths"), false);
        let longfile_appends_per_path = int_map(snapshot.get("longfile_appends_per_path"));
        self.longfile_salvage_seq = read_i64(snapshot, "longfile_salvage_seq", 0);
        self.longfile_voluntary_seal_used = read_bool(snapshot, "longfile_voluntary_seal_used");

        let pinned_tool_result_ids = string_list(snapshot.get("pinned_tool_result_ids"), false);
        let identical_tool_counts = int_map(snapshot.get("identical_tool_counts"));
        self.loop_guard_nudge_count = read_i64(snapshot, "loop_guard_nudge_count", 0);
        let objects = |value: Option<&Value>| -> Vec<Value> {
            match value {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter(|item| item.is_object())
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            }
        };
        let steer_queue = objects(snapshot.get("steer_queue"));
        let follow_up_queue = objects(snapshot.get("follow_up_queue"));
        self.live_model_name = read_string(snapshot, "live_model_name");
        self.live_thinking_enabled = if snapshot.contains_key("live_thinking_enabled") {
            match snapshot.get("live_thinking_enabled") {
                None | Some(Value::Null) => None,
                Some(value) => Some(match value {
                    Value::Bool(flag) => *flag,
                    Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
                    Value::String(text) => !text.is_empty(),
                    Value::Array(items) => !items.is_empty(),
                    Value::Object(map) => !map.is_empty(),
                    Value::Null => false,
                }),
            }
        } else {
            None
        };
        self.live_reasoning_effort = read_string(snapshot, "live_reasoning_effort");
        self.run_settled_emitted = read_bool(snapshot, "run_settled_emitted");

        let mut ledger: Vec<ToolCallLedgerEntry> = Vec::new();
        if let Some(Value::Array(items)) = snapshot.get("tool_call_ledger") {
            for item in items {
                let Some(entry) = item.as_object() else {
                    continue;
                };
                ledger.push(ToolCallLedgerEntry {
                    seq: read_i64(entry, "seq", 0),
                    name: entry
                        .get("name")
                        .map(value_as_str)
                        .unwrap_or_else(|| String::from("")),
                    ok: read_bool(entry, "ok"),
                });
            }
        }
        let ledger_len = ledger.len() as i64;
        self.tool_call_ledger = ledger;
        self.tool_call_ledger_seq = read_i64(snapshot, "tool_call_ledger_seq", ledger_len);
        self.tool_call_ledger_truncated = read_bool(snapshot, "tool_call_ledger_truncated");
        self.soft_stop_cause = read_string(snapshot, "soft_stop_cause").filter(|s| !s.is_empty());
        self.soft_stop_stage = read_string(snapshot, "soft_stop_stage").unwrap_or_default();

        Ok(Restored {
            usage,
            compaction,
            containers: RestoredContainers {
                terminal_candidate,
                circuit_broken_tools,
                circuit_breaker_notified_tools,
                circuit_breaker_streak,
                pending_read_paths,
                pending_reads_satisfied,
                pending_reads_abandoned,
                longfile_mutation_deltas,
                longfile_truncated_paths,
                longfile_appends_per_path,
                pinned_tool_result_ids,
                identical_tool_counts,
                steer_queue,
                follow_up_queue,
                open_intents: objects(snapshot.get("open_intents")),
                usage_rows: objects(snapshot.get("usage_rows")),
                lanes: objects(snapshot.get("lanes")),
            },
        })
    }
}

/// Render a snapshot value the way the reference's `str()` does.
fn value_as_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::{ContentBlock, MessageRole, utc_now};

    fn config(run_id: &str) -> QueryEngineConfigData {
        let mut config = QueryEngineConfigData {
            run_id: run_id.to_string(),
            tenant_id: "tenant-test".into(),
            session_id: "session-test".into(),
            model_name: "model-test".into(),
            ..Default::default()
        };
        config.validate().expect("config");
        config
    }

    fn user(text: &str) -> Message {
        Message {
            role: MessageRole::User,
            content_blocks: vec![ContentBlock::text_block(text)],
            reasoning_content: None,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        }
    }

    fn extras() -> SnapshotExtras {
        let mut containers = IndexMap::new();
        for key in ["terminal_candidate", "circuit_breaker_streak"] {
            containers.insert(key.to_string(), Value::Null);
        }
        for key in [
            "circuit_broken_tools",
            "circuit_breaker_notified_tools",
            "pending_read_paths",
            "pending_reads_satisfied",
            "pending_reads_abandoned",
            "longfile_mutation_deltas",
            "longfile_truncated_paths",
            "pinned_tool_result_ids",
            "steer_queue",
            "follow_up_queue",
            "open_intents",
            "usage_rows",
            "lanes",
        ] {
            containers.insert(key.to_string(), Value::Array(Vec::new()));
        }
        for key in ["longfile_appends_per_path", "identical_tool_counts"] {
            containers.insert(key.to_string(), Value::Object(Map::new()));
        }
        SnapshotExtras {
            containers,
            ..Default::default()
        }
    }

    // --- config ---------------------------------------------------------

    #[test]
    fn a_root_config_adopts_its_own_run_id_as_the_tree_root() {
        let config = config("root-run");
        assert_eq!(config.root_run_id, "root-run");
        assert_eq!(config.run_depth, 0);
    }

    #[test]
    fn a_half_declared_child_topology_is_refused() {
        let mut partial = config("child-run");
        partial.root_run_id = "root-run".into();
        partial.parent_run_id = Some("parent-run".into());
        assert!(
            partial
                .validate()
                .unwrap_err()
                .contains("parent_run_id and subagent_id")
        );
    }

    #[test]
    fn a_depth_that_contradicts_the_ids_is_refused() {
        let mut root = config("root-run");
        root.run_depth = 1;
        assert!(root.validate().unwrap_err().contains("run_depth 0"));

        let mut child = config("child-run");
        child.root_run_id = "root-run".into();
        child.parent_run_id = Some("parent-run".into());
        child.subagent_id = Some("worker".into());
        child.run_depth = 0;
        assert!(
            child
                .validate()
                .unwrap_err()
                .contains("run_depth below the root")
        );
        child.run_depth = 2;
        assert!(child.validate().is_ok());
    }

    #[test]
    fn a_padded_identifier_is_refused_everywhere_it_appears() {
        let mut padded_run = config("run");
        padded_run.run_id = " run ".into();
        assert!(padded_run.validate().unwrap_err().contains("run_id"));

        let mut cyclic = config("child-run");
        cyclic.root_run_id = "root-run".into();
        cyclic.parent_run_id = Some("child-run".into());
        cyclic.subagent_id = Some("worker".into());
        cyclic.run_depth = 1;
        assert!(
            cyclic
                .validate()
                .unwrap_err()
                .contains("itself as parent_run_id")
        );
    }

    #[test]
    fn the_loop_axes_report_the_accepted_vocabulary() {
        let mut bad_mode = config("run");
        bad_mode.run_mode = "sideways".into();
        let message = bad_mode.validate().unwrap_err();
        assert!(message.contains("('direct', 'deep')"));
        assert!(message.contains("'sideways'"));

        let mut bad_effort = config("run");
        bad_effort.reasoning_effort = "extreme".into();
        assert!(
            bad_effort
                .validate()
                .unwrap_err()
                .contains("'minimal', 'low', 'medium', 'high', 'xhigh'")
        );

        let mut bad_profile = config("run");
        bad_profile.execution_profile = "sketch".into();
        assert!(
            bad_profile
                .validate()
                .unwrap_err()
                .contains("'default' or 'plan'")
        );
    }

    #[test]
    fn a_precondition_beyond_its_bound_is_refused() {
        let mut over_entries = config("run");
        over_entries.rc.run_tool_precondition_max_entries = 1;
        over_entries.tool_preconditions = vec![
            ToolPrecondition {
                tool: "A".into(),
                calls: 1,
            },
            ToolPrecondition {
                tool: "B".into(),
                calls: 1,
            },
        ];
        assert!(
            over_entries
                .validate()
                .unwrap_err()
                .contains("run_tool_precondition_max_entries")
        );

        let mut over_calls = config("run");
        over_calls.rc.run_tool_precondition_max_calls = 2;
        over_calls.tool_preconditions = vec![ToolPrecondition {
            tool: "A".into(),
            calls: 9,
        }];
        assert!(
            over_calls
                .validate()
                .unwrap_err()
                .contains("run_tool_precondition_max_calls")
        );

        let mut nameless = config("run");
        nameless.tool_preconditions = vec![ToolPrecondition {
            tool: String::new(),
            calls: 1,
        }];
        assert!(nameless.validate().unwrap_err().contains("empty tool name"));
    }

    // --- state ----------------------------------------------------------

    #[test]
    fn a_fresh_engine_starts_pending_with_nothing_behind_it() {
        let state = EngineState::new(&config("run")).expect("state");
        assert_eq!(state.state, LoopState::Pending);
        assert_eq!(state.turn_count, 0);
        assert!(state.history.is_empty());
        assert!(!state.is_terminal());
    }

    #[test]
    fn an_illegal_transition_is_refused_and_leaves_the_phase_alone() {
        let mut state = EngineState::new(&config("run")).expect("state");
        assert!(state.transition_to(LoopState::Compacting).is_err());
        assert_eq!(state.state, LoopState::Pending);
        state.transition_to(LoopState::Running).expect("running");
        state
            .transition_to(LoopState::Completed)
            .expect("completed");
        assert!(state.is_terminal());
    }

    #[test]
    fn a_wire_round_makes_the_turn_id_distinct_and_restarts_the_block_index() {
        let mut state = EngineState::new(&config("r1")).expect("state");
        state.turn_count = 1;
        assert_eq!(state.turn_id("r1"), "turn-r1-1");
        state.begin_wire_round();
        assert_eq!(state.turn_id("r1"), "turn-r1-1-1");
        assert_eq!(state.next_block_idx(), 0);
        assert_eq!(state.next_block_idx(), 1);
        state.begin_wire_round();
        assert_eq!(state.turn_id("r1"), "turn-r1-1-2");
        assert_eq!(state.next_block_idx(), 0);
        state.reset_block_idx();
        assert_eq!(state.next_block_idx(), 0);
    }

    #[test]
    fn the_ledger_keeps_the_head_and_the_ordinal_counts_past_the_cap() {
        let mut state = EngineState::new(&config("run")).expect("state");
        for _ in 0..5 {
            state.record_tool_call("Read", true, 2);
        }
        assert_eq!(state.tool_call_ledger.len(), 2);
        assert!(state.tool_call_ledger_truncated);
        assert_eq!(state.tool_call_ledger_seq, 5);
        assert_eq!(state.tool_call_ledger[0].seq, 1);
        assert_eq!(state.tool_call_ledger[1].seq, 2);
    }

    #[test]
    fn the_turn_reset_lowers_the_terminal_latch_and_not_the_wind_down() {
        let mut state = EngineState::new(&config("run")).expect("state");
        state.terminal_only_active = true;
        state.soft_stop_cause = Some("tool_call_budget".into());
        state.consecutive_empty_responses = 3;
        state.tool_call_truncated_recovery_count = 2;
        state._reset_per_turn_state();
        assert!(!state.terminal_only_active);
        assert_eq!(state.soft_stop_cause.as_deref(), Some("tool_call_budget"));
        assert_eq!(state.consecutive_empty_responses, 3);
        assert_eq!(state.tool_call_truncated_recovery_count, 0);
    }

    #[test]
    fn the_backstop_turn_keeps_its_exhausted_output_budget_exactly_once() {
        let mut state = EngineState::new(&config("run")).expect("state");
        state.max_output_recovery_count = 4;
        state.terminal_backstop_turn_active = true;
        state.reset_recovery_state();
        assert_eq!(state.max_output_recovery_count, 4);
        assert!(!state.terminal_backstop_turn_active);
        state.reset_recovery_state();
        assert_eq!(state.max_output_recovery_count, 0);
    }

    // --- the public delivery boundary ------------------------------------

    fn event(kind: EventType) -> TurnEvent {
        TurnEvent::new(kind, "run", Map::new())
    }

    #[test]
    fn an_ungated_engine_forwards_every_event_untouched() {
        let mut state = EngineState::new(&config("run")).expect("state");
        for kind in [
            EventType::MessageStart,
            EventType::ContentBlockDelta,
            EventType::MessageStop,
        ] {
            assert_eq!(state.project_public_turn_event(event(kind)).len(), 1);
        }
    }

    fn gated_state() -> EngineState {
        let mut config = config("run");
        config.verification_delivery = Some(VerificationDelivery::Gated);
        EngineState::new(&config).expect("state")
    }

    #[test]
    fn a_gated_tool_only_turn_is_released_in_its_original_order() {
        let mut state = gated_state();
        assert!(
            state
                .project_public_turn_event(event(EventType::MessageStart))
                .is_empty()
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::ToolUseStart))
                .is_empty()
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::ToolResult))
                .is_empty()
        );
        let released = state.project_public_turn_event(event(EventType::MessageStop));
        let kinds: Vec<EventType> = released.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                EventType::MessageStart,
                EventType::ToolUseStart,
                EventType::ToolResult,
                EventType::MessageStop,
            ]
        );
    }

    #[test]
    fn a_gated_reader_turn_is_discarded_whole() {
        let mut state = gated_state();
        assert!(
            state
                .project_public_turn_event(event(EventType::MessageStart))
                .is_empty()
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::ContentBlockStart))
                .is_empty()
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::ToolResult))
                .is_empty()
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::MessageStop))
                .is_empty()
        );
        // Independent state progress still reaches the reader.
        assert_eq!(
            state
                .project_public_turn_event(event(EventType::Heartbeat))
                .len(),
            1
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::CandidateReleased))
                .is_empty()
        );
    }

    #[test]
    fn a_second_start_fails_closed_for_the_unfinished_envelope() {
        let mut state = gated_state();
        assert!(
            state
                .project_public_turn_event(event(EventType::MessageStart))
                .is_empty()
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::ToolResult))
                .is_empty()
        );
        assert!(
            state
                .project_public_turn_event(event(EventType::MessageStart))
                .is_empty()
        );
        let released = state.project_public_turn_event(event(EventType::MessageStop));
        let kinds: Vec<EventType> = released.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![EventType::MessageStart, EventType::MessageStop]);
    }

    // --- snapshot ---------------------------------------------------------

    #[test]
    fn the_snapshot_writes_its_keys_in_declaration_order() {
        let config = config("run");
        let state = EngineState::new(&config).expect("state");
        let snapshot = state.snapshot(&config, &extras());
        let keys: Vec<&str> = snapshot.keys().map(String::as_str).collect();
        assert_eq!(
            &keys[..12],
            &[
                "run_id",
                "tenant_id",
                "session_id",
                "subagent_id",
                "parent_run_id",
                "root_run_id",
                "verification_delivery",
                "model_name",
                "history",
                "state",
                "turn_count",
                "pending_approval_tool_call_id",
            ]
        );
        assert_eq!(
            &keys[keys.len() - 4..],
            &["has_final_answer", "open_intents", "usage_rows", "lanes"]
        );
        // The per-round wire counter is deliberately not persisted.
        assert!(!snapshot.contains_key("wire_round_seq"));
        // An optional field with no value writes null rather than vanishing.
        assert_eq!(snapshot["subagent_id"], Value::Null);
        assert_eq!(snapshot["verification_delivery"], Value::Null);
        // An untouched lifecycle stays out of the snapshot entirely.
        assert!(!snapshot.contains_key("verification"));
    }

    #[test]
    fn the_snapshot_carries_the_history_and_the_phase() {
        let config = config("run");
        let mut state = EngineState::new(&config).expect("state");
        state.history.push(user("hi"));
        state.turn_count = 3;
        state.transition_to(LoopState::Running).expect("running");
        state
            .transition_to(LoopState::Compacting)
            .expect("compacting");
        let mut extras = extras();
        extras.usage.add(100, 20, 0, 0);
        let snapshot = state.snapshot(&config, &extras);
        assert_eq!(snapshot["state"], Value::from("compacting"));
        assert_eq!(snapshot["turn_count"], Value::from(3));
        assert_eq!(snapshot["usage"]["input_tokens"], Value::from(100));
        assert_eq!(snapshot["history"].as_array().expect("history").len(), 1);
    }

    // --- resume -----------------------------------------------------------

    fn as_map(snapshot: IndexMap<String, Value>) -> Map<String, Value> {
        snapshot.into_iter().collect()
    }

    #[test]
    fn a_snapshot_round_trips_through_a_second_engine() {
        let config = config("run");
        let mut source = EngineState::new(&config).expect("state");
        source.history.push(user("hello"));
        source.turn_count = 5;
        source.transition_to(LoopState::Running).expect("running");
        source.finalize_prose_gate_used = true;
        source.pointer_answer_repair_attempts = 2;
        source.pointer_answer_repair_released = true;
        source.record_tool_call("Read", true, 100);
        let mut extras = extras();
        extras.usage.add(42, 7, 0, 0);
        let snapshot = as_map(source.snapshot(&config, &extras));

        let mut target = EngineState::new(&config).expect("state");
        let restored = target
            .resume_from_snapshot(&snapshot, &config, 0.0, 0.0)
            .expect("resume");
        assert_eq!(target.state, LoopState::Running);
        assert_eq!(target.turn_count, 5);
        assert_eq!(target.history.len(), 1);
        assert_eq!(target.history[0].text(), "hello");
        assert_eq!(restored.usage.input_tokens, 42);
        assert_eq!(restored.usage.output_tokens, 7);
        assert!(target.finalize_prose_gate_used);
        assert_eq!(target.pointer_answer_repair_attempts, 2);
        assert!(target.pointer_answer_repair_released);
        assert_eq!(target.tool_call_ledger.len(), 1);
        assert_eq!(target.tool_call_ledger_seq, 1);
    }

    #[test]
    fn a_snapshot_predating_a_field_resumes_with_its_default() {
        let config = config("run");
        let mut source = EngineState::new(&config).expect("state");
        source.finalize_prose_gate_used = true;
        source.pointer_answer_repair_attempts = 4;
        let mut snapshot = as_map(source.snapshot(&config, &extras()));
        snapshot.remove("finalize_prose_gate_used");
        snapshot.remove("pointer_answer_repair_attempts");
        snapshot.remove("pointer_answer_repair_released");

        let mut target = EngineState::new(&config).expect("state");
        target
            .resume_from_snapshot(&snapshot, &config, 0.0, 0.0)
            .expect("resume");
        assert!(!target.finalize_prose_gate_used);
        assert_eq!(target.pointer_answer_repair_attempts, 0);
        assert!(!target.pointer_answer_repair_released);
    }

    #[test]
    fn a_delivery_downgrade_is_refused_before_anything_is_restored() {
        let mut gated = config("run");
        gated.verification_delivery = Some(VerificationDelivery::Gated);
        let source = EngineState::new(&gated).expect("state");
        let snapshot = as_map(source.snapshot(&gated, &extras()));

        let plain = config("run");
        let mut target = EngineState::new(&plain).expect("state");
        target.history.push(user("kept"));
        let refused = target.resume_from_snapshot(&snapshot, &plain, 0.0, 0.0);
        assert!(refused.unwrap_err().contains("verification delivery"));
        assert_eq!(
            target.history.len(),
            1,
            "nothing may be restored on refusal"
        );
    }

    #[test]
    fn a_malformed_deadline_clock_is_refused_before_anything_is_restored() {
        let config = config("run");
        let source = EngineState::new(&config).expect("state");
        let mut snapshot = as_map(source.snapshot(&config, &extras()));
        snapshot.insert("run_started_epoch".into(), Value::Bool(true));
        let mut target = EngineState::new(&config).expect("state");
        target.turn_count = 9;
        let refused = target.resume_from_snapshot(&snapshot, &config, 0.0, 0.0);
        assert!(refused.unwrap_err().contains("run_started_epoch"));
        assert_eq!(target.turn_count, 9);
    }

    #[test]
    fn a_corrupted_circuit_breaker_streak_resumes_as_none() {
        let config = config("run");
        let source = EngineState::new(&config).expect("state");
        let mut snapshot = as_map(source.snapshot(&config, &extras()));
        let mut streak = Map::new();
        streak.insert("tool_name".into(), Value::from("Read"));
        streak.insert("error_class".into(), Value::from("io"));
        // A boolean is an integer in the reference's type system, and must not
        // restore a non-empty streak.
        streak.insert("count".into(), Value::Bool(true));
        snapshot.insert(
            "circuit_breaker_streak".into(),
            Value::Object(streak.clone()),
        );
        let mut target = EngineState::new(&config).expect("state");
        let restored = target
            .resume_from_snapshot(&snapshot, &config, 0.0, 0.0)
            .expect("resume");
        assert!(restored.containers.circuit_breaker_streak.is_none());

        streak.insert("count".into(), Value::from(3));
        snapshot.insert("circuit_breaker_streak".into(), Value::Object(streak));
        let restored = target
            .resume_from_snapshot(&snapshot, &config, 0.0, 0.0)
            .expect("resume");
        let kept = restored.containers.circuit_breaker_streak.expect("streak");
        assert_eq!(kept["count"], Value::from(3));
        assert_eq!(
            kept.keys().cloned().collect::<Vec<String>>(),
            vec!["tool_name", "error_class", "count"]
        );
    }

    #[test]
    fn a_corrupted_container_entry_is_dropped_rather_than_restored() {
        let config = config("run");
        let source = EngineState::new(&config).expect("state");
        let mut snapshot = as_map(source.snapshot(&config, &extras()));
        snapshot.insert(
            "circuit_broken_tools".into(),
            Value::Array(vec![Value::from("Read"), Value::from(7)]),
        );
        snapshot.insert(
            "pending_read_paths".into(),
            Value::Array(vec![Value::from("/a"), Value::from(""), Value::Null]),
        );
        let mut counts = Map::new();
        counts.insert("Read".into(), Value::from(2));
        counts.insert("Grep".into(), Value::Bool(true));
        snapshot.insert("identical_tool_counts".into(), Value::Object(counts));
        let mut target = EngineState::new(&config).expect("state");
        let restored = target
            .resume_from_snapshot(&snapshot, &config, 0.0, 0.0)
            .expect("resume");
        assert_eq!(
            restored.containers.circuit_broken_tools,
            vec!["Read".to_string()]
        );
        assert_eq!(
            restored.containers.pending_read_paths,
            vec!["/a".to_string()]
        );
        assert_eq!(
            restored
                .containers
                .identical_tool_counts
                .keys()
                .cloned()
                .collect::<Vec<String>>(),
            vec!["Read".to_string()]
        );
    }

    #[test]
    fn the_ledger_sequence_falls_back_to_the_restored_length() {
        let config = config("run");
        let mut source = EngineState::new(&config).expect("state");
        source.record_tool_call("Read", true, 100);
        source.record_tool_call("Grep", false, 100);
        let mut snapshot = as_map(source.snapshot(&config, &extras()));
        snapshot.remove("tool_call_ledger_seq");
        let mut target = EngineState::new(&config).expect("state");
        target
            .resume_from_snapshot(&snapshot, &config, 0.0, 0.0)
            .expect("resume");
        assert_eq!(target.tool_call_ledger_seq, 2);
        assert!(!target.tool_call_ledger[1].ok);
    }

    #[test]
    fn a_resume_re_anchors_the_deadline_without_restarting_it() {
        let config = config("run");
        let mut source = EngineState::new(&config).expect("state");
        source.run_started_epoch = 1_000.0;
        let mut extras = extras();
        extras.deadline_elapsed_seconds = 30.0;
        let snapshot = as_map(source.snapshot(&config, &extras));
        let mut target = EngineState::new(&config).expect("state");
        target
            .resume_from_snapshot(&snapshot, &config, 1_010.0, 500.0)
            .expect("resume");
        assert_eq!(target.run_started_epoch, 1_000.0);
        assert_eq!(target.run_started_monotonic, 470.0);
    }

    #[test]
    fn a_verification_snapshot_bound_to_another_run_restores_as_failed() {
        let mut config = config("run");
        config.validate().expect("config");
        let mut state = EngineState::new(&config).expect("state");
        state
            .begin_evidence_collection("ledger-1", &config)
            .expect("ledger");
        let snapshot = as_map(state.snapshot(&config, &extras()));
        assert!(snapshot.contains_key("verification"));

        let other = config_for("other-run");
        let mut target = EngineState::new(&other).expect("state");
        target
            .resume_from_snapshot(&snapshot, &other, 0.0, 0.0)
            .expect("resume");
        assert_eq!(
            target.verification_lifecycle.state,
            VerificationState::Failed
        );
        assert_eq!(
            target.verification_lifecycle.restore_error.as_deref(),
            Some("verification snapshot run binding failed")
        );
        assert!(target.verification_lifecycle.ledger.is_none());
    }

    fn config_for(run_id: &str) -> QueryEngineConfigData {
        config(run_id)
    }

    #[test]
    fn an_evidence_ledger_opens_only_for_a_new_attempt() {
        let config = config("run");
        let mut state = EngineState::new(&config).expect("state");
        assert!(
            state
                .begin_evidence_collection(" padded ", &config)
                .unwrap_err()
                .contains("empty or padded")
        );
        state
            .begin_evidence_collection("ledger-1", &config)
            .expect("ledger");
        assert_eq!(
            state.verification_lifecycle.state,
            VerificationState::Executing
        );
        assert!(
            state
                .begin_evidence_collection("ledger-2", &config)
                .unwrap_err()
                .contains("new execution attempt")
        );
    }

    #[test]
    fn a_lifecycle_bound_to_another_run_is_refused_on_replacement() {
        let config = config("run");
        let mut state = EngineState::new(&config).expect("state");
        let other = config_for("other-run");
        let mut foreign = EngineState::new(&other).expect("state");
        foreign
            .begin_evidence_collection("ledger-1", &other)
            .expect("ledger");
        let refused =
            state.replace_verification_lifecycle(foreign.verification_lifecycle.clone(), &config);
        assert!(refused.unwrap_err().contains("attempt owner"));
    }
}
