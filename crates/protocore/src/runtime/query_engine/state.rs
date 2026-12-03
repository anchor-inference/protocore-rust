// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ ea08fcd: the engine's
//! mutable state (the attributes `QueryEngine.__init__` sets, `:1130-1903`)
//! and the one lock it lives under.
//!
//! The state is reached only through `EngineShared::with_state`, whose
//! closure is synchronous and borrows the drive's [`CallCx`] mutably: no
//! await and no port call can happen while it is held (a call does not
//! compile). The host's side (the binding's properties) uses
//! `EngineShared::with_state_host`, which calls no port either.
//!
//! Only the attributes the turn's skeleton reads and writes are fields here;
//! every module that keeps private attributes on the engine keeps them in its
//! own [`crate::ports::engine_view::EngineSlots`] slot instead. A field is
//! added here additively, by the area that ports the code reading it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;

use crate::contracts::interrupt::PendingInterrupt;
use crate::contracts::step_settings::StepSettings;
use crate::contracts::types::Message;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::runtime::compact_checkpoint::SharedCheckpoint;
use crate::runtime::context::compaction::CompactionState;
use crate::runtime::loop_state::LoopState;
use crate::runtime::tool_deferral::DeferralState;
use crate::runtime::usage::TokenUsage;

use super::rearm::PerTurnState;

/// Proof that the engine's messages were looked at before the history is
/// read: made only by [`StateCell::fresh`], which runs the engine's look
/// ([`StateCell::look_before_history`]) first, outside every lock.
///
/// On the reference the history is a list of the host's own objects, and a
/// message the host changed in place is what the next read meets. A host
/// that keeps its messages elsewhere (the binding: Python objects beside
/// the crate's messages) brings them up to date in that look. A read of
/// the history takes this proof, so no read can be written that skips the
/// look.
///
/// The proof is good for the stretch of native code it was made in: it is
/// not `Send`, so a turn, whose future is `Send`, cannot hold one across an
/// await (code of the host may run there). Taken right before the read, as
/// every reader does.
pub struct HistoryFresh(std::marker::PhantomData<*const ()>);

/// What runs a placement out of the live-control queues for
/// [`StateCell::read_queues`]: the job, once, before it returns, with every
/// list the host holds as a queue put into the state first and unable to
/// change until the job is done (the binding runs it under the GIL). A
/// reader that cannot do that drops the job unrun, and the placement runs
/// without it.
pub type QueueRead = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

/// The engine's history as the state holds it: appended to and replaced
/// freely, read only with a [`HistoryFresh`].
#[derive(Clone, Default)]
pub struct LiveHistory {
    list: HistorySnapshot,
    /// How many times the list was replaced by anything but a look: while
    /// this stands still, the messages of a list read earlier are where
    /// they were, and the one in each place now is that message as the
    /// host changed it in place ([`Self::set_in_place`]).
    replaced: u64,
    /// Which replacement last let go of a message the list held: a number
    /// no other list of the process has had ([`Self::dropped`]).
    dropped: u64,
}

/// The numbers [`LiveHistory::dropped`] takes, never twice in a process.
static DROPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_drop() -> u64 {
    DROPS.fetch_add(1, Ordering::Relaxed)
}

impl LiveHistory {
    /// The list, for a reader that looked first.
    pub fn read(&self, _fresh: &HistoryFresh) -> &HistorySnapshot {
        &self.list
    }

    /// How many messages it holds: a look changes none of that.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Append a message.
    pub fn push(&mut self, message: impl Into<Arc<Message>>) {
        self.list.push(message);
    }

    /// Replace the list.
    pub fn set(&mut self, history: HistorySnapshot) {
        if history.shared_prefix_len(&self.list) < self.list.len() {
            self.dropped = next_drop();
        }
        self.list = history;
        self.replaced += 1;
    }

    /// Replace the list with the same messages in the same places, some of
    /// them as the host changed them in place: the look's write.
    pub fn set_in_place(&mut self, history: HistorySnapshot) {
        self.list = history;
    }

    /// See [`Self::replaced`](LiveHistory): a count, compared by a reader
    /// that keeps a list across code of the host.
    pub fn replaced(&self) -> u64 {
        self.replaced
    }

    /// Changes whenever a replacement leaves out a message the list held
    /// (anything but a list that extends this one), and only then: a holder
    /// of objects for the messages lets go of those of the messages gone
    /// once it sees this move, as the reference's list drops its own.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The list as it is held, without a look: for the look itself, which
    /// puts the messages the host changed in their places (the binding's
    /// `engine/history.rs`), and for nothing that reads a message. Not
    /// part of the engine's surface.
    #[doc(hidden)]
    pub fn held_for_look(&self) -> &HistorySnapshot {
        &self.list
    }
}

impl From<HistorySnapshot> for LiveHistory {
    fn from(history: HistorySnapshot) -> Self {
        Self {
            list: history,
            replaced: 0,
            dropped: next_drop(),
        }
    }
}

/// The engine's state: the attributes of `QueryEngine` the turn reads and
/// writes between two awaits.
#[derive(Clone)]
pub struct EngineState {
    /// `history` — shared, never copied ([`HistorySnapshot`]); read through
    /// [`LiveHistory::read`].
    pub history: LiveHistory,
    /// `state` (`LoopState.PENDING` at construction).
    pub state: LoopState,
    /// `turn_count`.
    pub turn_count: i64,
    /// `_block_idx`.
    pub block_idx: i64,
    /// `_wire_round_seq`.
    pub wire_round_seq: i64,
    /// `_run_started_monotonic` / `_run_started_epoch` (0.0 = not stamped).
    pub run_started_monotonic: f64,
    /// When the run started, in epoch seconds.
    pub run_started_epoch: f64,
    /// `total_usage`.
    pub total_usage: TokenUsage,
    /// `_live_model_name` (the provider chain's current rung), when set.
    pub live_model_name: Option<String>,
    /// `_restored_model_change`: `(from, to)` a restore left to announce.
    pub restored_model_change: Option<(String, String)>,
    /// `_pending_interrupts`.
    pub pending_interrupts: Vec<PendingInterrupt>,
    /// `compaction_backoff_left` / `compaction_backoff_prompt_tokens`.
    pub compaction_backoff_left: i64,
    /// The prompt size at which the compaction backoff was set.
    pub compaction_backoff_prompt_tokens: i64,
    /// The counters and latches `_reset_per_turn_state` puts back.
    pub per_turn: PerTurnState,
    /// `_terminal_only_active`: the terminal-only finalisation latch.
    pub terminal_only_active: bool,
    /// `_last_step_settings` (`note_step_settings`, `:4617`).
    pub last_step_settings: Option<StepSettings>,
    /// `_skill_catalog_block`: `None` until the run's catalogue is built.
    pub skill_catalog_block: Option<String>,
    /// What `tool_deferral` keeps on the engine and a re-arm keeps
    /// (`_tool_deferral`, `_tool_deferral_key`, `_restored_deferred_groups`,
    /// `_tool_rules_mark`, `_tool_group_rules_given`, `_seeded_tool_names`,
    /// `_pending_seed_tool_groups`, `_catalogue_takes_loaded_rules`).
    pub deferral: DeferralState,
    /// `open_intents` (`:1614`): the durable intent of every call the run
    /// has not settled; a re-arm keeps them.
    pub open_intents: Vec<crate::runtime::intent::IntentRecord>,
    /// `_turns_since_last_byte_adding_mutation` (`:1710`).
    pub turns_since_last_byte_adding_mutation: i64,
    /// `_longfile_turn_added_bytes`: a byte-adding mutation landed this turn.
    pub longfile_turn_added_bytes: bool,
    /// `_request_overhead_tokens_raw` (written per request, `query.py:5342`).
    pub request_overhead_tokens_raw: i64,
    /// `last_observed_prompt_tokens`.
    pub last_observed_prompt_tokens: i64,
    /// `_dispatched_history` (`note_dispatched_history`, `:4476`): the
    /// history the request being sent was built from.
    pub dispatched_history: Option<HistorySnapshot>,
    /// `_prompt_anchor` (`note_observed_prompt`, `:4480`).
    pub prompt_anchor: Option<PromptAnchor>,
    /// `_token_estimate_calibration_baseline` (`:1557`).
    pub token_estimate_calibration_baseline: f64,
    /// `_token_estimate_calibration_model` (`:1560`).
    pub token_estimate_calibration_model: String,
    /// `_last_fitted_request_max_tokens` (`query.py:5339`).
    pub last_fitted_request_max_tokens: Option<i64>,
    /// `_last_dispatched_prompt` (`query.py:5340`): `(model, raw estimate)`.
    pub last_dispatched_prompt: Option<(String, i64)>,
    /// `compact_checkpoint`: shared with the host's object of it.
    pub compact_checkpoint: Option<SharedCheckpoint>,
    /// `compaction_state`.
    pub compaction_state: CompactionState,
    /// `_proactive_suspension_gates_left` / `_proactive_suspension_prompt_tokens`.
    pub proactive_suspension_gates_left: i64,
    /// The prompt size at which proactive compaction was suspended.
    pub proactive_suspension_prompt_tokens: i64,
    /// `_idle_compaction_probe`: `((forced, protected tail, llm tiers),
    /// rc, history)` of the last idle gate that compacted nothing.
    pub idle_compaction_probe: Option<IdleCompactionProbe>,
    /// `_persisted_history`: what the session store was last told it holds.
    pub persisted_history: Option<crate::runtime::history_persist::PersistMarker>,
    /// `_persisted_history_epoch`.
    pub persisted_history_epoch: i64,
    /// `_tool_call_ids_used`: every tool call id the conversation has used,
    /// kept apart from the history because the history forgets (a
    /// compaction folds old calls away while the host's transcript still
    /// shows them). A new call is never given an id in here
    /// (`crate::runtime::tool_call_ids`); each request adds the ids it
    /// sends, and the host adds the ones from before this engine's history
    /// began through `QueryEngine::reserve_tool_call_ids`.
    pub tool_call_ids_used: std::collections::HashSet<String>,
    /// The running estimate of the history ([`HistoryEstimateMemo`]).
    pub history_estimate: Option<HistoryEstimateMemo>,
    /// `_consecutive_empty_responses`.
    pub consecutive_empty_responses: i64,
    /// `_reasoning_length_cut_count`.
    pub reasoning_length_cut_count: i64,
    /// `skip_terminal_hooks` (`:1447`): the death-spiral guard.
    pub skip_terminal_hooks: bool,
    /// `_run_cause`: what the run ended on, for the terminal stamp.
    pub run_cause: Option<crate::contracts::outcome::RunCause>,
    /// `stored_stream_error` of the assistant message being streamed
    /// (`query.py:3810`): a failure a wind-down was started for.
    pub stored_stream_error: Option<(crate::ports::PortError, String)>,
    /// `_steer_queue`, `_follow_up_queue` and `_queue_sync`
    /// (`query_engine.py:1546-1548`): the live-control queues.
    pub live_queues: crate::runtime::live_control::LiveQueues,
    /// `_resumed_skill_catalog_sha256` (`:1819`, set at `:4231`): the digest a
    /// resumed snapshot recorded, compared once by the next catalogue build.
    pub resumed_skill_catalog_sha256: Option<String>,
    /// `_resumed_background_task_ids`: the background tasks a resumed
    /// snapshot recorded (`()` until a resume sets them).
    pub resumed_background_task_ids: Vec<String>,
    /// `_provider_chain_advances` (`:1405`): how many rungs of the provider
    /// chain this run stepped down (a re-arm starts it over).
    pub provider_chain_advances: i64,
    /// `_exact_token_counts` (`:1335`): what the run learned from counting
    /// requests exactly - shared by the copies of the state, kept by a
    /// re-arm.
    pub exact_token_counts: std::sync::Arc<
        crate::exec::lock::LevelLock<crate::runtime::request_budget::ExactTokenCountCache>,
    >,
    /// `_exact_count_model` (`:1337`): the model whose full request the
    /// last fit counted (a re-arm starts it over).
    pub exact_count_model: Option<String>,
    /// `_run_delegated` (`:1632`): the run handed its work to a subagent,
    /// which decides how its answer is rendered (a re-arm starts it over).
    pub run_delegated: bool,
    /// `last_heartbeat_ms` (`:1235`): the host's liveness stamp, carried
    /// by a snapshot and kept by a re-arm.
    pub last_heartbeat_ms: i64,
    /// `_live_reasoning_effort` (`:1551`): the user's standing choice of
    /// effort (`apply_live_controls`), kept by a re-arm.
    pub live_reasoning_effort: Option<String>,
    /// `_live_thinking_enabled` (`:1550`): the user's standing choice of
    /// thinking (`apply_live_controls`), kept by a re-arm.
    pub live_thinking_enabled: Option<bool>,
    /// `_classified_reasoning_effort` (`:1555`): what the run's classifier
    /// chose for this turn.
    pub classified_reasoning_effort: Option<String>,
    /// `_reasoning_effort_classified` (`:1556`): the classifier was asked.
    pub reasoning_effort_classified: bool,
    /// `_run_settled_emitted` (`:1563`): the run-settled latch.
    pub run_settled_emitted: bool,
    /// `_tool_call_ledger`: one entry per dispatched tool call of the run,
    /// in call order, as `record_tool_call` (`:2421`) writes them.
    pub tool_call_ledger: Vec<serde_json::Map<String, serde_json::Value>>,
    /// `_tool_call_ledger_seq`: the ordinal of the last call recorded.
    pub tool_call_ledger_seq: i64,
    /// `_tool_call_ledger_truncated`.
    pub tool_call_ledger_truncated: bool,
    /// `_circuit_broken_tools` (`:1651`): the tools the repeated-error
    /// breaker took off the surface; blocked by `effective_tool_policy`.
    pub circuit_broken_tools: std::collections::BTreeSet<String>,
    /// `_circuit_breaker_trip_caps`: the streak length that tripped the
    /// breaker for each tool of `circuit_broken_tools`; the number a refusal
    /// of the tool quotes must be the one the breaker used, not whatever the
    /// cap reads as later.
    pub circuit_breaker_trip_caps: std::collections::BTreeMap<String, i64>,
    /// `_refused_tool_call_ids`: the calls the wind-down refused, by call
    /// id - the run's refused-call tally (`refused_tool_calls_count`). A set
    /// of ids so a call re-driven after a pod change is counted once.
    pub refused_tool_call_ids: std::collections::BTreeSet<String>,
    /// `_refused_calls_unreported`: the refusals not yet handed to the host's
    /// counter; handed over only after the snapshot that holds the ids is
    /// written.
    pub refused_calls_unreported: i64,
    /// `_last_request_manifest` (`note_request_manifest`, `:4634`): the
    /// reference to the last request this run manifested (`manifest_id`,
    /// the schema version, `attempt_id`), kept by a re-arm.
    pub last_request_manifest: Option<serde_json::Map<String, serde_json::Value>>,
    /// `_compaction_attempted_for_current_turn` (`:1290`): a compaction ran
    /// for the current assistant message.
    pub compaction_attempted_for_current_turn: bool,
    /// `_reactive_compaction_attempted_for_current_turn` (`:1296`).
    pub reactive_compaction_attempted_for_current_turn: bool,
    /// `_proactive_compaction_attempted_for_next_message` (`:1300`): a
    /// proactive pass completed; the next message counts it as attempted.
    pub proactive_compaction_attempted_for_next_message: bool,
    /// `_context_overflow_retry_max_tokens` (`:1342`): the smaller output
    /// cap of a bounded context-overflow retry.
    pub context_overflow_retry_max_tokens: Option<i64>,
    /// `_context_overflow_corrective_retry_count` (`:1346`).
    pub context_overflow_corrective_retry_count: i64,
    /// `_max_output_recovery_count` (`:1353`): consecutive output-cap
    /// recoveries of the current message.
    pub max_output_recovery_count: i64,
    /// `_terminal_backstop_turn_active` (`:1364`): the wind-down an exhausted
    /// output budget began is under way; the next message keeps the count.
    pub terminal_backstop_turn_active: bool,
    /// `_pinned_tool_result_ids` (`:1535`): the results a call asked to keep
    /// (`pin_tool_result`); eviction and stale trimming leave them whole.
    /// Kept by a re-arm.
    pub pinned_tool_result_ids: std::collections::HashSet<String>,
    /// `_trimmed_tool_result_ids` (`:1541`): the results the request view has
    /// cut down to their head, sticky for the run; seeded from the config's
    /// `trimmed_tool_result_ids`, kept by a re-arm.
    pub trimmed_tool_result_ids: std::collections::HashSet<String>,
    /// `_verification_lifecycle` (`:1239`): the optional verification
    /// runtime state, moved only by the host through the engine's methods
    /// (`verification.rs`). Not kept by a re-arm.
    pub verification_lifecycle: crate::contracts::evidence::VerificationLifecycle,
    /// `_finalize_prose_gate_used` (`:1511`): the run's single short-answer
    /// repair was spent; snapshot-persisted.
    pub finalize_prose_gate_used: bool,
    /// `_pointer_answer_repair_attempts` (`:1530`): the pointer refusal's
    /// repair turns injected this run; snapshot-persisted.
    pub pointer_answer_repair_attempts: i64,
    /// `_pointer_answer_repair_released` (`:1531`): the budget-spent warning
    /// was said; snapshot-persisted.
    pub pointer_answer_repair_released: bool,
    /// `_identical_tool_counts` (`:1544`): how often the run asked for each
    /// call fingerprint, in the order first asked; snapshot-persisted.
    pub identical_tool_counts: Vec<(String, i64)>,
    /// `_loop_guard_nudge_count` (`:1545`); snapshot-persisted.
    pub loop_guard_nudge_count: i64,
    /// `active_rule_paths` (`:1607`): the rule files this run activated.
    pub active_rule_paths: Vec<String>,
    /// `discovered_rules` (`:1608`): the directory-scoped rule files found.
    pub discovered_rules: Vec<crate::runtime::rules_activation::RuleFile>,
    /// `session_grants` (`:1612`): the permissions the session widened, as
    /// the engine's record (the gate reads the run state's).
    pub session_grants: Vec<crate::runtime::permission_widen::SessionGrant>,
    /// `profile_audit` (`:1613`): the execution-profile changes and who made
    /// them, the host's rows.
    pub profile_audit: Vec<serde_json::Map<String, serde_json::Value>>,
    /// `usage_rows` (`:1615`): the usage ledger's rows.
    pub usage_rows: Vec<crate::runtime::usage_ledger::UsageRow>,
    /// `lanes` (`:1616`).
    pub lanes: Vec<crate::runtime::lanes::Lane>,
    /// `spans` (`:1617`): the run's telemetry spans.
    pub spans: Vec<crate::runtime::telemetry::Span>,
}

/// `_idle_compaction_probe` (`query_engine.py:1314`).
#[derive(Clone)]
pub struct IdleCompactionProbe {
    /// What the probe was asked about (the force flag, the trigger, the llm-tier switch).
    pub key: (bool, Option<i64>, bool),
    /// The constants it read.
    pub rc: crate::contracts::runtime_constants::SharedLoopConstants,
    /// The history it looked at.
    pub history: HistorySnapshot,
}

/// The estimate of a history the engine last sized, kept so the next one
/// pays only for the messages appended since: messages are immutable, so a
/// history that starts with the same message objects starts with the same
/// tokens. Bound to the constants object it was made under.
#[derive(Clone)]
pub struct HistoryEstimateMemo {
    /// The history sized.
    pub history: HistorySnapshot,
    /// The constants it was sized under.
    pub rc: crate::contracts::runtime_constants::SharedLoopConstants,
    /// Its calibrated estimate.
    pub calibrated: i64,
    /// Its uncalibrated estimate.
    pub uncalibrated: i64,
}

/// `PromptAnchor` (`query_engine.py`): the provider's count of a request,
/// and the history it was built from.
#[derive(Clone)]
pub struct PromptAnchor {
    /// The model that counted.
    pub model: String,
    /// The tokens it counted.
    pub prompt_tokens: i64,
    /// The history the counted request was built from.
    pub prefix: HistorySnapshot,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            history: LiveHistory::default(),
            state: LoopState::Pending,
            turn_count: 0,
            block_idx: 0,
            wire_round_seq: 0,
            run_started_monotonic: 0.0,
            run_started_epoch: 0.0,
            total_usage: TokenUsage::default(),
            live_model_name: None,
            restored_model_change: None,
            pending_interrupts: Vec::new(),
            compaction_backoff_left: 0,
            compaction_backoff_prompt_tokens: 0,
            per_turn: PerTurnState::default(),
            terminal_only_active: false,
            last_step_settings: None,
            skill_catalog_block: None,
            deferral: DeferralState::default(),
            open_intents: Vec::new(),
            turns_since_last_byte_adding_mutation: 0,
            longfile_turn_added_bytes: false,
            request_overhead_tokens_raw: 0,
            last_observed_prompt_tokens: 0,
            dispatched_history: None,
            prompt_anchor: None,
            token_estimate_calibration_baseline: 1.0,
            token_estimate_calibration_model: String::new(),
            last_fitted_request_max_tokens: None,
            last_dispatched_prompt: None,
            compact_checkpoint: None,
            compaction_state: CompactionState::default(),
            proactive_suspension_gates_left: 0,
            proactive_suspension_prompt_tokens: 0,
            idle_compaction_probe: None,
            persisted_history: None,
            persisted_history_epoch: 0,
            tool_call_ids_used: std::collections::HashSet::new(),
            history_estimate: None,
            consecutive_empty_responses: 0,
            reasoning_length_cut_count: 0,
            skip_terminal_hooks: false,
            run_cause: None,
            stored_stream_error: None,
            live_queues: Default::default(),
            resumed_skill_catalog_sha256: None,
            resumed_background_task_ids: Vec::new(),
            provider_chain_advances: 0,
            exact_token_counts: std::sync::Arc::new(crate::exec::lock::LevelLock::with_default(
                crate::exec::lock::Level::Cell,
            )),
            exact_count_model: None,
            run_delegated: false,
            last_heartbeat_ms: 0,
            live_reasoning_effort: None,
            live_thinking_enabled: None,
            classified_reasoning_effort: None,
            reasoning_effort_classified: false,
            run_settled_emitted: false,
            tool_call_ledger: Vec::new(),
            tool_call_ledger_seq: 0,
            tool_call_ledger_truncated: false,
            circuit_broken_tools: Default::default(),
            circuit_breaker_trip_caps: Default::default(),
            refused_tool_call_ids: Default::default(),
            refused_calls_unreported: 0,
            last_request_manifest: None,
            compaction_attempted_for_current_turn: false,
            reactive_compaction_attempted_for_current_turn: false,
            proactive_compaction_attempted_for_next_message: false,
            context_overflow_retry_max_tokens: None,
            context_overflow_corrective_retry_count: 0,
            max_output_recovery_count: 0,
            terminal_backstop_turn_active: false,
            pinned_tool_result_ids: Default::default(),
            trimmed_tool_result_ids: Default::default(),
            verification_lifecycle: Default::default(),
            finalize_prose_gate_used: false,
            pointer_answer_repair_attempts: 0,
            pointer_answer_repair_released: false,
            identical_tool_counts: Vec::new(),
            loop_guard_nudge_count: 0,
            active_rule_paths: Vec::new(),
            discovered_rules: Vec::new(),
            session_grants: Vec::new(),
            profile_audit: Vec::new(),
            usage_rows: Vec::new(),
            lanes: Vec::new(),
            spans: Vec::new(),
        }
    }
}

impl EngineState {
    /// `latest_user_message` (`query_engine.py:4320`).
    pub fn latest_user_message(&self, fresh: &HistoryFresh) -> Option<Arc<Message>> {
        super::history::latest_user_message(self.history.read(fresh))
    }

    /// `turn_id()` (`query_engine.py:4713`).
    pub fn turn_id(&self, run_id: &str) -> String {
        if self.wire_round_seq <= 0 {
            format!("turn-{run_id}-{}", self.turn_count)
        } else {
            format!("turn-{run_id}-{}-{}", self.turn_count, self.wire_round_seq)
        }
    }

    /// `begin_wire_round()` (`:2730`).
    pub fn begin_wire_round(&mut self) {
        self.wire_round_seq += 1;
        self.block_idx = 0;
    }

    /// `reset_recovery_state()` (`query_engine.py:2756-2807`), at every new
    /// assistant message: the per-message recovery state. The output-cap
    /// count is kept, at its exhausted value, for the one message the
    /// backstop granted; the flag is consumed here.
    pub fn reset_recovery_state(&mut self) {
        self.compaction_attempted_for_current_turn = false;
        self.reactive_compaction_attempted_for_current_turn = false;
        self.last_fitted_request_max_tokens = None;
        self.last_dispatched_prompt = None;
        self.context_overflow_retry_max_tokens = None;
        self.context_overflow_corrective_retry_count = 0;
        if self.terminal_backstop_turn_active {
            self.terminal_backstop_turn_active = false;
        } else {
            self.max_output_recovery_count = 0;
        }
    }

    /// `next_block_idx()` (`:2747`).
    pub fn next_block_idx(&mut self) -> i64 {
        let idx = self.block_idx;
        self.block_idx += 1;
        idx
    }

    /// `reset_block_idx()` (`:2753`).
    pub fn reset_block_idx(&mut self) {
        self.block_idx = 0;
    }
}

/// `_stop_requested`: an `asyncio.Event` (`query_engine.py:1787`) — a flag
/// and its waiters.
#[derive(Default)]
pub struct StopFlag {
    set: AtomicBool,
    notify: Notify,
}

impl StopFlag {
    /// A flag that is down.
    pub fn new() -> Self {
        Self::default()
    }

    /// `is_set()`.
    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::Acquire)
    }

    /// `set()`: wakes every waiter.
    pub fn set(&self) {
        self.set.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// `clear()`.
    pub fn clear(&self) {
        self.set.store(false, Ordering::Release);
    }

    /// `await wait()`: returns at once when set.
    pub async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_set() {
                return;
            }
            notified.await;
            if self.is_set() {
                return;
            }
        }
    }
}

/// The engine's state and the flags read outside its lock.
#[non_exhaustive]
pub struct StateCell {
    state: LevelLock<EngineState>,
    /// What looks at the messages the host may have changed in place,
    /// before the history is read ([`HistoryFresh`]).
    look: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>>,
    /// What runs a placement from the live-control queues
    /// ([`StateCell::read_queues`]).
    queue_read: std::sync::OnceLock<QueueRead>,
    /// `_stop_requested`.
    pub stop: StopFlag,
    /// `_current_turn_task is not None`, as the crate sees it.
    drive_active: AtomicBool,
}

impl Default for StateCell {
    fn default() -> Self {
        Self::new(EngineState::default())
    }
}

impl StateCell {
    /// A cell of `state` with no drive running.
    pub fn new(state: EngineState) -> Self {
        Self {
            state: LevelLock::new(Level::Engine, state),
            look: std::sync::OnceLock::new(),
            queue_read: std::sync::OnceLock::new(),
            stop: StopFlag::new(),
            drive_active: AtomicBool::new(false),
        }
    }

    /// Run `f` on the state. `cx` is borrowed mutably for the call, so no
    /// port can be called inside `f`, and `f` cannot await.
    pub fn with_state<R>(&self, cx: &mut CallCx, f: impl FnOnce(&mut EngineState) -> R) -> R {
        let _ = cx;
        self.state.with(f)
    }

    /// [`with_state`](Self::with_state) for the host's side (a property of
    /// the engine read or written by the host), which calls no port.
    pub fn with_state_host<R>(&self, f: impl FnOnce(&mut EngineState) -> R) -> R {
        self.state.with(f)
    }

    /// Have `look` run before every read of the history: the host's way to
    /// put the messages it changed in place into the engine's list. Set
    /// once, when the engine is built; `look` is called with no lock of
    /// this crate held, on the thread that reads, and may write the
    /// history (and the live-control queues, which their readers look
    /// before too: a host may hold a queue as a list of its own).
    pub fn look_before_history(&self, look: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.look.set(look);
    }

    /// Have `read` run every placement out of the live-control queues
    /// ([`Self::read_queues`]). Set once, when the engine is built.
    pub fn read_queues_with(&self, read: QueueRead) {
        let _ = self.queue_read.set(read);
    }

    /// Run `f`, a placement out of the live-control queues (it takes what a
    /// queue holds and assigns the rest), where the host's own list of a
    /// queue can no longer change under it ([`QueueRead`]): on the
    /// reference the turn reads `engine._steer_queue` at that moment, so an
    /// item the host appended before - from any thread - is placed or kept.
    /// Called with no lock of this crate held.
    pub fn read_queues<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> T {
        let Some(read) = self.queue_read.get() else {
            return f();
        };
        let job = Arc::new(LevelLock::new(Level::Cell, Some(f)));
        let (tx, rx) = std::sync::mpsc::channel();
        read(Box::new({
            let job = job.clone();
            move || {
                if let Some(f) = job.with(Option::take) {
                    let _ = tx.send(f());
                }
            }
        }));
        if let Ok(out) = rx.try_recv() {
            return out;
        }
        // The reader could not run it (no loop to run it on, no GIL to
        // take): run here, as without a reader.
        match job.with(Option::take) {
            Some(f) => f(),
            // Taken by the reader and still running elsewhere: its answer
            // comes, unless it panicked there.
            None => rx
                .recv()
                .expect("a placement the queue reader took panicked where it ran"),
        }
    }

    /// Look at what the host may have changed, and the proof of it that a
    /// read of the history takes. Called before the engine's lock is
    /// taken, never under it: the look may run code of the host.
    pub fn fresh(&self) -> HistoryFresh {
        if let Some(look) = self.look.get() {
            debug_assert!(
                crate::exec::lock::locks_held() == 0,
                "the engine's messages are looked at outside every lock"
            );
            look();
        }
        HistoryFresh(std::marker::PhantomData)
    }

    /// The history as it is now: three reference counts.
    pub fn history(&self) -> HistorySnapshot {
        let fresh = self.fresh();
        self.state.with(|s| s.history.read(&fresh).clone())
    }

    /// `state`.
    pub fn loop_state(&self) -> LoopState {
        self.state.with(|s| s.state)
    }

    /// Whether a drive runs on the engine.
    pub fn drive_active(&self) -> bool {
        self.drive_active.load(Ordering::Acquire)
    }

    /// Note that a drive started or ended.
    pub fn set_drive_active(&self, active: bool) {
        self.drive_active.store(active, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stop_flag_wakes_a_waiter_and_stays_set() {
        let flag = Arc::new(StopFlag::new());
        let waiter = {
            let flag = flag.clone();
            tokio::spawn(async move { flag.wait().await })
        };
        tokio::task::yield_now().await;
        flag.set();
        waiter.await.unwrap();
        assert!(flag.is_set());
        flag.wait().await;
        flag.clear();
        assert!(!flag.is_set());
    }

    #[test]
    fn a_proof_that_the_history_was_looked_at_is_not_send() {
        // Two impls for every type, one more for a `Send` one: naming the
        // item with an inferred parameter is ambiguous, and does not
        // compile, exactly when the type is `Send`.
        trait AmbiguousIfSend<A> {
            fn checked() {}
        }
        impl<T: ?Sized> AmbiguousIfSend<()> for T {}
        #[allow(dead_code)]
        struct IsSend;
        impl<T: ?Sized + Send> AmbiguousIfSend<IsSend> for T {}
        <HistoryFresh as AmbiguousIfSend<_>>::checked();
    }

    #[test]
    fn turn_id_has_the_round_once_a_round_began() {
        let mut s = EngineState {
            turn_count: 1,
            ..EngineState::default()
        };
        assert_eq!(s.turn_id("r"), "turn-r-1");
        s.begin_wire_round();
        assert_eq!(s.turn_id("r"), "turn-r-1-1");
        assert_eq!(s.next_block_idx(), 0);
        assert_eq!(s.next_block_idx(), 1);
    }
}
