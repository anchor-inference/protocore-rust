// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ ea08fcd:
//! `QueryEngine.snapshot()` (`:3164-3530`) and `_live_background_task_ids`
//! (`:3532-3541`).
//!
//! The payload is the reference's flat JSON mapping, key for key and in the
//! same order: [`SNAPSHOT_SCHEMA_KEY`] first, `last_heartbeat_ms` at the top
//! level, `verification` only when the lifecycle is not the default one.
//!
//! Every field is read from where the native engine keeps it: the config,
//! the [`EngineState`](super::EngineState) (including what a model round
//! leaves behind: the step settings, the skill catalogue, the tool deferral,
//! the stall clock, the request overhead, the prompt anchor and the
//! calibration), the run state, the stop flag, the engine's clock and — on
//! the drive's [`CallCx`] — the background pool and the provider chain. A
//! field the native engine does not keep yet is answered with its
//! constructor value only where no native code path can have changed it:
//! every writer of it in the reference sits behind a step the native turn
//! refuses with [`TurnError::Unbuilt`]. Where that does not hold the
//! snapshot refuses loudly instead ([`SnapshotGap`]):
//!
//! * with a background pool or a provider chain and no drive context
//!   ([`snapshot`] called outside a drive; the turn passes its `CallCx`);
//! * with a private attribute of the snapshot set by the host on the
//!   instance (`EngineHost::has_attr`).

use std::sync::Arc;

use serde_json::{Map, Value};

use super::{QueryEngine, SnapshotSource, TurnError};
use crate::contracts::background::is_terminal_status;
use crate::contracts::interrupt::serialise_interrupts;
use crate::contracts::run_state::RunScopedState;
use crate::contracts::snapshot::{
    PENDING_INTERRUPTS_SNAPSHOT_KEY, RUN_SCOPED_STATE_SNAPSHOT_KEY, SNAPSHOT_SCHEMA_KEY,
    SNAPSHOT_SCHEMA_VERSION,
};
use crate::contracts::types::ContractModel;
use crate::contracts::types::Message;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::ports::snapshot::{HistoryDump, SNAPSHOT_HISTORY_KEY, SharedSnapshot};
use crate::runtime::deadline_clock::consumed_deadline_seconds;
use crate::runtime::live_control::{LiveQueues, QueueRefusal};
use crate::runtime::request_budget::hex_digest;
use crate::runtime::run_work_budget::RcAllowances;
use sha2::{Digest, Sha256};

/// The private attributes `snapshot()` reads that only the host can have
/// put on the instance while the native engine does not keep them
/// (`engine.<name> = …` on the pin's engine). One set by the host is a value
/// the native snapshot cannot see.
pub const HOST_SNAPSHOT_ATTRS: &[&str] = &[
    "last_observed_prompt_tokens",
    "_request_overhead_tokens_raw",
    "_prompt_anchor",
    "_token_estimate_calibration_model",
    "compaction_state",
    "last_heartbeat_ms",
    "_pre_terminal_self_verify_used",
    "_self_verify_extra_turns_used",
    "_pre_dispatch_terminal_verify_used",
    "_terminal_candidate",
    "_terminal_candidate_reveto_used",
    "_finalize_prose_gate_used",
    "_pointer_answer_repair_attempts",
    "_pointer_answer_repair_released",
    "_circuit_broken_tools",
    "_circuit_breaker_trip_caps",
    "_refused_tool_call_ids",
    "_circuit_breaker_notified_tools",
    "_circuit_breaker_streak",
    "_tool_precondition_index",
    "_tool_precondition_calls",
    "_tool_precondition_attempts",
    "_tool_precondition_last_error",
    "_turns_since_last_byte_adding_mutation",
    "_pinned_tool_result_ids",
    "_trimmed_tool_result_ids",
    "_identical_tool_counts",
    "_loop_guard_nudge_count",
    "_live_thinking_enabled",
    "_live_reasoning_effort",
    "_classified_reasoning_effort",
    "_reasoning_effort_classified",
    "_reasoning_length_cut_count",
    "_reasoning_recovery_thinking_enabled",
    "_reasoning_recovery_effort",
    "_run_settled_emitted",
    "_tool_call_ledger",
    "_tool_call_ledger_seq",
    "_tool_call_ledger_truncated",
    "_run_cause",
    "compact_checkpoint",
    "active_rule_paths",
    "discovered_rules",
    "session_grants",
    "profile_audit",
    "spans",
    "_tool_deferral",
    "_restored_deferred_groups",
    "_tool_group_rules_given",
    "_tool_rules_mark",
    "_last_request_manifest",
    "_last_step_settings",
    "_verification_lifecycle",
    "open_intents",
    "usage_rows",
    "lanes",
];

/// Why a native snapshot cannot be taken honestly yet.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SnapshotGap {
    /// `_live_background_task_ids` with a pool: a port call without a drive
    /// context.
    BackgroundPool,
    /// `provider_chain.current_model_name()`: the same.
    ProviderChain,
    /// A private attribute the snapshot reads, set by the host.
    HostAttribute(&'static str),
    /// A tree allowance of `run_state` the host holds as an object the
    /// crate cannot read (`RunScopedData::foreign_allowance`).
    ForeignAllowance(&'static str),
}

impl SnapshotGap {
    fn into_error(self) -> TurnError {
        match self {
            SnapshotGap::BackgroundPool => TurnError::unbuilt(
                "resume",
                "engine.snapshot() background_task_ids with a background pool (no drive context for pool.list)",
            ),
            SnapshotGap::ProviderChain => TurnError::unbuilt(
                "resume",
                "engine.snapshot() provider_chain_model_name with a provider chain (no drive context for current_model_name)",
            ),
            SnapshotGap::HostAttribute(name) => TurnError::unbuilt(
                "resume",
                format!("engine.snapshot() with {name} set on the instance by the host"),
            ),
            SnapshotGap::ForeignAllowance(name) => TurnError::unbuilt(
                "resume",
                format!(
                    "engine.snapshot() with run_state.{name} an object of the host's own type \
                     (only the native one is read)"
                ),
            ),
        }
    }
}

/// The native `engine.snapshot()`, plugged into the engine as its
/// [`SnapshotSource`] (`EngineSeams::snapshot`). One per engine: it keeps
/// the serialised history of the last snapshot ([`HistoryJsonCache`]), so a
/// repeated snapshot serialises only the messages that changed.
#[derive(Default)]
pub struct EngineSnapshot {
    history: Arc<HistoryJsonCache>,
}

impl EngineSnapshot {
    /// A snapshot source with an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// The source as the engine's seam takes it.
    pub fn shared() -> Arc<dyn SnapshotSource> {
        Arc::new(Self::new())
    }
}

impl std::fmt::Debug for EngineSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineSnapshot").finish_non_exhaustive()
    }
}

impl SnapshotSource for EngineSnapshot {
    fn snapshot(&self, engine: &QueryEngine) -> Result<Value, TurnError> {
        build(engine, Reads::None, History::Cached(&self.history))
            .map(|(payload, _)| Value::Object(payload))
    }

    fn snapshot_with(&self, cx: &CallCx, engine: &QueryEngine) -> Result<Value, TurnError> {
        build(engine, Reads::Cx(cx), History::Cached(&self.history))
            .map(|(payload, _)| Value::Object(payload))
    }

    fn snapshot_host_reads(
        &self,
        engine: &QueryEngine,
        reads: &HostReads,
    ) -> Result<Value, TurnError> {
        build(engine, Reads::Host(reads), History::Cached(&self.history))
            .map(|(payload, _)| Value::Object(payload))
    }

    fn snapshot_outside_a_drive(
        &self,
        engine: &QueryEngine,
        reads: Option<&HostReads>,
    ) -> Result<SharedSnapshot, TurnError> {
        let reads = match reads {
            Some(reads) => Reads::Host(reads),
            None => Reads::None,
        };
        let (payload, history) = build(engine, reads, History::Deferred)?;
        let dump: Arc<dyn HistoryDump> = self.history.clone();
        Ok(SharedSnapshot::deferred(payload, history, dump))
    }

    /// The payload with its history held shared: every other field is
    /// built now, the history is dumped (through the same cache) when the
    /// payload is read.
    fn snapshot_shared(
        &self,
        cx: &CallCx,
        engine: &QueryEngine,
    ) -> Result<SharedSnapshot, TurnError> {
        let (payload, history) = build(engine, Reads::Cx(cx), History::Deferred)?;
        let dump: Arc<dyn HistoryDump> = self.history.clone();
        Ok(SharedSnapshot::deferred(payload, history, dump))
    }
}

/// `[m.model_dump(mode="json") for m in self.history]`, kept between
/// snapshots: each message of the last snapshot with its dump. A message is
/// the same message while it is the same `Arc` — the cache holds that `Arc`,
/// so the allocation is never reused for another message and a message
/// cannot be changed in place behind it (`Arc::make_mut` copies a shared
/// message, `Arc::get_mut` refuses one). The longest common prefix (by
/// pointer) is reused; everything after it is dumped again.
pub struct HistoryJsonCache {
    entries: LevelLock<Vec<(Arc<Message>, Value)>>,
}

impl Default for HistoryJsonCache {
    fn default() -> Self {
        Self {
            entries: LevelLock::new(Level::Cell, Vec::new()),
        }
    }
}

impl HistoryDump for HistoryJsonCache {
    fn dump(&self, history: &HistorySnapshot) -> Vec<Value> {
        HistoryJsonCache::dump(self, history)
    }
}

/// How `build` writes the history.
#[derive(Clone, Copy)]
enum History<'a> {
    /// Every message dumped now.
    Plain,
    /// Through the cache of the last snapshot.
    Cached(&'a HistoryJsonCache),
    /// A `null` placeholder; the caller dumps the history it is handed.
    Deferred,
}

impl HistoryJsonCache {
    /// The dump of every message of `history`, in order.
    pub fn dump(&self, history: &HistorySnapshot) -> Vec<Value> {
        self.entries.with(|entries| {
            let len = history.len();
            let mut keep = 0;
            while keep < len.min(entries.len()) {
                match history.get_shared(keep) {
                    Some(m) if Arc::ptr_eq(m, &entries[keep].0) => keep += 1,
                    _ => break,
                }
            }
            entries.truncate(keep);
            for i in keep..len {
                if let Some(m) = history.get_shared(i) {
                    entries.push((m.clone(), m.to_json()));
                }
            }
            entries.iter().map(|(_, v)| v.clone()).collect()
        })
    }
}

/// What the snapshot reads off the host's own objects when it is taken
/// outside a drive (`engine.snapshot()` from Python, on the loop's thread):
/// the pool's unfinished commands of the session and the chain's rung, read
/// by the caller as the reference reads them (`query_engine.py:3399`,
/// `:3407-3411`, `_live_background_task_ids` at `:3532`).
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct HostReads {
    /// `_live_background_task_ids()`: sorted, unfinished only.
    pub background_task_ids: Vec<String>,
    /// `provider_chain.current_model_name()`, `None` without a chain.
    pub provider_chain_model_name: Option<String>,
}

/// Where the snapshot's port reads come from.
#[derive(Clone, Copy)]
enum Reads<'a> {
    /// No drive and nothing read: a pool or a chain is refused.
    None,
    /// The drive's witness: read through the ports.
    Cx(&'a CallCx),
    /// Read by the caller off the host's objects.
    Host(&'a HostReads),
}

impl<'a> Reads<'a> {
    fn cx(self) -> Option<&'a CallCx> {
        match self {
            Reads::Cx(cx) => Some(cx),
            _ => None,
        }
    }
}

/// What makes the snapshot refuse, checked before anything is built;
/// `with_cx` says whether the ports can be read.
pub fn snapshot_gap(engine: &QueryEngine, with_cx: bool) -> Option<SnapshotGap> {
    let ports = engine.ports();
    if !with_cx && ports.background_pool.is_some() {
        return Some(SnapshotGap::BackgroundPool);
    }
    if !with_cx && ports.provider_chain.is_some() {
        return Some(SnapshotGap::ProviderChain);
    }
    if let Some(host) = engine.host()
        && let Some(name) = HOST_SNAPSHOT_ATTRS.iter().find(|name| host.has_attr(name))
    {
        return Some(SnapshotGap::HostAttribute(name));
    }
    if let Some(name) = engine.run_state().with(|d| d.foreign_allowance) {
        return Some(SnapshotGap::ForeignAllowance(name));
    }
    None
}

/// [`snapshot`] on a drive: the background pool and the provider chain are
/// read through `cx`.
pub fn snapshot_with(cx: &CallCx, engine: &QueryEngine) -> Result<Map<String, Value>, TurnError> {
    build(engine, Reads::Cx(cx), History::Plain).map(|(payload, _)| payload)
}

/// `QueryEngine.snapshot()` (`query_engine.py:3164`): the flat payload, or
/// the loud refusal of a field the native engine cannot answer honestly.
pub fn snapshot(engine: &QueryEngine) -> Result<Map<String, Value>, TurnError> {
    build(engine, Reads::None, History::Plain).map(|(payload, _)| payload)
}

/// [`snapshot`] outside a drive with the pool and the chain read by the
/// caller off the host's objects.
pub fn snapshot_with_host_reads(
    engine: &QueryEngine,
    reads: &HostReads,
) -> Result<Map<String, Value>, TurnError> {
    build(engine, Reads::Host(reads), History::Plain).map(|(payload, _)| payload)
}

fn build(
    engine: &QueryEngine,
    reads: Reads<'_>,
    mode: History<'_>,
) -> Result<(Map<String, Value>, HistorySnapshot), TurnError> {
    let cx = reads.cx();
    // `self.run_state` is the host's object: what the host put on it since
    // (a ledger, a tree budget) is read in first. Without a drive the
    // caller (the host's `snapshot()`) has read it in already.
    if let Some(cx) = cx {
        engine.run_state().pull_from_host(cx)?;
    }
    if let Some(gap) = snapshot_gap(engine, !matches!(reads, Reads::None)) {
        return Err(gap.into_error());
    }
    let (background_task_ids, chain_model) = match reads {
        Reads::Cx(cx) => (
            live_background_task_ids(engine, cx)?,
            chain_model_name(engine, cx)?,
        ),
        Reads::Host(host) => (
            host.background_task_ids.clone(),
            host.provider_chain_model_name.clone(),
        ),
        Reads::None => (Vec::new(), None),
    };
    let config = engine.config();
    let rc = config.rc.clone();
    // `self.run_state.ensure_run_work_ledger(self.config.rc)`: resolved
    // before the payload is built.
    let run_state = engine.run_state();
    let allowances = RcAllowances::new(
        Some(rc.max_subagent_runs_per_tree),
        Some(rc.max_total_tokens_per_tree),
    );
    run_state.with(|data| {
        data.ensure_run_work_ledger(&allowances);
    });
    // `ensure_run_work_ledger` puts what it minted on the host's object.
    if let Some(cx) = cx {
        run_state.push_to_host(cx)?;
    }
    let now_monotonic = engine.clock().monotonic();
    // What may reach the host comes first, on the caller's own stack: the
    // look at the messages the host may have changed in place (before the
    // lock) and the run state's recovery budget, which may live on a host
    // object.
    let fresh = engine.fresh();
    let run_scoped = run_scoped_snapshot(&run_state, cx)?;
    // The rest copies the engine's state into the payload: clones, dumps and
    // drops of values whose depth a model or a snapshot chose, run with the
    // stack the crate's walks are measured against - on a heap segment when
    // the caller's thread (a host thread started with a small
    // `threading.stack_size()`) has less.
    crate::exec::stack::deep(|| {
        assemble(
            engine,
            Gathered {
                config,
                rc,
                mode,
                now_monotonic,
                fresh,
                run_scoped,
                background_task_ids,
                chain_model,
            },
        )
    })
}

/// What [`build`] read before the payload is assembled.
struct Gathered<'a> {
    config: Arc<super::QueryEngineConfig>,
    rc: crate::contracts::runtime_constants::SharedLoopConstants,
    mode: History<'a>,
    now_monotonic: f64,
    fresh: super::state::HistoryFresh,
    run_scoped: Map<String, Value>,
    background_task_ids: Vec<String>,
    chain_model: Option<String>,
}

/// The payload of [`build`] out of what it read; calls nothing of the host.
fn assemble(
    engine: &QueryEngine,
    gathered: Gathered<'_>,
) -> Result<(Map<String, Value>, HistorySnapshot), TurnError> {
    let Gathered {
        config,
        rc,
        mode,
        now_monotonic,
        fresh,
        run_scoped,
        background_task_ids,
        chain_model,
    } = gathered;
    // What the wind-down, the declared-file read-back and the long-file
    // convergence keep in their engine slots, as their snapshot keys.
    let mut slot_fields: std::collections::HashMap<&'static str, Value> = {
        let slots = engine.slots();
        let mut fields =
            slots.with_unwitnessed(|s: &mut crate::runtime::soft_stop::SoftStopState| {
                s.snapshot_fields()
            });
        fields.extend(slots.with_unwitnessed(
            |s: &mut crate::runtime::pending_reads::PendingReadsState| s.snapshot_fields(),
        ));
        fields.extend(slots.with_unwitnessed(
            |s: &mut crate::runtime::longfile_convergence::LongfileState| s.snapshot_fields(),
        ));
        fields.extend(slots.with_unwitnessed(
            |s: &mut crate::runtime::run_tool_preconditions::RunPreconditionState| {
                s.snapshot_fields()
            },
        ));
        // The breaker's latch and pre-trip streak (`:3288-3294`).
        fields.extend(slots.with_unwitnessed(
            |s: &mut crate::runtime::query::dispatch::RoundState| s.snapshot_fields(),
        ));
        // `_pre_terminal_self_verify_used` / `_self_verify_extra_turns_used`
        // (`:3262-3263`).
        fields.extend(slots.with_unwitnessed(
            |s: &mut crate::runtime::query::terminal::SelfVerifyState| {
                [
                    ("pre_terminal_self_verify_used", Value::Bool(s.used)),
                    (
                        "self_verify_extra_turns_used",
                        Value::from(s.extra_turns_used),
                    ),
                    (
                        "pre_dispatch_terminal_verify_used",
                        Value::Bool(s.pre_dispatch_used),
                    ),
                    (
                        "terminal_candidate",
                        s.candidate.clone().map_or(Value::Null, Value::Object),
                    ),
                    (
                        "terminal_candidate_reveto_used",
                        Value::Bool(s.candidate_reveto_used),
                    ),
                ]
            },
        ));
        fields.into_iter().collect()
    };
    // Each field is put once: taken out, not copied.
    let mut slot_field = |key: &str| slot_fields.remove(key).unwrap_or(Value::Null);
    // The fields and the history are one read.
    let (state_fields, history) = engine.with_state_host(|s| {
        (
            StateFields {
                state: s.state.as_str(),
                turn_count: s.turn_count,
                pending_interrupts: serialise_interrupts(&s.pending_interrupts),
                usage: s.total_usage.to_dict(),
                terminal_only_active: s.terminal_only_active,
                terminal_call_forced: s.per_turn.terminal_call_forced,
                terminal_call_forced_attempts: s.per_turn.terminal_call_forced_attempts,
                terminal_call_forced_mode: s.per_turn.terminal_call_forced_mode.clone(),
                run_started_epoch: s.run_started_epoch,
                run_started_monotonic: s.run_started_monotonic,
                live_model_name: s.live_model_name.clone(),
                last_observed_prompt_tokens: s.last_observed_prompt_tokens,
                request_overhead_tokens_raw: s.request_overhead_tokens_raw,
                prompt_anchor: s.prompt_anchor.as_ref().and_then(|anchor| {
                    prompt_anchor_record(
                        anchor,
                        s.history.read(&fresh),
                        &effective_model_name(s, &config),
                    )
                }),
                calibration_model: s.token_estimate_calibration_model.clone(),
                turns_since_last_byte_adding_mutation: s.turns_since_last_byte_adding_mutation,
                deferred_tool_groups: match (
                    &s.deferral.tool_deferral,
                    &s.deferral.restored_deferred_groups,
                ) {
                    (Some(decision), _) => Some(decision.deferred_groups.clone()),
                    (None, Some(groups)) => Some(groups.clone()),
                    (None, None) => None,
                },
                tool_rules_mark: s.deferral.tool_rules_mark.clone(),
                // `sorted(self._tool_group_rules_given)` (`:3485`).
                tool_group_rules_given: s.deferral.tool_group_rules_given.iter().cloned().collect(),
                compaction: compaction_state(&s.compaction_state),
                compact_checkpoint: s
                    .compact_checkpoint
                    .as_ref()
                    .map(|checkpoint| checkpoint.get().to_dict()),
                skill_catalog_block_sha256: s
                    .skill_catalog_block
                    .as_ref()
                    .map(|block| hex_digest(&Sha256::digest(block.as_bytes()))),
                last_step_settings: s
                    .last_step_settings
                    .as_ref()
                    .map(|settings| serde_json::to_value(settings).map_err(|e| e.to_string())),
                // `if self._verification_lifecycle != VerificationLifecycle():
                // snapshot["verification"] = ....snapshot()` (`:3519`).
                verification: (s.verification_lifecycle
                    != crate::contracts::evidence::VerificationLifecycle::default())
                .then(|| s.verification_lifecycle.snapshot()),
                reasoning_length_cut_count: s.reasoning_length_cut_count,
                run_cause: s
                    .run_cause
                    .as_ref()
                    .map(|cause| serde_json::to_value(cause).map_err(|e| e.to_string())),
                provider_chain_advances: s.provider_chain_advances,
                run_delegated: s.run_delegated,
                last_heartbeat_ms: s.last_heartbeat_ms,
                open_intents: s.open_intents.clone(),
                active_rule_paths: s.active_rule_paths.clone(),
                discovered_rules: s
                    .discovered_rules
                    .iter()
                    .map(|rule| {
                        let mut row = Map::new();
                        row.insert("path".into(), Value::from(rule.path.clone()));
                        row.insert("body".into(), Value::from(rule.body.clone()));
                        row.insert("origin".into(), Value::from(rule.origin.clone()));
                        Value::Object(row)
                    })
                    .collect(),
                session_grants: s
                    .session_grants
                    .iter()
                    .map(crate::runtime::permission_widen::SessionGrant::to_row)
                    .collect(),
                profile_audit: s.profile_audit.iter().cloned().map(Value::Object).collect(),
                spans: s
                    .spans
                    .iter()
                    .map(|span| Value::Object(span.to_dict()))
                    .collect(),
                usage_rows: s
                    .usage_rows
                    .iter()
                    .map(|row| Value::Object(row.to_dict()))
                    .collect(),
                lanes: s
                    .lanes
                    .iter()
                    .map(|lane| Value::Object(lane.to_dict()))
                    .collect(),
                pinned_tool_result_ids: sorted_unique(s.pinned_tool_result_ids.iter().cloned()),
                trimmed_tool_result_ids: sorted_unique(s.trimmed_tool_result_ids.iter().cloned()),
                steer_queue: LiveQueues::snapshot_list(&s.live_queues.steer),
                follow_up_queue: LiveQueues::snapshot_list(&s.live_queues.follow_up),
                live_reasoning_effort: s.live_reasoning_effort.clone(),
                live_thinking_enabled: s.live_thinking_enabled,
                classified_reasoning_effort: s.classified_reasoning_effort.clone(),
                reasoning_effort_classified: s.reasoning_effort_classified,
                run_settled_emitted: s.run_settled_emitted,
                // `[dict(entry) for entry in self._tool_call_ledger]` (`:3362`).
                tool_call_ledger: s
                    .tool_call_ledger
                    .iter()
                    .cloned()
                    .map(Value::Object)
                    .collect(),
                tool_call_ledger_seq: s.tool_call_ledger_seq,
                tool_call_ledger_truncated: s.tool_call_ledger_truncated,
                circuit_broken_tools: s.circuit_broken_tools.iter().cloned().collect(),
                circuit_breaker_trip_caps: s.circuit_breaker_trip_caps.clone(),
                refused_tool_call_ids: s.refused_tool_call_ids.iter().cloned().collect(),
                finalize_prose_gate_used: s.finalize_prose_gate_used,
                pointer_answer_repair_attempts: s.pointer_answer_repair_attempts,
                pointer_answer_repair_released: s.pointer_answer_repair_released,
                identical_tool_counts: s.identical_tool_counts.clone(),
                loop_guard_nudge_count: s.loop_guard_nudge_count,
            },
            s.history.read(&fresh).clone(),
        )
    });

    let mut out = Map::with_capacity(PAYLOAD_KEYS);
    let mut put = |key: &str, value: Value| {
        out.insert(key.to_owned(), value);
    };
    let opt_str = |value: &Option<String>| value.clone().map_or(Value::Null, Value::String);

    put(SNAPSHOT_SCHEMA_KEY, Value::from(SNAPSHOT_SCHEMA_VERSION));
    put("run_id", Value::from(config.run_id.clone()));
    put("tenant_id", Value::from(config.tenant_id.clone()));
    put("session_id", Value::from(config.session_id.clone()));
    put("subagent_id", opt_str(&config.subagent_id));
    put("parent_run_id", opt_str(&config.parent_run_id));
    put("root_run_id", Value::from(config.root_run_id.clone()));
    put(
        "verification_delivery",
        config
            .verification_delivery
            .map_or(Value::Null, |d| Value::from(d.as_str())),
    );
    put("model_name", Value::from(config.model_name.clone()));
    put(
        SNAPSHOT_HISTORY_KEY,
        match mode {
            History::Plain => Value::Array(history.iter().map(ContractModel::to_json).collect()),
            History::Cached(cache) => Value::Array(cache.dump(&history)),
            History::Deferred => Value::Null,
        },
    );
    put("state", Value::from(state_fields.state));
    put("turn_count", Value::from(state_fields.turn_count));
    put(
        PENDING_INTERRUPTS_SNAPSHOT_KEY,
        Value::Array(state_fields.pending_interrupts),
    );
    put("usage", Value::Object(state_fields.usage));
    put(
        "last_observed_prompt_tokens",
        Value::from(state_fields.last_observed_prompt_tokens),
    );
    put(
        "request_overhead_tokens_raw",
        Value::from(state_fields.request_overhead_tokens_raw),
    );
    put(
        "prompt_anchor",
        state_fields
            .prompt_anchor
            .map_or(Value::Null, Value::Object),
    );
    put(
        "token_estimate_calibration",
        Value::from(rc.token_estimate_calibration),
    );
    put(
        "token_estimate_calibration_model",
        Value::from(state_fields.calibration_model),
    );
    put("compaction", state_fields.compaction);
    put(
        "last_heartbeat_ms",
        Value::from(state_fields.last_heartbeat_ms),
    );
    put(
        "terminal_only_active",
        Value::Bool(state_fields.terminal_only_active),
    );
    put(
        "terminal_call_forced",
        Value::Bool(state_fields.terminal_call_forced),
    );
    put(
        "terminal_call_forced_attempts",
        Value::from(state_fields.terminal_call_forced_attempts),
    );
    put(
        "terminal_call_forced_mode",
        opt_str(&state_fields.terminal_call_forced_mode),
    );
    put("run_delegated", Value::Bool(state_fields.run_delegated));
    put(
        "run_started_epoch",
        Value::from(state_fields.run_started_epoch),
    );
    put(
        "run_deadline_elapsed_seconds",
        Value::from(consumed_deadline_seconds(
            state_fields.run_started_monotonic,
            now_monotonic,
        )),
    );
    put(
        "pre_terminal_self_verify_used",
        slot_field("pre_terminal_self_verify_used"),
    );
    put(
        "self_verify_extra_turns_used",
        slot_field("self_verify_extra_turns_used"),
    );
    put(
        "pre_dispatch_terminal_verify_used",
        slot_field("pre_dispatch_terminal_verify_used"),
    );
    put("terminal_candidate", slot_field("terminal_candidate"));
    put(
        "terminal_candidate_reveto_used",
        slot_field("terminal_candidate_reveto_used"),
    );
    // `:3277-3282`.
    put(
        "finalize_prose_gate_used",
        Value::Bool(state_fields.finalize_prose_gate_used),
    );
    put(
        "pointer_answer_repair_attempts",
        Value::from(state_fields.pointer_answer_repair_attempts),
    );
    put(
        "pointer_answer_repair_released",
        Value::Bool(state_fields.pointer_answer_repair_released),
    );
    // `sorted(self._circuit_broken_tools)` (`:3287`).
    put(
        "circuit_broken_tools",
        Value::Array(
            state_fields
                .circuit_broken_tools
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    // `dict(sorted(self._circuit_breaker_trip_caps.items()))`.
    put(
        "circuit_breaker_trip_caps",
        Value::Object(
            state_fields
                .circuit_breaker_trip_caps
                .into_iter()
                .map(|(name, cap)| (name, Value::from(cap)))
                .collect(),
        ),
    );
    // `sorted(self._refused_tool_call_ids)`.
    put(
        "refused_tool_call_ids",
        Value::Array(
            state_fields
                .refused_tool_call_ids
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    put(
        "circuit_breaker_notified_tools",
        slot_field("circuit_breaker_notified_tools"),
    );
    put(
        "circuit_breaker_streak",
        slot_field("circuit_breaker_streak"),
    );
    put(
        "tool_precondition_index",
        slot_field("tool_precondition_index"),
    );
    put(
        "tool_precondition_calls",
        slot_field("tool_precondition_calls"),
    );
    put(
        "tool_precondition_attempts",
        slot_field("tool_precondition_attempts"),
    );
    put(
        "tool_precondition_last_error",
        slot_field("tool_precondition_last_error"),
    );
    put("pending_read_paths", slot_field("pending_read_paths"));
    put(
        "pending_reads_satisfied",
        slot_field("pending_reads_satisfied"),
    );
    put(
        "pending_reads_abandoned",
        slot_field("pending_reads_abandoned"),
    );
    put(
        "pending_reads_forced_attempts",
        slot_field("pending_reads_forced_attempts"),
    );
    put(
        "turns_since_last_byte_adding_mutation",
        Value::from(state_fields.turns_since_last_byte_adding_mutation),
    );
    put(
        "longfile_forced_appends",
        slot_field("longfile_forced_appends"),
    );
    put(
        "longfile_forced_finalizes",
        slot_field("longfile_forced_finalizes"),
    );
    put("longfile_active_path", slot_field("longfile_active_path"));
    put(
        "longfile_active_file_bytes",
        slot_field("longfile_active_file_bytes"),
    );
    put(
        "longfile_active_file_lines",
        slot_field("longfile_active_file_lines"),
    );
    put(
        "longfile_mutation_deltas",
        slot_field("longfile_mutation_deltas"),
    );
    put(
        "longfile_last_mutation_truncated",
        slot_field("longfile_last_mutation_truncated"),
    );
    put("longfile_finalized", slot_field("longfile_finalized"));
    put(
        "longfile_truncated_paths",
        slot_field("longfile_truncated_paths"),
    );
    put(
        "longfile_appends_per_path",
        slot_field("longfile_appends_per_path"),
    );
    put("longfile_salvage_seq", slot_field("longfile_salvage_seq"));
    put(
        "longfile_voluntary_seal_used",
        slot_field("longfile_voluntary_seal_used"),
    );
    // `sorted(self._pinned_tool_result_ids)`, `sorted(self._trimmed_tool_result_ids)`
    // (`:3341-3342`).
    put(
        "pinned_tool_result_ids",
        Value::Array(
            state_fields
                .pinned_tool_result_ids
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    put(
        "trimmed_tool_result_ids",
        Value::Array(
            state_fields
                .trimmed_tool_result_ids
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    // `dict(self._identical_tool_counts)` and `_loop_guard_nudge_count`
    // (`:3343-3344`).
    put(
        "identical_tool_counts",
        Value::Object(
            state_fields
                .identical_tool_counts
                .iter()
                .map(|(fingerprint, count)| (fingerprint.clone(), Value::from(*count)))
                .collect(),
        ),
    );
    put(
        "loop_guard_nudge_count",
        Value::from(state_fields.loop_guard_nudge_count),
    );
    // `list(self._steer_queue)` / `list(self._follow_up_queue)` (`:3345-3346`).
    let queue_error = |refusal: QueueRefusal| TurnError::Internal(refusal.0.to_string());
    put(
        "steer_queue",
        Value::Array(state_fields.steer_queue.map_err(queue_error)?),
    );
    put(
        "follow_up_queue",
        Value::Array(state_fields.follow_up_queue.map_err(queue_error)?),
    );
    put("live_model_name", opt_str(&state_fields.live_model_name));
    put(
        "live_thinking_enabled",
        state_fields
            .live_thinking_enabled
            .map_or(Value::Null, Value::Bool),
    );
    put(
        "live_reasoning_effort",
        opt_str(&state_fields.live_reasoning_effort),
    );
    put(
        "classified_reasoning_effort",
        opt_str(&state_fields.classified_reasoning_effort),
    );
    put(
        "reasoning_effort_classified",
        Value::Bool(state_fields.reasoning_effort_classified),
    );
    put(
        "reasoning_length_cut_count",
        Value::from(state_fields.reasoning_length_cut_count),
    );
    let recovery = crate::runtime::query::recovery::reasoning_recovery(engine);
    put(
        "reasoning_recovery_thinking_enabled",
        recovery.thinking_enabled.map_or(Value::Null, Value::Bool),
    );
    put(
        "reasoning_recovery_effort",
        recovery.effort.map_or(Value::Null, Value::from),
    );
    put(
        "run_settled_emitted",
        Value::Bool(state_fields.run_settled_emitted),
    );
    put(
        "tool_call_ledger",
        Value::Array(state_fields.tool_call_ledger),
    );
    put(
        "tool_call_ledger_seq",
        Value::from(state_fields.tool_call_ledger_seq),
    );
    put(
        "tool_call_ledger_truncated",
        Value::Bool(state_fields.tool_call_ledger_truncated),
    );
    // `self._message_calls_admitted`, `self._message_calls_carried`
    // (`query_engine.py:3442-3445`): the message in flight's admitted calls
    // and whether the next message inherits them.
    put(
        "message_calls_admitted",
        slot_field("message_calls_admitted"),
    );
    put("message_calls_carried", slot_field("message_calls_carried"));
    // `self._soft_stop_cause`, `self._soft_stop_stage` (`:3368-3369`).
    put("soft_stop_cause", slot_field("soft_stop_cause"));
    put("soft_stop_stage", slot_field("soft_stop_stage"));
    // `self._run_cause.model_dump(mode="json")` (`query_engine.py:3372`).
    put(
        "run_cause",
        match state_fields.run_cause {
            None => Value::Null,
            Some(cause) => cause.map_err(|e| TurnError::Internal(format!("run_cause: {e}")))?,
        },
    );
    put("has_final_answer", Value::Bool(engine.has_final_answer()));
    put("stop_requested", Value::Bool(engine.stop_requested()));
    put(
        "background_task_ids",
        Value::Array(background_task_ids.into_iter().map(Value::String).collect()),
    );
    put(
        "provider_chain_advances",
        Value::from(state_fields.provider_chain_advances),
    );
    put(
        "provider_chain_model_name",
        chain_model.map_or(Value::Null, Value::String),
    );
    put(RUN_SCOPED_STATE_SNAPSHOT_KEY, Value::Object(run_scoped));
    put(
        "compact_checkpoint",
        state_fields
            .compact_checkpoint
            .map_or(Value::Null, Value::Object),
    );
    // `:3447-3464`: the rule files, the session's grants, the profile audit
    // and the spans, each as the row its record writes.
    put(
        "active_rule_paths",
        Value::Array(
            state_fields
                .active_rule_paths
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    put(
        "discovered_rules",
        Value::Array(state_fields.discovered_rules),
    );
    put("session_grants", Value::Array(state_fields.session_grants));
    put("profile_audit", Value::Array(state_fields.profile_audit));
    put("spans", Value::Array(state_fields.spans));
    // A config with discovered tools is refused above.
    // `self.context_manager.discovered_tool_state()` (`:3470`): a row per
    // tool in discovery order, `group` only for a tool loaded with its group.
    put(
        "discovered_tools",
        Value::Array(
            engine
                .context_manager()
                .discovered_tool_state()
                .into_iter()
                .map(|row| {
                    let mut out = Map::new();
                    out.insert("name".into(), Value::from(row.name));
                    out.insert("last_used".into(), Value::from(row.last_used));
                    out.insert("called".into(), Value::Bool(row.called));
                    if let Some(group) = row.group {
                        out.insert("group".into(), Value::from(group));
                    }
                    Value::Object(out)
                })
                .collect(),
        ),
    );
    put(
        "deferred_tool_groups",
        state_fields
            .deferred_tool_groups
            .map_or(Value::Null, |groups| {
                Value::Array(groups.into_iter().map(Value::String).collect())
            }),
    );
    put(
        "tool_group_rules_given",
        Value::Array(
            state_fields
                .tool_group_rules_given
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    put(
        "tool_group_rules_mark",
        Value::from(state_fields.tool_rules_mark),
    );
    put(
        "skill_catalog_block_sha256",
        state_fields
            .skill_catalog_block_sha256
            .map_or(Value::Null, Value::String),
    );
    // `dict(self._last_request_manifest)` (`:3507`).
    put(
        "last_request_manifest",
        engine
            .with_state_host(|s| s.last_request_manifest.clone())
            .map_or(Value::Null, Value::Object),
    );
    put(
        "last_step_settings",
        match state_fields.last_step_settings {
            None => Value::Null,
            Some(Ok(value)) => value,
            Some(Err(error)) => return Err(TurnError::Internal(error)),
        },
    );
    // `verification` only when the lifecycle is not the default one.
    if let Some(verification) = state_fields.verification {
        put("verification", Value::Object(verification));
    }
    // `[item.to_dict() for item in self.open_intents]` (`:3521`).
    put(
        "open_intents",
        Value::Array(
            state_fields
                .open_intents
                .iter()
                .map(|record| Value::Object(record.to_dict()))
                .collect(),
        ),
    );
    put("usage_rows", Value::Array(state_fields.usage_rows));
    put("lanes", Value::Array(state_fields.lanes));
    Ok((out, history))
}

/// The number of top-level keys of the payload (without `verification`).
pub const PAYLOAD_KEYS: usize = 105;

struct StateFields {
    state: &'static str,
    turn_count: i64,
    pending_interrupts: Vec<Value>,
    usage: Map<String, Value>,
    terminal_only_active: bool,
    terminal_call_forced: bool,
    terminal_call_forced_attempts: i64,
    terminal_call_forced_mode: Option<String>,
    run_started_epoch: f64,
    run_started_monotonic: f64,
    live_model_name: Option<String>,
    last_observed_prompt_tokens: i64,
    request_overhead_tokens_raw: i64,
    prompt_anchor: Option<Map<String, Value>>,
    calibration_model: String,
    turns_since_last_byte_adding_mutation: i64,
    deferred_tool_groups: Option<Vec<String>>,
    tool_rules_mark: String,
    tool_group_rules_given: Vec<String>,
    compaction: Value,
    compact_checkpoint: Option<Map<String, Value>>,
    skill_catalog_block_sha256: Option<String>,
    last_step_settings: Option<Result<Value, String>>,
    verification: Option<Map<String, Value>>,
    reasoning_length_cut_count: i64,
    run_cause: Option<Result<Value, String>>,
    provider_chain_advances: i64,
    run_delegated: bool,
    last_heartbeat_ms: i64,
    steer_queue: Result<Vec<Value>, QueueRefusal>,
    follow_up_queue: Result<Vec<Value>, QueueRefusal>,
    live_reasoning_effort: Option<String>,
    live_thinking_enabled: Option<bool>,
    classified_reasoning_effort: Option<String>,
    reasoning_effort_classified: bool,
    run_settled_emitted: bool,
    tool_call_ledger: Vec<Value>,
    tool_call_ledger_seq: i64,
    tool_call_ledger_truncated: bool,
    circuit_broken_tools: Vec<String>,
    circuit_breaker_trip_caps: std::collections::BTreeMap<String, i64>,
    refused_tool_call_ids: Vec<String>,
    finalize_prose_gate_used: bool,
    pointer_answer_repair_attempts: i64,
    pointer_answer_repair_released: bool,
    identical_tool_counts: Vec<(String, i64)>,
    loop_guard_nudge_count: i64,
    open_intents: Vec<crate::runtime::intent::IntentRecord>,
    pinned_tool_result_ids: Vec<String>,
    trimmed_tool_result_ids: Vec<String>,
    active_rule_paths: Vec<String>,
    discovered_rules: Vec<Value>,
    session_grants: Vec<Value>,
    profile_audit: Vec<Value>,
    spans: Vec<Value>,
    usage_rows: Vec<Value>,
    lanes: Vec<Value>,
}

/// `effective_model_name` (`:4327`) on a state already locked.
fn effective_model_name(state: &super::EngineState, config: &super::QueryEngineConfig) -> String {
    match &state.live_model_name {
        Some(name) if !name.is_empty() => name.clone(),
        _ => config.model_name.clone(),
    }
}

/// `_prompt_anchor_record()` (`:4513`) over `_live_prompt_anchor()`
/// (`:4501`): the anchor while the history it counted is still the start of
/// the history, message for message (identity), on the same model.
fn prompt_anchor_record(
    anchor: &super::state::PromptAnchor,
    history: &crate::ports::history::HistorySnapshot,
    model: &str,
) -> Option<Map<String, Value>> {
    if anchor.model != model {
        return None;
    }
    let count = anchor.prefix.len();
    if count > history.len() {
        return None;
    }
    let same = (0..count).all(
        |i| match (anchor.prefix.get_shared(i), history.get_shared(i)) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        },
    );
    if !same {
        return None;
    }
    let mut out = Map::new();
    out.insert("model".into(), Value::from(anchor.model.clone()));
    out.insert("prompt_tokens".into(), Value::from(anchor.prompt_tokens));
    out.insert("prefix_length".into(), Value::from(count));
    Some(out)
}

impl QueryEngine {
    /// `_prompt_anchor_record()` (`query_engine.py:4525`): the live anchor
    /// (`_live_prompt_anchor()`) as the snapshot writes it - the model, the
    /// provider's count and how many messages of the history it counted -
    /// or `None` when no anchor is live.
    pub fn prompt_anchor_record(&self) -> Option<Map<String, Value>> {
        let anchor = self.live_prompt_anchor()?;
        let mut out = Map::new();
        out.insert("model".into(), Value::from(anchor.model.clone()));
        out.insert("prompt_tokens".into(), Value::from(anchor.prompt_tokens));
        out.insert("prefix_length".into(), Value::from(anchor.prefix.len()));
        Some(out)
    }
}

/// `_live_background_task_ids()` (`query_engine.py:3532`).
fn live_background_task_ids(engine: &QueryEngine, cx: &CallCx) -> Result<Vec<String>, TurnError> {
    let Some(pool) = engine.ports().background_pool.clone() else {
        return Ok(Vec::new());
    };
    let session = engine.config().session_id.clone();
    let mut ids: Vec<String> = pool
        .list(cx, &session)?
        .iter()
        .filter(|item| !is_terminal_status(item.status()))
        .map(|item| item.id().to_owned())
        .collect();
    ids.sort();
    Ok(ids)
}

/// `provider_chain.current_model_name() if provider_chain is not None`.
fn chain_model_name(engine: &QueryEngine, cx: &CallCx) -> Result<Option<String>, TurnError> {
    match engine.ports().provider_chain.clone() {
        Some(chain) => Ok(Some(chain.current_model_name(cx)?)),
        None => Ok(None),
    }
}

/// The `compaction` entry (`query_engine.py:3219-3228`).
/// `summarised_turn_ids` is a set on the pin, listed in its iteration order
/// (which depends on the string hash seed); here it is listed in the order
/// the anchors were summarised, which the binding turns into the
/// interpreter's order of such a set where the snapshot reaches Python.
fn compaction_state(state: &crate::runtime::context::compaction::CompactionState) -> Value {
    let turn_ids: Vec<&String> = state.summarised_turn_ids.iter().collect();
    let mut failed = Map::new();
    for (key, count) in &state.failed_anchor_keys {
        failed.insert(key.clone(), Value::from(*count));
    }
    let mut out = Map::new();
    out.insert("retry_count".into(), Value::from(state.retry_count));
    out.insert(
        "reactive_retry_count".into(),
        Value::from(state.reactive_retry_count),
    );
    out.insert(
        "summarised_turn_ids".into(),
        Value::Array(turn_ids.into_iter().cloned().map(Value::String).collect()),
    );
    out.insert(
        "blob_refs_created".into(),
        Value::Array(
            state
                .blob_refs_created
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    out.insert("failed_anchor_keys".into(), Value::Object(failed));
    Value::Object(out)
}

/// `run_state.to_snapshot()` (`contracts/run_state.py:266`), with the
/// shared ledger and tree budget read after the run state's lock is let go:
/// both may take a lock of their own at the same level, which must not be
/// taken under it.
fn run_scoped_snapshot(
    run_state: &RunScopedState,
    cx: Option<&CallCx>,
) -> Result<Map<String, Value>, crate::ports::PortError> {
    let (ledger, budget, recovery) = run_state.with(|data| {
        (
            data.run_work_ledger.clone(),
            data.subagent_tree_budget.clone(),
            data.recovery_budget.clone(),
        )
    });
    // Read where the budget lives, after the run state's lock is let go.
    let recovery = match recovery {
        Some(slot) => slot.values(cx)?.map(|budget| budget.to_dict()),
        None => None,
    };
    let mut out = Map::new();
    out.insert(
        "run_work_ledger".into(),
        ledger.map_or(Value::Null, |ledger| Value::Object(ledger.to_snapshot())),
    );
    out.insert(
        "subagent_tree_budget".into(),
        budget.map_or(Value::Null, |budget| {
            let mut entry = Map::new();
            entry.insert("capacity".into(), Value::from(budget.capacity()));
            entry.insert("in_use".into(), Value::from(budget.in_use()));
            Value::Object(entry)
        }),
    );
    out.insert(
        "recovery_budget".into(),
        recovery.map_or(Value::Null, Value::Object),
    );
    Ok(out)
}

fn sorted_unique(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut items: Vec<String> = items.collect();
    items.sort();
    items.dedup();
    items
}
