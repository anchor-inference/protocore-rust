// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ 5e0f073: the engine.
//!
//! [`QueryEngine`] is a handle (`Arc<EngineShared>`); cloning it is the same
//! engine. What the reference keeps as attributes is here as:
//!
//! * the ports — `ArcSwap<Ports>`, read at the point of each call, so an
//!   assignment of `engine.llm` mid-turn is seen by the next call;
//! * the config — `ArcSwap<QueryEngineConfig>`;
//! * the state — one [`state::StateCell`]: the [`state::EngineState`]
//!   behind the engine's lock, the stop flag (`_stop_requested`, an
//!   `asyncio.Event`: flag + waiters) and "a drive is running"
//!   (`_current_turn_task is not None`);
//! * the private attributes of other modules — [`EngineSlots`];
//! * what the host may put on the engine or replace on it — an
//!   [`EngineHost`] (the binding's: `_persist_snapshot` replaced on the
//!   instance, `persist_history_delta` attached, `_current_turn_task`);
//! * what other areas of the crate plug into the turn — [`EngineSeams`].
//!
//! A drive is [`QueryEngine::admit`] (sync, `run`'s admission,
//! `:2018-2091`) and then [`QueryEngine::drive`] (`await
//! _persist_snapshot()`, `driving_turn`, `_query_raw`), or both at once,
//! [`QueryEngine::run`]. The drive runs on whatever task polls it — a tokio
//! task of the binding's runtime, a Rust host's task — and hands its events
//! to its [`DriveScope`] one at a time (lockstep).

pub mod config;
pub mod history;
pub mod live;
pub mod rearm;
pub mod resume;
pub mod snapshot;
pub mod state;
pub mod verification;

use std::sync::Arc;

use arc_swap::{ArcSwap, ArcSwapOption};
use futures::future::BoxFuture;
use serde_json::{Map, Value};

use crate::runtime::usage::TokenUsage;
pub use config::{ConfigError, QueryEngineConfig};
pub use history::AdmissionError;
pub use state::{EngineState, StateCell, StopFlag};

use crate::contracts::interrupt::PendingInterrupt;
use crate::contracts::run_state::RunScopedState;
use crate::contracts::runtime_constants::SharedLoopConstants;
use crate::contracts::tool_registry::ToolVisibilityPolicy;
use crate::contracts::tool_roles::{ToolRole, narrow_tool_capabilities};
use crate::contracts::types::Message;
use crate::exec::cancel::{CancelSignal, Cancelled};
use crate::exec::clock::{Clock, Timer};
use crate::exec::emitter::Closed;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::drive::{CallCx, DriveId, DriveScope, TurnScope};
use crate::ports::engine_view::EngineSlots;
use crate::ports::engine_view::EngineView;
use crate::ports::history::HistorySnapshot;
use crate::ports::prompts::PromptTemplateProvider;
use crate::ports::{HostValue, PortError, PortFuture, Ports};
use crate::runtime::context::manager::{ContextManager, RestoreRow};
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::loop_state::{self, InvalidStateTransition, LoopState};
use crate::runtime::turn_policies::{PolicyStop, TurnPolicyRegistry};

/// How a drive ended when it did not end normally.
#[derive(Clone, Debug, thiserror::Error)]
pub enum TurnError {
    /// A cancellation reached a cancellable await of the drive
    /// (`CancelledError`): no events, no state change after it (§2.4.3).
    #[error("the drive was cancelled")]
    Cancelled,
    /// The consumer closed the stream (`aclose`, `GeneratorExit`).
    #[error("the consumer closed the stream")]
    Closed,
    /// A port raised; the host's exception travels on as itself.
    #[error("{0}")]
    Port(PortError),
    /// `ValueError` of `run()`'s admission.
    #[error("{0}")]
    Admission(#[from] AdmissionError),
    /// `InvalidStateTransitionError`.
    #[error("{0}")]
    InvalidTransition(InvalidStateTransition),
    /// The drive reached a part of the turn no area has built yet. Raised
    /// loudly rather than answered differently.
    #[error("not built yet: {what} (area {area})")]
    Unbuilt {
        /// The area of the port the part belongs to.
        area: &'static str,
        /// What was asked of it.
        what: String,
    },
    /// A native error (a panic of the turn, a broken invariant).
    #[error("{0}")]
    Internal(String),
}

impl TurnError {
    /// The refusal of a part of the turn that is not built natively: `area`, and what it was asked.
    pub fn unbuilt(area: &'static str, what: impl Into<String>) -> Self {
        TurnError::Unbuilt {
            area,
            what: what.into(),
        }
    }

    /// Whether `except Exception` of the reference catches it
    /// (`_query_raw`, `query.py:2346`): not a cancellation, not a close, not
    /// another `BaseException` of the host.
    pub fn is_exception(&self) -> bool {
        match self {
            TurnError::Cancelled | TurnError::Closed => false,
            TurnError::Port(e) => matches!(e, PortError::Exception(_)),
            _ => true,
        }
    }
}

/// A [`TurnError`] that had to travel as a [`PortError`] (through a policy's
/// [`PolicyStop`], a turn-state method, a callable of a policy's seam): the
/// port error carries the original, and reading the port error back as a
/// [`TurnError`] gives the original again. A cancellation stays a
/// cancellation, a close stays a close, an `InvalidStateTransitionError`
/// stays one and only a part not built yet is an `UnbuiltError`.
#[derive(Debug)]
struct CarriedTurnError(TurnError);

/// The class chain of `InvalidStateTransitionError` (`loop_state.py:98`, a
/// `ValueError`).
pub const INVALID_STATE_TRANSITION_ERROR: [&str; 4] = [
    "protocore.runtime.loop_state.InvalidStateTransitionError",
    "builtins.ValueError",
    "builtins.Exception",
    "builtins.BaseException",
];

fn carrying(port: PortError, original: TurnError) -> PortError {
    let carried: Arc<dyn std::any::Any + Send + Sync> = Arc::new(CarriedTurnError(original));
    match port {
        PortError::Cancelled(raised) => PortError::Cancelled(raised.with_native(carried)),
        PortError::Exception(raised) => PortError::Exception(raised.with_native(carried)),
        PortError::Base(raised) => PortError::Base(raised.with_native(carried)),
    }
}

impl From<TurnError> for PortError {
    /// The one reading of a turn's error as a port error. A port error goes
    /// on as itself; everything else is the exception the reference raises
    /// there, carrying the original so it is read back unchanged.
    fn from(e: TurnError) -> Self {
        let port = match &e {
            TurnError::Port(port) => return port.clone(),
            TurnError::Cancelled => PortError::cancelled(),
            TurnError::Closed => PortError::Base(crate::ports::Raised::new(
                ["builtins.GeneratorExit", "builtins.BaseException"],
                "the event consumer closed the stream",
            )),
            TurnError::Admission(AdmissionError::PreconditionIndex) => {
                crate::runtime::run_tool_preconditions::IndexOutOfRange.into()
            }
            TurnError::Admission(error) => PortError::exception(
                ["builtins.ValueError", "builtins.Exception"],
                error.to_string(),
            ),
            TurnError::InvalidTransition(error) => {
                PortError::exception(INVALID_STATE_TRANSITION_ERROR, error.to_string())
            }
            TurnError::Unbuilt { area, what } => unbuilt_port_error(area, what),
            TurnError::Internal(text) => PortError::exception(
                ["builtins.RuntimeError", "builtins.Exception"],
                text.clone(),
            ),
        };
        carrying(port, e)
    }
}

impl From<TurnError> for PolicyStop {
    /// What a turn's error is to a policy: a close stops it as a close, and
    /// every other error is the port error it raises.
    fn from(e: TurnError) -> Self {
        match e {
            TurnError::Closed => PolicyStop::Closed,
            other => PolicyStop::Port(other.into()),
        }
    }
}

impl From<PortError> for TurnError {
    fn from(e: PortError) -> Self {
        if let Some(CarriedTurnError(original)) = e
            .raised()
            .native()
            .and_then(|native| native.downcast_ref::<CarriedTurnError>())
        {
            return original.clone();
        }
        TurnError::Port(e)
    }
}

impl From<Cancelled> for TurnError {
    fn from(_: Cancelled) -> Self {
        TurnError::Cancelled
    }
}

impl From<Closed> for TurnError {
    fn from(_: Closed) -> Self {
        TurnError::Closed
    }
}

impl From<PolicyStop> for TurnError {
    fn from(e: PolicyStop) -> Self {
        match e {
            PolicyStop::Closed => TurnError::Closed,
            PolicyStop::Port(p) => p.into(),
        }
    }
}

impl From<InvalidStateTransition> for TurnError {
    fn from(e: InvalidStateTransition) -> Self {
        TurnError::InvalidTransition(e)
    }
}

/// What the host may put on the engine or replace on it. The crate asks;
/// the binding answers from the instance (its mask of host attributes).
/// Every method has the answer of an engine the host left alone.
pub trait EngineHost: Send + Sync {
    /// Whether the host set (or replaced) the attribute `name` on the
    /// instance — `getattr(engine, name, None) is not None` where the
    /// reference asks (`persist_history_delta`, `persist_session_history`,
    /// …).
    fn has_attr(&self, name: &str) -> bool {
        let _ = name;
        false
    }

    /// `await engine.<name>(*args)` of an attribute `has_attr` reported.
    /// The arguments are JSON values; the result is the host's object.
    fn call_attr<'a>(
        &'a self,
        cx: &CallCx,
        name: &str,
        args: Vec<Value>,
    ) -> PortFuture<'a, HostValue> {
        let _ = (cx, args);
        crate::ports::ready(Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            format!("'QueryEngine' object has no attribute '{name}'"),
        )))
    }

    /// `await engine.<name>(engine)` of an attribute `has_attr` reported:
    /// a seam the host put on the instance that takes the engine itself
    /// (`reload_live_control`, `persist_live_control`, `query.py:1585-1600`).
    fn call_attr_with_engine<'a>(&'a self, cx: &CallCx, name: &str) -> PortFuture<'a, HostValue> {
        let _ = cx;
        crate::ports::ready(Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            format!("'QueryEngine' object has no attribute '{name}'"),
        )))
    }

    /// `bool(engine.<name>())` of a sync method `has_attr` reported: a seam
    /// the pin's turn calls on the instance (`engine.needs_compaction()`,
    /// `query.py:2531-2533`).
    fn call_attr_truthy(&self, cx: &CallCx, name: &str) -> Result<bool, PortError> {
        let _ = cx;
        Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            format!("'QueryEngine' object has no attribute '{name}'"),
        ))
    }

    /// `engine.<name>(engine)` of a sync method `has_attr` reported, its
    /// return value dropped (`persist_correctness`, `correctness_bind.py:16`).
    fn call_with_engine_sync(&self, cx: &CallCx, name: &str) -> Result<(), PortError> {
        let _ = cx;
        Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            format!("'QueryEngine' object has no attribute '{name}'"),
        ))
    }

    /// `_rule_file_tuples(engine)` else `engine.list_rule_files()` (awaited
    /// when it answers an awaitable), each item `(str(item[0]),
    /// str(item[1]))`, and `_rule_project_roots(engine)`
    /// (`query.py:1371-1404`).
    fn host_rule_files<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, HostRuleFiles> {
        let _ = cx;
        crate::ports::ready(Ok((Vec::new(), Vec::new())))
    }

    /// `_rule_file_tuples(engine)` and `_rule_project_roots(engine)`
    /// (`query.py:1371-1384`): the host's `rule_files` only, read sync.
    fn host_rule_file_tuples(&self, cx: &CallCx) -> Result<HostRuleFiles, PortError> {
        let _ = cx;
        Ok((Vec::new(), Vec::new()))
    }

    /// Whether `protocore.runtime.request_budget.estimate_request_prompt_tokens`
    /// was replaced (the reference's fit looks it up in its module at every
    /// request): settled once, when the turn opens.
    fn host_request_estimate(&self) -> bool {
        false
    }

    /// `estimate_request_prompt_tokens(request, engine.config.rc)` of the
    /// host's replacement.
    fn host_estimate_request_prompt_tokens(
        &self,
        cx: &CallCx,
        request: &crate::contracts::llm::LLMRequest,
    ) -> Result<i64, PortError> {
        let _ = (cx, request);
        Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            "estimate_request_prompt_tokens is not replaced",
        ))
    }

    /// Whether `protocore.runtime.correctness_bind.fire_lifecycle` was
    /// replaced (the reference's turn imports it at every coordinate):
    /// settled once, when the turn opens.
    fn host_lifecycle(&self) -> bool {
        false
    }

    /// `await fire_lifecycle(engine, point, payload)` of the host's
    /// replacement: the outcome and the event to yield.
    fn host_fire_lifecycle<'a>(
        &'a self,
        cx: &CallCx,
        point: crate::contracts::types::HookEvent,
        payload: Map<String, Value>,
    ) -> PortFuture<
        'a,
        (
            crate::contracts::middleware::LifecycleOutcome,
            Option<crate::runtime::events::envelope::TurnEvent>,
        ),
    > {
        let _ = (cx, point, payload);
        crate::ports::ready(Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            "fire_lifecycle is not replaced",
        )))
    }

    /// Whether the turn reaches compaction through the host's manager: a
    /// method of `engine.context_manager` replaced on the instance or the
    /// class (or redefined by a subclass), or a tier of the manager's module
    /// replaced. Settled once, when the turn opens; `false` keeps every pass
    /// native.
    fn host_manager(&self) -> bool {
        false
    }

    /// `await engine.context_manager.force_compaction(...)` (`force`) or
    /// `run_compaction(...)` with the reference's keywords over the engine's
    /// own history and compaction state (`query.py:2988-3001`,
    /// `:6074-6087`). The attempt, or the exhaustion's message and cause.
    fn host_compaction_pass<'a>(
        &'a self,
        cx: &CallCx,
        call: HostPassCall,
    ) -> PortFuture<'a, HostPassOutcome> {
        let _ = (cx, call);
        crate::ports::ready(Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            "'QueryEngine' object has no attribute 'context_manager'",
        )))
    }

    /// `engine.context_manager.has_proactive_work(engine.history,
    /// engine.compaction_state, force=..., protect_tail_from_index=...,
    /// llm_tiers=...)` (`query.py:2836`).
    fn host_has_proactive_work(
        &self,
        cx: &CallCx,
        force: bool,
        protect_tail_from_index: Option<i64>,
        llm_tiers: bool,
    ) -> Result<bool, PortError> {
        let _ = (cx, force, protect_tail_from_index, llm_tiers);
        Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            "'QueryEngine' object has no attribute 'context_manager'",
        ))
    }

    /// Whether the turn's context is built by the host: `build_context` of
    /// `engine.context_manager` replaced on the instance or the class (or
    /// redefined by a subclass), which the reference's turn calls for every
    /// request (`query.py:2713`, `:2759`, `:4967`, `:6573`). Settled once,
    /// when the turn opens; `false` builds every context natively.
    fn host_build_context(&self) -> bool {
        false
    }

    /// `engine.context_manager.build_context(history=..., tools=...,
    /// system_prompt_sections=engine.config.system_prompt_sections,
    /// skill_index_block=..., skills_loaded=engine._skill_loaded_bundles)` of
    /// the host's replacement, and what the bundle it returned holds.
    fn host_build_context_call(
        &self,
        cx: &CallCx,
        call: HostBuildContext,
    ) -> Result<HostContextBundle, PortError> {
        let _ = (cx, call);
        Err(PortError::exception(
            ["builtins.AttributeError", "builtins.Exception"],
            "'QueryEngine' object has no attribute 'context_manager'",
        ))
    }

    /// `persist_history(engine)` (`runtime/history_persist.py:309`) when the
    /// host attached a session history store (`persist_history_delta` or
    /// `persist_session_history` on the engine, `has_attr`): the host
    /// compares its message objects against the marker and hands the store
    /// the delta. `None` when the host has no such store.
    fn persist_history(&self, cx: &CallCx) -> Option<Result<(), PortError>> {
        let _ = cx;
        None
    }

    /// `await self._persist_snapshot()` when the host replaced the method on
    /// the instance or the class (a test double that intercepts it); `None`
    /// runs the native one.
    fn persist_snapshot<'a>(&'a self, cx: &CallCx) -> Option<PortFuture<'a, ()>> {
        let _ = cx;
        None
    }

    /// The objects of the core's policy set (`_CORE_TURN_POLICIES`) the host
    /// has changed since they were built: a turn runs these as the host's
    /// policies, in the place of the core's of the same name, as the pin's
    /// turn runs the very objects the set holds. Empty - and answered
    /// without taking the host's lock - while none is changed.
    fn modified_core_policies(
        &self,
    ) -> Result<Vec<Arc<dyn crate::ports::policy::TurnPolicy>>, PortError> {
        Ok(Vec::new())
    }

    /// `await engine.persist_snapshot()` when the host replaced the public
    /// method on the instance (a test double that watches what a policy asks
    /// the engine to write); `None` runs the native one. The driver's own
    /// writes go through `_persist_snapshot` and never ask this.
    fn policy_persist_snapshot<'a>(&'a self, cx: &CallCx) -> Option<PortFuture<'a, ()>> {
        let _ = cx;
        None
    }

    /// The turn moved the engine onto another provider
    /// (`_advance_provider_chain`, `query.py:3306-3307`): `engine.llm =
    /// chain.current()` and, when a name is given, `engine.config =
    /// replace(engine.config, model_name=...)`. The native engine has
    /// already swapped its own port and config; the host brings the objects
    /// it keeps for the same attributes along.
    fn provider_replaced(
        &self,
        llm: &Arc<dyn crate::ports::llm::LlmProvider>,
        model_name: Option<&str>,
    ) {
        let _ = (llm, model_name);
    }

    /// The engine learned a token-estimate factor
    /// (`set_token_estimate_calibration`, `:4451`): the native config already
    /// carries it; the host brings the config object it keeps along
    /// (`self.config = replace(self.config, rc=...)`), so the next turn,
    /// which reads the host's config again, starts from what was learned.
    fn calibration_changed(&self, factor: f64) {
        let _ = factor;
    }

    /// `driving_turn` entered (`query_engine.py:2137`):
    /// `self._current_turn_task = asyncio.current_task()` — on the task
    /// that consumes the drive.
    fn enter_drive(&self, cx: &CallCx) -> Result<(), PortError> {
        let _ = cx;
        Ok(())
    }

    /// The first statement of `driving_turn.finally` (`:2141`):
    /// `self._current_turn_task = None`.
    fn leave_drive(&self, cx: &CallCx) {
        let _ = cx;
    }
}

/// `engine.snapshot()` (`query_engine.py:3164`), which the resume area
/// ports: the JSON the native `_persist_snapshot` emits.
pub trait SnapshotSource: Send + Sync {
    /// The snapshot of `engine`, as JSON.
    fn snapshot(&self, engine: &QueryEngine) -> Result<Value, TurnError>;

    /// [`snapshot`](Self::snapshot) with the drive's witness, for a
    /// snapshot that reads ports (`background_pool.list`,
    /// `provider_chain.current_model_name`). The turn calls this one.
    fn snapshot_with(&self, cx: &CallCx, engine: &QueryEngine) -> Result<Value, TurnError> {
        let _ = cx;
        self.snapshot(engine)
    }

    /// [`snapshot`](Self::snapshot) outside a drive with what reads a port
    /// (the pool's unfinished commands, the chain's rung) read by the caller
    /// off the host's objects. By default the reads are not used.
    fn snapshot_host_reads(
        &self,
        engine: &QueryEngine,
        reads: &crate::runtime::query_engine::snapshot::HostReads,
    ) -> Result<Value, TurnError> {
        let _ = reads;
        self.snapshot(engine)
    }

    /// [`snapshot`](Self::snapshot) or, with `reads`,
    /// [`snapshot_host_reads`](Self::snapshot_host_reads), its history
    /// possibly held shared and dumped when the payload is read. By default
    /// the payload is built whole.
    fn snapshot_outside_a_drive(
        &self,
        engine: &QueryEngine,
        reads: Option<&crate::runtime::query_engine::snapshot::HostReads>,
    ) -> Result<crate::ports::snapshot::SharedSnapshot, TurnError> {
        let built = match reads {
            Some(reads) => self.snapshot_host_reads(engine, reads)?,
            None => self.snapshot(engine)?,
        };
        match built {
            Value::Object(payload) => Ok(crate::ports::snapshot::SharedSnapshot::ready(payload)),
            other => Err(TurnError::Internal(format!(
                "a snapshot is a mapping, not {}",
                crate::json_utils::marker::text(&other)
            ))),
        }
    }

    /// [`snapshot_with`](Self::snapshot_with), its history possibly held
    /// shared and dumped when the payload is read
    /// ([`SharedSnapshot`](crate::ports::snapshot::SharedSnapshot)). By
    /// default the payload is built whole.
    fn snapshot_shared(
        &self,
        cx: &CallCx,
        engine: &QueryEngine,
    ) -> Result<crate::ports::snapshot::SharedSnapshot, TurnError> {
        match self.snapshot_with(cx, engine)? {
            Value::Object(payload) => Ok(crate::ports::snapshot::SharedSnapshot::ready(payload)),
            other => Err(TurnError::Internal(format!(
                "a snapshot is a mapping, not {}",
                crate::json_utils::marker::text(&other)
            ))),
        }
    }
}

/// What other areas of the crate plug into the turn. An empty seam is a
/// part not built yet: the drive raises [`TurnError::Unbuilt`] when it
/// needs it, never answers differently.
#[derive(Clone, Default)]
pub struct EngineSeams {
    /// `engine.snapshot()` (resume area).
    pub snapshot: Option<Arc<dyn SnapshotSource>>,
    /// `_CORE_TURN_POLICIES` (`query.py:13710`): the core's own policy set,
    /// which `_effective_policies` (`query.py:1003`) merges the engine's
    /// `turn_policies` into by name.
    pub core_policies: Option<Arc<TurnPolicyRegistry>>,
}

/// The drive running on the engine now, for a Rust host's `stop()`.
struct ActiveDrive {
    id: DriveId,
    scope: Arc<dyn DriveScope>,
}

/// The engine: everything one `QueryEngine` instance holds.
pub struct EngineShared {
    ports: Arc<ArcSwap<Ports>>,
    config: ArcSwap<QueryEngineConfig>,
    cell: StateCell,
    slots: EngineSlots,
    run_state: ArcSwap<RunScopedState>,
    host: ArcSwapOption<Box<dyn EngineHost>>,
    seams: ArcSwap<EngineSeams>,
    clock: ArcSwap<Box<dyn Clock>>,
    timer: Arc<EngineTimer>,
    active: LevelLock<Option<ActiveDrive>>,
    /// `self.context_manager` (`query_engine.py:1838`).
    context_manager: ArcSwap<ContextManager>,
    /// The lists the turn assigns afresh, for a host that holds the old one.
    replaced: LevelLock<ReplacedLists>,
}

/// One list the reference's turn assigns afresh rather than changes in
/// place (`engine.usage_rows = append_usage(...)`, `correctness_bind.py:35`;
/// `engine._steer_queue = remaining_dicts`, `query.py:1621`, and the
/// live-control functions). A host that holds the old list keeps a list the
/// engine no longer has: `watched` says a binding handed such a list out,
/// and the first replacement after that keeps the old items in `before`
/// for it and moves `epoch`.
#[derive(Debug)]
#[non_exhaustive]
pub struct Replaced<T> {
    /// Whether a host holds the list and so must see its replacement.
    pub watched: bool,
    /// How many times the list was replaced.
    pub epoch: u64,
    /// The list as it stood before the last replacement, kept for that host.
    pub before: Option<Vec<T>>,
}

impl<T> Default for Replaced<T> {
    fn default() -> Self {
        Self {
            watched: false,
            epoch: 0,
            before: None,
        }
    }
}

impl<T> Replaced<T> {
    /// The list was assigned afresh; `old` is what it held.
    pub fn note(&mut self, old: impl FnOnce() -> Vec<T>) {
        if self.watched {
            self.watched = false;
            self.epoch += 1;
            if self.before.is_none() {
                self.before = Some(old());
            }
        }
    }
}

/// The lists the turn assigns afresh ([`Replaced`]).
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ReplacedLists {
    /// The usage rows.
    pub usage_rows: Replaced<crate::runtime::usage_ledger::UsageRow>,
    /// The steer queue.
    pub steer_queue: Replaced<crate::runtime::live_control::QueueEntry>,
    /// The follow-up queue.
    pub follow_up_queue: Replaced<crate::runtime::live_control::QueueEntry>,
}

/// `QueryEngine` (`query_engine.py:907`): a handle; clones are the same
/// engine.
#[derive(Clone)]
pub struct QueryEngine(Arc<EngineShared>);

/// A run admitted by [`QueryEngine::admit`]: `run()` up to its first await.
#[derive(Debug)]
#[must_use = "an admitted run does nothing until it is driven"]
pub struct Admitted {
    _private: (),
}

impl QueryEngine {
    /// `QueryEngine(config=…, llm_provider=…, …)` (`:1130`): the config is
    /// validated (`__post_init__`) unless it already was.
    pub fn new(mut config: QueryEngineConfig, ports: Ports) -> Result<Self, ConfigError> {
        config.validate()?;
        let timers = Arc::new(EngineTimer(ArcSwap::from_pointee(Box::new(
            crate::exec::clock::TokioTimer::new(),
        )
            as Box<dyn Timer>)));
        let context_manager = initial_context_manager(&config, &ports, timers.clone());
        let initial = EngineState {
            token_estimate_calibration_baseline: config.rc.token_estimate_calibration,
            token_estimate_calibration_model: config.model_name.clone(),
            deferral: crate::runtime::tool_deferral::DeferralState {
                tool_rules_mark: crate::runtime::tool_deferral::tool_rules_mark(
                    &crate::runtime::tool_deferral::tool_rules_scope(
                        &config.tenant_id,
                        config.tool_rules_session_id.as_deref(),
                    ),
                    &config.tool_rules_mark_key,
                ),
                // What the seed loaded, announced beside the first
                // advertisement (`:1853-1855`), and the groups the host
                // seeded whole, loaded at the first surface build (`:1860`).
                seeded_tool_names: if config.discovered_tools.is_empty() {
                    Vec::new()
                } else {
                    context_manager.discovered_tool_names()
                },
                pending_seed_tool_groups: config.loaded_tool_groups.clone(),
                ..Default::default()
            },
            // `frozenset(str(i) for i in config.trimmed_tool_result_ids)`
            // (`:1541`).
            trimmed_tool_result_ids: config.trimmed_tool_result_ids.iter().cloned().collect(),
            ..EngineState::default()
        };
        Ok(Self(Arc::new(EngineShared {
            context_manager: ArcSwap::from_pointee(context_manager),
            ports: Arc::new(ArcSwap::from_pointee(ports)),
            config: ArcSwap::from_pointee(config),
            cell: StateCell::new(initial),
            slots: EngineSlots::new(),
            run_state: ArcSwap::from_pointee(RunScopedState::default()),
            host: ArcSwapOption::empty(),
            seams: ArcSwap::from_pointee(EngineSeams::default()),
            clock: ArcSwap::from_pointee(Box::new(crate::exec::clock::SystemClock)),
            timer: timers,
            active: LevelLock::new(Level::Cell, None),
            replaced: LevelLock::new(Level::Cell, ReplacedLists::default()),
        })))
    }

    /// The record of the lists the turn assigns afresh ([`ReplacedLists`]).
    /// Never taken under the engine's state lock.
    pub fn replaced_lists<R>(&self, f: impl FnOnce(&mut ReplacedLists) -> R) -> R {
        self.0.replaced.with(f)
    }

    /// `engine.usage_rows = rows`: the list assigned afresh.
    pub fn replace_usage_rows(&self, rows: Vec<crate::runtime::usage_ledger::UsageRow>) {
        let old = self.with_state_host(|s| std::mem::replace(&mut s.usage_rows, rows));
        self.replaced_lists(|r| r.usage_rows.note(|| old));
    }

    /// The live-control queues after `f` changed them, each one `f`
    /// changed (or both, when `both` says so of what `f` answered) noted
    /// as assigned afresh, as the reference's functions assign
    /// `engine._steer_queue` and `engine._follow_up_queue`.
    pub fn replace_live_queues<R>(
        &self,
        both: impl FnOnce(&R) -> bool,
        f: impl FnOnce(&mut crate::runtime::live_control::LiveQueues) -> R,
    ) -> R {
        // The host may hold a queue as a list of its own: looked at first
        // (`look_before_history`).
        let _ = self.fresh();
        let (out, steer, follow_up) = self.with_state_host(|s| {
            let (steer, follow_up) = (s.live_queues.steer.clone(), s.live_queues.follow_up.clone());
            let out = f(&mut s.live_queues);
            let always = both(&out);
            let steer = (always || s.live_queues.steer != steer).then_some(steer);
            let follow_up = (always || s.live_queues.follow_up != follow_up).then_some(follow_up);
            (out, steer, follow_up)
        });
        if steer.is_some() || follow_up.is_some() {
            self.replaced_lists(|r| {
                if let Some(old) = steer {
                    r.steer_queue.note(|| old);
                }
                if let Some(old) = follow_up {
                    r.follow_up_queue.note(|| old);
                }
            });
        }
        out
    }

    /// `engine.context_manager`: the run's manager, its discovered tools and
    /// its estimate cache.
    pub fn context_manager(&self) -> Arc<ContextManager> {
        self.0.context_manager.load_full()
    }

    /// `engine.context_manager = manager` (a host's replacement).
    pub fn set_context_manager(&self, manager: Arc<ContextManager>) {
        self.0.context_manager.store(manager);
    }

    /// The engine's shared parts.
    pub fn shared(&self) -> &Arc<EngineShared> {
        &self.0
    }

    /// The engine whose shared parts these are.
    pub fn from_shared(shared: Arc<EngineShared>) -> Self {
        Self(shared)
    }

    /// Whether two handles are the same engine (`is`).
    pub fn same(&self, other: &QueryEngine) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    // --- collaborators -------------------------------------------------

    /// The ports, shared with every drive's [`CallCx`].
    pub fn ports_cell(&self) -> &Arc<ArcSwap<Ports>> {
        &self.0.ports
    }

    /// The ports as they are now.
    pub fn ports(&self) -> Arc<Ports> {
        self.0.ports.load_full()
    }

    /// Replace the ports (`engine.llm = …` and the like).
    pub fn set_ports(&self, ports: Ports) {
        self.0.ports.store(Arc::new(ports));
    }

    /// `engine.llm = provider`, and with a model name `engine.config =
    /// replace(engine.config, model_name=...)` (`_advance_provider_chain`,
    /// `query.py:3306-3307`). Each is one atomic read-modify-write of its
    /// cell (`rcu`): a drive in progress sees the new provider at its next
    /// `cx.ports().llm` and the new name at its next `config()`, and the other
    /// ports, or a config assigned meanwhile, are kept. No lock, nothing held
    /// across an await. A request already in flight finishes on the provider
    /// it was started on.
    pub fn replace_llm(
        &self,
        llm: Arc<dyn crate::ports::llm::LlmProvider>,
        model_name: Option<&str>,
    ) {
        self.0.ports.rcu(|ports| {
            let mut next = Ports::clone(ports);
            next.llm = llm.clone();
            next
        });
        if let Some(model_name) = model_name {
            self.0.config.rcu(|config| {
                let mut next = QueryEngineConfig::clone(config);
                next.model_name = model_name.to_string();
                next
            });
        }
        if let Some(host) = self.host() {
            host.provider_replaced(&llm, model_name);
        }
    }

    /// The engine's configuration.
    pub fn config(&self) -> Arc<QueryEngineConfig> {
        self.0.config.load_full()
    }

    /// `engine.config = …` (the reference allows it; the turn reads the
    /// config at the point of use).
    pub fn set_config(&self, config: QueryEngineConfig) {
        self.0.config.store(Arc::new(config));
    }

    /// `engine.rc` (`:2361`): the same object as `config.rc`.
    pub fn rc(&self) -> SharedLoopConstants {
        self.0.config.load().rc.clone()
    }

    /// Install the host's side of the engine.
    pub fn set_host(&self, host: Box<dyn EngineHost>) {
        self.0.host.store(Some(Arc::new(host)));
    }

    /// The host's side of the engine, when one is installed.
    pub fn host(&self) -> Option<Arc<Box<dyn EngineHost>>> {
        self.0.host.load_full()
    }

    /// The engine's seams.
    pub fn seams(&self) -> Arc<EngineSeams> {
        self.0.seams.load_full()
    }

    /// Replace the engine's seams.
    pub fn set_seams(&self, seams: EngineSeams) {
        self.0.seams.store(Arc::new(seams));
    }

    /// `time.monotonic()` / `time.time()` as the engine reads them: the
    /// binding installs one that reads the host's (patchable) functions.
    pub fn clock(&self) -> Arc<Box<dyn Clock>> {
        self.0.clock.load_full()
    }

    /// Replace the engine's clock.
    pub fn set_clock(&self, clock: Box<dyn Clock>) {
        self.0.clock.store(Arc::new(clock));
    }

    /// The event loop's time and timers as the turn's waits read them
    /// (`asyncio.wait_for` measures `loop.time()`): tokio's clock unless the
    /// host installs its loop's.
    pub fn timer(&self) -> Arc<Box<dyn Timer>> {
        self.0.timer.0.load_full()
    }

    /// Replace the loop's clock; what holds the engine's timer (the
    /// summariser ladder's deadline) follows.
    pub fn set_timer(&self, timer: Box<dyn Timer>) {
        self.0.timer.0.store(Arc::new(timer));
    }

    /// The values each module keeps on the engine.
    pub fn slots(&self) -> &EngineSlots {
        &self.0.slots
    }

    // --- state -----------------------------------------------------------

    /// The engine's state.
    pub fn cell(&self) -> &StateCell {
        &self.0.cell
    }

    /// Run `f` on the state with a drive's witness (no port call inside).
    pub fn with_state<R>(&self, cx: &mut CallCx, f: impl FnOnce(&mut EngineState) -> R) -> R {
        self.0.cell.with_state(cx, f)
    }

    /// The host's side: a property read or written, no port called.
    pub fn with_state_host<R>(&self, f: impl FnOnce(&mut EngineState) -> R) -> R {
        self.0.cell.with_state_host(f)
    }

    /// `engine.history`: shared, not copied. The messages the host may
    /// have changed in place are looked at first ([`Self::fresh`]).
    pub fn history(&self) -> HistorySnapshot {
        self.0.cell.history()
    }

    /// How many messages the history holds: a look changes none of that,
    /// so none is made.
    pub fn history_len(&self) -> usize {
        self.with_state_host(|s| s.history.len())
    }

    /// [`state::LiveHistory::dropped`] of the history now: moves when a
    /// replacement left out a message the history held.
    pub fn history_dropped(&self) -> u64 {
        self.with_state_host(|s| s.history.dropped())
    }

    /// The history as [`Self::history`] reads it, and how many times it
    /// was replaced by anything but a look ([`state::LiveHistory::replaced`]):
    /// what a reader that keeps the list across code of the host compares
    /// to take in the changes made in place meanwhile
    /// ([`Self::changed_in_place`]).
    pub fn history_kept(&self) -> (HistorySnapshot, u64) {
        let fresh = self.fresh();
        self.with_state_host(|s| (s.history.read(&fresh).clone(), s.history.replaced()))
    }

    /// The messages of `kept` (read with [`Self::history_kept`], whose
    /// count was `replaced`) that the host changed in place since, each
    /// with the message that stands in its place now. Empty when nothing
    /// changed, or when the history was replaced meanwhile: the reference
    /// then reads the objects of the list it kept, and only a change made
    /// in place to those reaches it, which the places no longer tell.
    pub fn changed_in_place(
        &self,
        kept: &HistorySnapshot,
        replaced: u64,
    ) -> Vec<(Arc<Message>, Arc<Message>)> {
        let (now, now_replaced) = self.history_kept();
        if now_replaced != replaced || now.ptr_eq(kept) {
            return Vec::new();
        }
        kept.iter_shared()
            .zip(now.iter_shared())
            .filter(|(old, new)| !Arc::ptr_eq(old, new))
            .map(|(old, new)| (old.clone(), new.clone()))
            .collect()
    }

    /// Look at the messages the host may have changed in place, and the
    /// proof a read of the history under the engine's lock takes
    /// (`s.history.read(&fresh)`). Called before the lock, never under it.
    pub fn fresh(&self) -> state::HistoryFresh {
        self.0.cell.fresh()
    }

    /// Have `look` run before every read of the history
    /// ([`state::StateCell::look_before_history`]).
    pub fn look_before_history(&self, look: Arc<dyn Fn() + Send + Sync>) {
        self.0.cell.look_before_history(look);
    }

    /// Have `read` run every placement out of the live-control queues
    /// ([`state::StateCell::read_queues_with`]).
    pub fn read_queues_with(&self, read: state::QueueRead) {
        self.0.cell.read_queues_with(read);
    }

    /// Run `f`, a placement out of the live-control queues, where the
    /// host's own lists of them can no longer change under it
    /// ([`state::StateCell::read_queues`]).
    pub fn read_queues<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> T {
        self.0.cell.read_queues(f)
    }

    /// `engine.history = …`. The history is sized as it is set, so the
    /// turn pays only for what it appends itself.
    pub fn set_history(&self, history: HistorySnapshot) {
        self.with_state_host(|s| s.history.set(history.clone()));
        self.estimate_history(&history);
    }

    /// `engine.state`.
    pub fn state(&self) -> LoopState {
        self.0.cell.loop_state()
    }

    /// `engine.turn_count`.
    pub fn turn_count(&self) -> i64 {
        self.with_state_host(|s| s.turn_count)
    }

    /// The run's token usage so far.
    pub fn total_usage(&self) -> TokenUsage {
        self.with_state_host(|s| s.total_usage)
    }

    /// `engine.is_terminal` (`:4469`).
    pub fn is_terminal(&self) -> bool {
        loop_state::is_terminal(self.state())
    }

    /// `engine.refused_tool_calls_count` (`:2468`): how many calls the
    /// wind-down turned away in this run, kept apart from the tool-error
    /// count - a withdrawn tool did not fail.
    pub fn refused_tool_calls_count(&self) -> usize {
        self.with_state_host(|s| s.refused_tool_call_ids.len())
    }

    /// `engine.has_final_answer` (`:2441`).
    pub fn has_final_answer(&self) -> bool {
        history::run_has_final_answer(&self.history())
    }

    /// `engine.latest_user_message` (`:4320`).
    pub fn latest_user_message(&self) -> Option<Arc<Message>> {
        history::latest_user_message(&self.history())
    }

    /// `engine.turn_id()` (`:2713`).
    pub fn turn_id(&self) -> String {
        let run_id = self.config().run_id.clone();
        self.with_state_host(|s| s.turn_id(&run_id))
    }

    /// `engine.effective_model_name` (`:4327`).
    pub fn effective_model_name(&self) -> String {
        let live = self.with_state_host(|s| s.live_model_name.clone());
        match live {
            Some(name) if !name.is_empty() => name,
            _ => self.config().model_name.clone(),
        }
    }

    /// `engine.pending_interrupts` (`:2824`).
    pub fn pending_interrupts(&self) -> Vec<PendingInterrupt> {
        self.with_state_host(|s| s.pending_interrupts.clone())
    }

    /// `transition_to(new_state)` (`:2697`) on a state already locked.
    pub fn transition_in(state: &mut EngineState, new_state: LoopState) -> Result<(), TurnError> {
        loop_state::assert_transition(state.state, new_state)?;
        loop_state::assert_awaiting_is_witnessed(new_state, state.pending_interrupts.len() as i64)
            .map_err(|e| TurnError::Internal(e.to_string()))?;
        state.state = new_state;
        // `reset_reasoning_recovery()` on a terminal state is
        // `transition_to`'s: the overrides are a slot of the recovery area.
        Ok(())
    }

    /// `transition_to(new_state)` from the host's side; a terminal state
    /// resets the reasoning recovery (`:2710-2711`).
    pub fn transition_to(&self, new_state: LoopState) -> Result<(), TurnError> {
        self.with_state_host(|s| Self::transition_in(s, new_state))?;
        if loop_state::is_terminal(new_state) {
            crate::runtime::query::recovery::reset_reasoning_recovery(self);
        }
        Ok(())
    }

    // --- stop ------------------------------------------------------------

    /// `engine.stop_requested` (`:2357`).
    pub fn stop_requested(&self) -> bool {
        self.0.cell.stop.is_set()
    }

    /// `_stop_requested` itself.
    pub fn stop_flag(&self) -> &StopFlag {
        &self.0.cell.stop
    }

    /// Whether a drive is in `driving_turn` (`_current_turn_task is not
    /// None`).
    pub fn drive_active(&self) -> bool {
        self.0.cell.drive_active()
    }

    /// `stop()` (`query_engine.py:2333-2354`) for a Rust host: the flag,
    /// and — unless called from the drive's own code ([`TurnScope`]) — one
    /// cancellation request on the running drive. The binding implements
    /// `stop()` itself with `task.cancel()` on `_current_turn_task`.
    pub fn stop(&self) {
        self.0.cell.stop.set();
        let target = self
            .0
            .active
            .with(|a| a.as_ref().map(|a| (a.id, a.scope.clone())));
        let Some((id, scope)) = target else {
            return;
        };
        if TurnScope::current() == Some(id) {
            return;
        }
        scope.cancel().request();
    }

    // --- a run -----------------------------------------------------------

    /// `run(initial_message)` up to its first await (`:2018-2091`), on the
    /// caller's thread: the continuation check, the append, the turn count,
    /// the per-turn reset with the carried forcing, the run clock.
    pub fn admit(&self, initial_message: Option<Message>) -> Result<Admitted, AdmissionError> {
        self.admit_shared(initial_message.map(Arc::new))
    }

    /// [`admit`](Self::admit) of a message the caller shares: the history
    /// holds that very allocation (`self.history.append(initial_message)`
    /// appends the caller's object), so a host that keeps the message
    /// reads the one the history and the provider's request hold.
    pub fn admit_shared(
        &self,
        initial_message: Option<Arc<Message>>,
    ) -> Result<Admitted, AdmissionError> {
        // Read before the state lock: a clock may read the host's
        // `time.monotonic()` / `time.time()`, which takes the GIL.
        let clock = self.clock();
        let (now_monotonic, now_epoch) = (clock.monotonic(), clock.time());
        let fresh = self.fresh();
        // A tool result the caller brings (the answer to a question the run
        // parked on) is folded into the run's precondition progress as the
        // history will be once it is appended (`observe_injected_result_message`,
        // `:2041`), before the turn is counted. The fold runs first, outside
        // the state's lock (it takes the engine's slots and reads the
        // history, locks of the same level); the append, the turn count and
        // the per-turn reset then share one hold, so nothing sees the message
        // in the history at the old count. An `IndexError` of the fold still
        // leaves the message in the history and the turn uncounted, as the
        // reference does.
        let continuation = initial_message.is_none();
        let folded = match initial_message
            .as_ref()
            .filter(|m| m.role == crate::contracts::types::MessageRole::Tool)
        {
            Some(injected) => {
                crate::runtime::run_tool_preconditions::observe_injected_result_before_append(
                    self, injected,
                )
            }
            None => Ok(()),
        };
        let admitted = self.with_state_host(|s| {
            match initial_message {
                None => history::check_continuation(s.history.read(&fresh))?,
                Some(message) => s.history.push(message),
            }
            if folded.is_err() {
                return Err(AdmissionError::PreconditionIndex);
            }
            // Every way in (a setter, a resume) holds the count to
            // `±(2**53 - 1)`, so the step stays far below `i64::MAX`; the
            // saturation only makes a broken invariant a wrong count, never a
            // panic.
            s.turn_count = s.turn_count.saturating_add(1);
            let carried = continuation.then(|| rearm::take_forcing(s));
            rearm::reset_per_turn_state(s);
            if let Some(carried) = carried {
                rearm::restore_forcing(s, carried);
            }
            if s.run_started_monotonic == 0.0 {
                s.run_started_monotonic = now_monotonic;
            }
            if s.run_started_epoch == 0.0 {
                s.run_started_epoch = now_epoch;
            }
            Ok(Admitted { _private: () })
        })?;
        Ok(admitted)
    }

    /// Drive an admitted run on `cx`: `await self._persist_snapshot()`,
    /// `driving_turn`, `_query_raw`, the closing snapshot.
    pub fn drive(
        &self,
        cx: CallCx,
        admitted: Admitted,
    ) -> BoxFuture<'static, Result<(), TurnError>> {
        let engine = self.clone();
        let _ = admitted;
        Box::pin(async move { crate::runtime::query::drive_run(engine, cx).await })
    }

    /// `_query(engine)` (`query.py:2249`): drive a turn its caller already
    /// prepared. The per-turn counters and latches are put back now, at the
    /// call (`_reset_per_turn_state`), not when the future is first polled;
    /// the future is `_query_raw` with every event through the public
    /// delivery boundary - no admission, no turn-start or turn-end snapshot,
    /// and the drive is never bound (`driving_turn` is not entered), so
    /// [`stop`](Self::stop) only sets the flag.
    pub fn drive_prepared(&self, cx: CallCx) -> BoxFuture<'static, Result<(), TurnError>> {
        self.with_state_host(rearm::reset_per_turn_state);
        let engine = self.clone();
        Box::pin(async move { crate::runtime::query::drive_prepared(engine, cx).await })
    }

    /// [`admit`](Self::admit) and [`drive`](Self::drive).
    pub fn run(
        &self,
        cx: CallCx,
        initial_message: Option<Message>,
    ) -> Result<BoxFuture<'static, Result<(), TurnError>>, AdmissionError> {
        let admitted = self.admit(initial_message)?;
        Ok(self.drive(cx, admitted))
    }

    /// A [`CallCx`] for a new drive on `scope`.
    pub fn call_cx(&self, scope: Arc<dyn DriveScope>, drive: DriveId) -> CallCx {
        let config = self.config();
        CallCx::new(
            scope,
            self.0.ports.clone(),
            drive,
            config.run_id.clone(),
            config.tenant_id.clone(),
        )
    }

    pub(crate) fn set_active(&self, cx: &CallCx, active: bool) {
        self.0.cell.set_drive_active(active);
        let entry = active.then(|| ActiveDrive {
            id: cx.drive(),
            scope: cx.scope().clone(),
        });
        self.0.active.with(|a| *a = entry);
    }

    /// The drive's cancellation signal, when a drive is running.
    pub fn active_cancel(&self) -> Option<Arc<dyn DriveScope>> {
        self.0.active.with(|a| a.as_ref().map(|a| a.scope.clone()))
    }

    /// `rearm()` (`:2595`), the skeleton's share: refuses a run in flight,
    /// rebuilds the state but what survives, clears the slots and lowers the
    /// stop flag.
    pub fn rearm(&self) -> Result<(), TurnError> {
        let state = self.state();
        if !loop_state::is_terminal(state) {
            return Err(TurnError::InvalidTransition(InvalidStateTransition {
                from_state: state,
                to_state: LoopState::Pending,
            }));
        }
        self.with_state_host(rearm::rearm_state);
        self.0.slots.clear();
        self.0.cell.stop.clear();
        // The run state stays (its tree ledger is shared); its streaks and
        // the recovery budget go (`:2680-2681`).
        let budget = self.run_state().with(|data| {
            data.clear_run_scoped_streaks();
            data.recovery_budget.clone()
        });
        if let Some(budget) = budget {
            budget.clear(None)?;
        }
        // Loaded tools over the cap are unloaded at a turn boundary
        // (`:2684`).
        self.context_manager().evict_discovered_tools();
        // The wind-down notice speaks to the run that was wound down; a
        // history that reached the engine another way may still carry one
        // (`_soft_stop.leave(self)`, `:2696`).
        crate::runtime::soft_stop::leave(self);
        Ok(())
    }

    /// The payload of the `state_snapshot` event of the native
    /// `_persist_snapshot` (`:4274-4318`).
    pub fn snapshot_payload(&self, snapshot: Value) -> Map<String, Value> {
        let mut payload = Map::new();
        payload.insert(
            "tenant_id".into(),
            Value::from(self.config().tenant_id.clone()),
        );
        payload.insert("snapshot".into(), snapshot);
        payload
    }
}

impl std::fmt::Debug for QueryEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryEngine")
            .field("run_id", &self.config().run_id)
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

impl QueryEngine {
    /// `engine.prompt_text(name, /, **context)` (`:2383`): the config's
    /// provider, or the bundled one.
    pub fn prompt_text(
        &self,
        cx: &CallCx,
        name: &str,
        context: Map<String, Value>,
    ) -> Result<String, PortError> {
        match self.config().prompt_provider.clone() {
            Some(provider) => provider.render(cx, name, Some(&context)),
            None => crate::prompts::bundled_prompt_provider().render_json(name, Some(&context)),
        }
    }

    /// `engine.needs_compaction()` / `needs_emergency_compaction()`
    /// (`:4601-4611`) while nothing anchors the prompt on a provider count:
    /// the calibrated estimate of the history against the trigger and the
    /// cliff. The context-manager area answers with the anchor.
    pub fn needs_compaction_estimate(&self) -> (bool, bool) {
        let rc = self.rc();
        let estimate = self.estimate_history(&self.history());
        let budgets = crate::runtime::context::budgets::derive_budgets(&rc);
        (
            estimate.calibrated > budgets.compaction_trigger_tokens,
            estimate.calibrated > budgets.compaction_emergency_tokens,
        )
    }

    /// `engine.<name>()` of a sync seam the host put on the instance or its
    /// class (`needs_compaction`, `needs_emergency_compaction`): the pin's
    /// turn calls the method it finds there. `None` when the host left the
    /// engine's own.
    pub fn host_seam_truthy(&self, cx: &CallCx, name: &str) -> Option<Result<bool, PortError>> {
        let host = self.host()?;
        host.has_attr(name).then(|| host.call_attr_truthy(cx, name))
    }

    /// The engine as a turn policy sees it (`ITurnState`).
    pub fn turn_state(&self) -> Arc<dyn crate::ports::policy::TurnState> {
        Arc::new(EngineTurnState(self.clone()))
    }
}

/// The rule files a host lists (`(path, body)`) and its project roots.
pub type HostRuleFiles = (Vec<(String, String)>, Vec<String>);

/// What the turn hands a host's `build_context`: the history the model is
/// to see (`_llm_history(engine)`), the tool surface and the run's skill
/// index block. The config's sections and the loaded skill bundles are the
/// engine's own, which the host reads off its object.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HostBuildContext {
    /// `history=`: the view `_llm_history` made.
    pub history: Vec<Arc<Message>>,
    /// `tools=`: what `build_tool_surface` gave.
    pub tools: Arc<[crate::contracts::types::ToolDefinition]>,
    /// `skill_index_block=`: the run's catalogues and active rule bodies.
    pub skill_index_block: String,
}

/// What a `ContextBundle` returned by a host's `build_context` holds, as the
/// request is built from it (`_drive_one_stream`, `query.py:5074-5103`,
/// `:5340`).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HostContextBundle {
    /// `bundle.messages`: the history the request sends.
    pub messages: Vec<Arc<Message>>,
    /// `bundle.tools`: the definitions the request advertises.
    pub tools: Vec<crate::contracts::types::ToolDefinition>,
    /// `bundle.system_prompt_sections`: the request's system message.
    pub system_prompt_sections: Vec<String>,
    /// `bundle.active_language`.
    pub active_language: String,
    /// `bundle.budgets.max_context`: what the output budget is sized from.
    pub max_context: i64,
}

impl HostContextBundle {
    /// The bundle's fields, as the host read them.
    pub fn new(
        messages: Vec<Arc<Message>>,
        tools: Vec<crate::contracts::types::ToolDefinition>,
        system_prompt_sections: Vec<String>,
        active_language: String,
        max_context: i64,
    ) -> Self {
        Self {
            messages,
            tools,
            system_prompt_sections,
            active_language,
            max_context,
        }
    }
}

/// The keywords of a compaction pass the host's manager runs.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HostPassCall {
    /// `force_compaction` rather than `run_compaction`.
    pub force: bool,
    /// `reactive=True` (the reactive pass only).
    pub reactive: bool,
    /// The tenant the pass runs for.
    pub tenant_id: String,
    /// The model the history is sized for.
    pub model_name: String,
    /// Correlation metadata of the summariser's calls.
    pub observability: Option<crate::contracts::llm::LLMObservabilityContext>,
    /// The index from which no message is touched.
    pub protect_tail_from_index: Option<i64>,
    /// Whether the summariser tiers may run.
    pub llm_tiers: bool,
    /// Tokens of the prompt outside the history.
    pub overhead_tokens: i64,
    /// The whole prompt as the turn measured it; `None` on the reactive pass.
    pub measured_prompt_tokens: Option<i64>,
}

/// What a host's manager pass ended with: the attempt, or the
/// `CompactionExhaustedError`'s message and the exception it was raised from.
pub type HostPassOutcome = Result<
    crate::runtime::context::compaction::CompactionAttempt,
    (
        String,
        Option<crate::runtime::context::manager::TierFailure>,
    ),
>;

/// The error of a member whose area is not built yet, as a port error: the
/// binding raises it as its `UnbuiltError` (a stand-in the gate counts),
/// with the message it gives its own stand-ins.
pub fn unbuilt_port_error(area: &str, what: &str) -> PortError {
    PortError::exception(
        [
            "protocore._rs.UnbuiltError",
            "builtins.NotImplementedError",
            "builtins.RuntimeError",
            "builtins.Exception",
        ],
        format!(
            "{what} is not built yet: its native translation (area {area}) has not landed in this wheel"
        ),
    )
}

/// [`QueryEngine`] as `ITurnState` (`contracts/turn_policy.py:110`).
#[non_exhaustive]
pub struct EngineTurnState(pub QueryEngine);

impl crate::ports::policy::TurnState for EngineTurnState {
    fn history(&self, _cx: &CallCx) -> Result<HistorySnapshot, PortError> {
        Ok(self.0.history())
    }
    fn set_history(&self, _cx: &CallCx, history: HistorySnapshot) -> Result<(), PortError> {
        self.0.set_history(history);
        Ok(())
    }
    fn state(&self, _cx: &CallCx) -> Result<LoopState, PortError> {
        Ok(self.0.state())
    }
    fn set_state(&self, _cx: &CallCx, state: LoopState) -> Result<(), PortError> {
        self.0.with_state_host(|s| s.state = state);
        Ok(())
    }
    fn compaction_backoff_left(&self, _cx: &CallCx) -> Result<i64, PortError> {
        Ok(self.0.with_state_host(|s| s.compaction_backoff_left))
    }
    fn set_compaction_backoff_left(&self, _cx: &CallCx, value: i64) -> Result<(), PortError> {
        self.0
            .with_state_host(|s| s.compaction_backoff_left = value);
        Ok(())
    }
    fn compaction_backoff_prompt_tokens(&self, _cx: &CallCx) -> Result<i64, PortError> {
        Ok(self
            .0
            .with_state_host(|s| s.compaction_backoff_prompt_tokens))
    }
    fn set_compaction_backoff_prompt_tokens(
        &self,
        _cx: &CallCx,
        value: i64,
    ) -> Result<(), PortError> {
        self.0
            .with_state_host(|s| s.compaction_backoff_prompt_tokens = value);
        Ok(())
    }
    fn rc(&self, _cx: &CallCx) -> Result<SharedLoopConstants, PortError> {
        Ok(self.0.rc())
    }
    fn stop_requested(&self, _cx: &CallCx) -> Result<bool, PortError> {
        Ok(self.0.stop_requested())
    }
    fn is_terminal(&self, _cx: &CallCx) -> Result<bool, PortError> {
        Ok(self.0.is_terminal())
    }
    fn total_usage(&self, _cx: &CallCx) -> Result<TokenUsage, PortError> {
        Ok(self.0.total_usage())
    }
    fn transition_to(&self, _cx: &CallCx, new_state: LoopState) -> Result<(), PortError> {
        self.0.transition_to(new_state).map_err(PortError::from)
    }
    fn turn_id(&self, _cx: &CallCx) -> Result<String, PortError> {
        Ok(self.0.turn_id())
    }
    fn prompt_text(
        &self,
        cx: &CallCx,
        name: &str,
        context: Map<String, Value>,
    ) -> Result<String, PortError> {
        self.0.prompt_text(cx, name, context)
    }
    fn persist_snapshot<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()> {
        let engine = self.0.clone();
        let cx = cx.fork();
        crate::ports::native(async move {
            if let Some(host) = engine.host()
                && let Some(call) = host.policy_persist_snapshot(&cx)
            {
                return call.await;
            }
            crate::runtime::query::persist_snapshot(&engine, &cx)
                .await
                .map_err(PortError::from)
        })
    }
    fn mark_pending_approval(
        &self,
        _cx: &CallCx,
        _tool_call_id: &str,
        _tool_name: &str,
        _payload: Option<Map<String, Value>>,
    ) -> Result<PendingInterrupt, PortError> {
        Err(unbuilt_port_error("dispatch", "mark_pending_approval"))
    }
    fn needs_compaction(&self, cx: &CallCx) -> Result<bool, PortError> {
        match self.0.host_seam_truthy(cx, "needs_compaction") {
            Some(answer) => answer,
            None => Ok(self.0.needs_compaction_estimate().0),
        }
    }
    fn needs_emergency_compaction(&self, cx: &CallCx) -> Result<bool, PortError> {
        match self.0.host_seam_truthy(cx, "needs_emergency_compaction") {
            Some(answer) => answer,
            None => Ok(self.0.needs_compaction_estimate().1),
        }
    }
    fn forget_tool_name(&self, _cx: &CallCx, tool_call_id: &str) -> Result<(), PortError> {
        crate::runtime::query::stream::forget_tool_name(&self.0, tool_call_id);
        Ok(())
    }
    fn release_interrupt(&self, _cx: &CallCx, interrupt_id: &str) -> Result<(), PortError> {
        self.0.with_state_host(|s| {
            s.pending_interrupts = crate::contracts::interrupt::release_interrupt(
                &s.pending_interrupts,
                Some(interrupt_id),
                None,
            );
        });
        Ok(())
    }
}

impl QueryEngine {
    /// `engine.run_state`.
    pub fn run_state(&self) -> Arc<RunScopedState> {
        self.0.run_state.load_full()
    }

    /// `engine.run_state = …`.
    pub fn set_run_state(&self, state: RunScopedState) {
        self.0.run_state.store(Arc::new(state));
    }

    /// `effective_thinking_enabled` (`:4331`): the reasoning-recovery
    /// override of a length cut when set, else the live control's, else the
    /// config's.
    pub fn effective_thinking_enabled(&self) -> bool {
        if let Some(thinking) =
            crate::runtime::query::recovery::reasoning_recovery(self).thinking_enabled
        {
            return thinking;
        }
        match self.with_state_host(|s| s.live_thinking_enabled) {
            Some(thinking) => thinking,
            None => self.config().thinking_enabled,
        }
    }

    /// `engine.recovery_budget` (`:2583`): minted from the rc's bounds on
    /// first use, on the run state.
    /// The values are read off where the budget lives
    /// (`RunScopedData::recovery_budget_slot`), after the run state's lock
    /// is let go.
    /// What the host's budget raises is the error.
    pub fn ensure_recovery_budget(
        &self,
        cx: Option<&CallCx>,
    ) -> Result<crate::contracts::recovery::RecoveryBudget, PortError> {
        let bounds = self.recovery_bounds();
        let slot = self.recovery_budget_slot();
        slot.ensure(cx, &bounds)?;
        Ok(slot
            .values(cx)?
            .unwrap_or_else(|| crate::contracts::recovery::mint_recovery_budget(&bounds)))
    }

    /// Where the run's recovery budget lives.
    pub fn recovery_budget_slot(
        &self,
    ) -> Arc<dyn crate::contracts::run_state::RecoveryBudgetState> {
        self.run_state().with(|data| data.recovery_budget_slot())
    }

    /// `engine.recovery_budget.permits()`.
    pub fn recovery_budget_permits(&self, cx: Option<&CallCx>) -> Result<bool, PortError> {
        let bounds = self.recovery_bounds();
        self.recovery_budget_slot()
            .permits(cx, &bounds, Some(self.clock().time()))
    }

    /// `engine.recovery_budget.draw(kind)`.
    pub fn draw_recovery_budget(
        &self,
        cx: Option<&CallCx>,
        kind: crate::contracts::recovery::RecoveryKind,
    ) -> Result<bool, PortError> {
        let bounds = self.recovery_bounds();
        self.recovery_budget_slot()
            .draw(cx, &bounds, kind.as_str(), Some(self.clock().time()))
    }

    /// The recovery bounds the rc states.
    pub fn recovery_bounds(&self) -> crate::contracts::recovery::RecoveryBounds {
        let rc = self.rc();
        crate::contracts::recovery::RecoveryBounds {
            budget_max_attempts: rc.recovery_budget_max_attempts,
            budget_max_seconds: rc.recovery_budget_max_seconds,
            overflow_redrive_max_attempts: rc.recovery_overflow_redrive_max_attempts,
            redrive_backoff_base_seconds: rc.recovery_redrive_backoff_base_seconds,
            redrive_backoff_max_seconds: rc.recovery_redrive_backoff_max_seconds,
        }
    }

    /// `engine.recovery_budget.settle()`.
    pub fn settle_recovery_budget(&self, cx: Option<&CallCx>) -> Result<(), PortError> {
        let bounds = self.recovery_bounds();
        self.recovery_budget_slot().settle(cx, &bounds)
    }

    /// `set_token_estimate_calibration(factor, *, model_name)` (`:4451`):
    /// the config's rc with the factor, the context manager's copy of it
    /// (`update_rc`), and the model it is bound to.
    pub fn set_token_estimate_calibration(&self, factor: f64, model_name: &str) {
        let mut config = (*self.config()).clone();
        let changed = config.rc.token_estimate_calibration != factor;
        let mut update = Map::new();
        update.insert("token_estimate_calibration".into(), Value::from(factor));
        match config.rc.with_update(update) {
            Ok(rc) => {
                let rc = Arc::new(rc);
                self.context_manager().update_rc(rc.clone());
                config.rc = rc;
            }
            Err(error) => {
                tracing::warn!(
                    target: "protocore.runtime.query_engine",
                    "token estimate calibration {factor} refused: {error}"
                );
                return;
            }
        }
        self.set_config(config);
        self.with_state_host(|s| s.token_estimate_calibration_model = model_name.to_string());
        // Only a factor that moved is the host's news: a rebinding to the
        // same value (every turn's model check) costs it nothing.
        if changed && let Some(host) = self.host() {
            host.calibration_changed(factor);
        }
    }

    /// `engine.effective_reasoning_effort` (`:4339`): the live effort, else
    /// the classified one, else the config's (`or`: an empty string counts
    /// as unset), after the reasoning-recovery override of a length cut
    /// (`_reasoning_recovery_effort`), which comes first when set.
    pub fn effective_reasoning_effort(&self) -> String {
        if let Some(effort) = crate::runtime::query::recovery::reasoning_recovery(self).effort {
            return effort;
        }
        let (live, classified) = self.with_state_host(|s| {
            (
                s.live_reasoning_effort.clone(),
                s.classified_reasoning_effort.clone(),
            )
        });
        live.filter(|e| !e.is_empty())
            .or_else(|| classified.filter(|e| !e.is_empty()))
            .unwrap_or_else(|| self.config().reasoning_effort.clone())
    }

    /// `record_tool_call(name, *, ok)` (`query_engine.py:2421`): one
    /// dispatched call appended to the run's ledger; past
    /// `run_tool_call_ledger_max_entries` the entry is dropped and the
    /// truncation latches, while the ordinal still advances.
    pub fn record_tool_call(&self, name: &str, ok: bool) {
        let limit = self.rc().run_tool_call_ledger_max_entries;
        self.with_state_host(|s| {
            // Held to `±(2**53 - 1)` where the host writes it (as `turn_count`).
            s.tool_call_ledger_seq = s.tool_call_ledger_seq.saturating_add(1);
            if i64::try_from(s.tool_call_ledger.len()).unwrap_or(i64::MAX) >= limit {
                s.tool_call_ledger_truncated = true;
                return;
            }
            let mut entry = Map::new();
            entry.insert("seq".into(), Value::from(s.tool_call_ledger_seq));
            entry.insert("name".into(), Value::from(name));
            entry.insert("ok".into(), Value::Bool(ok));
            s.tool_call_ledger.push(entry);
        });
    }

    /// `engine.tool_call_ledger` (`:2403`): a copy of every entry.
    pub fn tool_call_ledger(&self) -> Vec<Map<String, Value>> {
        self.with_state_host(|s| s.tool_call_ledger.clone())
    }

    /// `engine.pin_tool_result(tool_call_id)` (`:4465`).
    pub fn pin_tool_result(&self, tool_call_id: &str) {
        self.with_state_host(|s| {
            s.pinned_tool_result_ids.insert(tool_call_id.to_string());
        });
    }

    /// `engine.reserve_tool_call_ids(ids)`: never give a new tool call any
    /// of `ids`. For the ids a conversation used before this engine's
    /// history begins (calls a compaction folded away, or an earlier run's
    /// calls the host did not seed), which a host still shows and pairs by
    /// id; the engine already keeps clear of every id in its own history.
    pub fn reserve_tool_call_ids<I: IntoIterator<Item = String>>(&self, ids: I) {
        self.with_state_host(|s| s.tool_call_ids_used.extend(ids));
    }

    /// `engine._tool_call_ids_used`, sorted.
    pub fn tool_call_ids_used(&self) -> Vec<String> {
        let mut ids: Vec<String> =
            self.with_state_host(|s| s.tool_call_ids_used.iter().cloned().collect());
        ids.sort();
        ids
    }

    /// `engine.trimmed_tool_result_ids` (`:2395`): the results stale
    /// trimming has cut so far, sorted.
    pub fn trimmed_tool_result_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> =
            self.with_state_host(|s| s.trimmed_tool_result_ids.iter().cloned().collect());
        ids.sort();
        ids
    }

    /// `engine.tool_call_ledger_truncated` (`:2412`).
    pub fn tool_call_ledger_truncated(&self) -> bool {
        self.with_state_host(|s| s.tool_call_ledger_truncated)
    }

    /// `engine.effective_tool_policy` (`:2460`): the config's policy with the
    /// rc floor unioned into `forced_pinned`, the circuit-broken tools
    /// (`_circuit_broken_tools`) into `blocked`, and the discovered tools the
    /// host's policy admits on its own (under that floor and those blocks)
    /// into `pinned` (`:2475-2513`).
    ///
    /// After that: the execution profile's mask
    /// (`apply_execution_profile`), the terminal tool pinned while a forced
    /// terminal call is owed, and last the wind-down's withdrawal
    /// (`restricted_policy(policy, terminal_surface)`), which nothing above
    /// it may re-admit.
    pub fn effective_tool_policy(&self) -> ToolVisibilityPolicy {
        let config = self.config();
        let mut policy = config.tool_visibility_policy.clone();
        policy
            .forced_pinned
            .extend(config.rc.tool_surface_forced_pins.iter().cloned());
        let (broken, trip_caps) = self.with_state_host(|s| {
            (
                s.circuit_broken_tools.clone(),
                s.circuit_breaker_trip_caps.clone(),
            )
        });
        // Derived from the breaker's own record and from nothing the host put
        // on the base policy; a tool the host blocked as well keeps the
        // host's wording.
        policy.run_disabled = broken
            .iter()
            .filter(|name| !policy.blocked.contains(*name))
            .map(|name| (name.clone(), trip_caps.get(name).copied()))
            .collect();
        policy.blocked.extend(broken);
        let discovered = self.context_manager().discovered_tool_names();
        if !discovered.is_empty() {
            // Admission is read on the policy before its pins grow.
            let admission = policy.clone();
            policy.pinned.extend(discovered.into_iter().filter(|name| {
                crate::contracts::tool_registry::policy_admits(Some(&admission), name)
            }));
        }
        let mut policy = crate::runtime::execution_profile::apply_execution_profile(
            &policy,
            &config.execution_profile,
            &config.rc,
            &config.tool_roles,
        );
        if let Some(terminal_tool) = config.expected_terminal_tool.as_deref()
            && !terminal_tool.is_empty()
            && crate::runtime::forced_terminal::is_armed(self)
        {
            policy.forced_pinned.insert(terminal_tool.to_string());
        }
        if crate::runtime::soft_stop::tools_withdrawn(self) {
            policy = crate::runtime::soft_stop::restricted_policy(
                &policy,
                &crate::runtime::soft_stop::terminal_surface(self),
            );
        }
        policy
    }

    /// `engine.effective_subagent_tool_allowlist` (`:2555`).
    pub fn effective_subagent_tool_allowlist(&self) -> Option<Vec<String>> {
        let config = self.config();
        if config.subagent_tool_allowlist.is_empty() {
            return None;
        }
        let mut allowed = config.subagent_tool_allowlist.clone();
        allowed.extend(self.effective_tool_policy().forced_pinned);
        Some(
            narrow_tool_capabilities(allowed, &config.tool_roles, &[ToolRole::NeverDelegated])
                .into_iter()
                .collect(),
        )
    }

    /// `new_tool_call_id()` (`:4717`).
    pub fn new_tool_call_id() -> String {
        let hex = uuid::Uuid::new_v4().simple().to_string();
        format!("toolu_{}", &hex[..12])
    }

    /// `await replace_history(messages, *, reason)` (`:4519-4599`).
    pub async fn replace_history(
        &self,
        cx: &CallCx,
        messages: HistorySnapshot,
        reason: &str,
    ) -> Result<TurnEvent, PortError> {
        if reason.trim().is_empty() {
            return Err(PortError::exception(
                ["builtins.ValueError", "builtins.Exception"],
                "replace_history needs a reason",
            ));
        }
        if self.drive_active() {
            return Err(PortError::exception(
                ["builtins.RuntimeError", "builtins.Exception"],
                "replace_history is not allowed while a turn is driving; stop the run first",
            ));
        }
        let rc = self.rc();
        let old_history = self.history();
        let prompt_before = self.prompt_tokens_now();
        let anchor = self.live_prompt_anchor();
        let mut prompt_after = 0;
        if anchor.is_some() {
            let estimator = crate::runtime::context::compaction::estimate::shared_estimator();
            let before = estimator.estimate_history(
                crate::runtime::query::request::shared_messages(&old_history).iter(),
                &rc,
            );
            let after = estimator.estimate_history(
                crate::runtime::query::request::shared_messages(&messages).iter(),
                &rc,
            );
            let fixed = prompt_before.min(self.request_overhead_tokens());
            let scaled = fixed
                + if before != 0 {
                    crate::runtime::context::compaction::estimate::py_round(
                        (prompt_before - fixed) as f64 * after as f64 / before as f64,
                    )
                } else {
                    0
                };
            prompt_after = prompt_before.min(scaled);
        }
        let model = self.effective_model_name();
        let (before_len, after_len) = (old_history.len(), messages.len());
        self.with_state_host(|s| {
            s.history.set(messages.clone());
            s.compact_checkpoint = None;
            s.compaction_state = crate::runtime::context::compaction::CompactionState::default();
            s.compaction_backoff_left = 0;
            s.compaction_backoff_prompt_tokens = 0;
            s.proactive_suspension_gates_left = 0;
            s.proactive_suspension_prompt_tokens = 0;
            s.idle_compaction_probe = None;
            s.last_observed_prompt_tokens = 0;
            s.dispatched_history = None;
            s.prompt_anchor = (anchor.is_some() && prompt_after > 0).then(|| state::PromptAnchor {
                model,
                prompt_tokens: prompt_after,
                prefix: messages.clone(),
            });
        });
        self.forget_persisted_history();
        if anchor.is_none() || prompt_after <= 0 {
            prompt_after = self.prompt_tokens_now();
        }
        let config = self.config();
        let mut payload = Map::new();
        payload.insert("tenant_id".into(), Value::from(config.tenant_id.clone()));
        payload.insert("reason".into(), Value::from(reason));
        payload.insert("messages_before".into(), Value::from(before_len));
        payload.insert("messages_after".into(), Value::from(after_len));
        payload.insert("prompt_tokens_before".into(), Value::from(prompt_before));
        payload.insert("prompt_tokens_after".into(), Value::from(prompt_after));
        let event = TurnEvent::new(
            crate::runtime::events::types::EventType::HistoryReplaced,
            config.run_id.clone(),
            payload,
        );
        let events = cx.ports().events.clone();
        events.emit(cx, event.to_event()).await?;
        Ok(event)
    }

    /// `forget_persisted_history()` (`:4684`).
    pub fn forget_persisted_history(&self) {
        self.with_state_host(|s| {
            s.persisted_history = None;
            s.persisted_history_epoch += 1;
        });
    }

    /// `request_overhead_tokens()` (`:4472`): the calibrated size of what
    /// the last request carried besides the history (`int(...)`).
    pub fn request_overhead_tokens(&self) -> i64 {
        let raw = self.with_state_host(|s| s.request_overhead_tokens_raw);
        (raw as f64 * self.rc().token_estimate_calibration) as i64
    }

    /// `_live_prompt_anchor()` (`:4501`).
    pub fn live_prompt_anchor(&self) -> Option<state::PromptAnchor> {
        let model = self.effective_model_name();
        let fresh = self.fresh();
        self.with_state_host(|s| {
            let anchor = s.prompt_anchor.as_ref()?;
            if anchor.model != model || anchor.prefix.len() > s.history.len() {
                return None;
            }
            let same = anchor
                .prefix
                .iter()
                .zip(s.history.read(&fresh).iter())
                .all(|(a, b)| std::ptr::eq(a, b));
            same.then(|| anchor.clone())
        })
    }

    /// `prompt_tokens_now()` (`:4485`).
    pub fn prompt_tokens_now(&self) -> i64 {
        let rc = self.rc();
        let history = self.history();
        if let Some(anchor) = self.live_prompt_anchor() {
            let tail = crate::runtime::query::request::shared_messages(&history);
            return anchor.prompt_tokens
                + crate::runtime::context::compaction::estimate::shared_estimator()
                    .estimate_history(tail[anchor.prefix.len()..].iter(), &rc);
        }
        self.estimate_history(&history).calibrated + self.request_overhead_tokens()
    }

    /// The calibrated and uncalibrated estimate of `history`, paying only for
    /// the messages appended since the engine last sized a history it
    /// starts with ([`state::HistoryEstimateMemo`]). The same numbers as
    /// `estimate_history_tokens_both` of the whole history.
    pub fn estimate_history(
        &self,
        history: &HistorySnapshot,
    ) -> crate::runtime::query::HistoryEstimate {
        use crate::runtime::query::HistoryEstimate;
        let rc = self.rc();
        let memo = self.with_state_host(|s| s.history_estimate.clone());
        let carries_images = |m: &Message| {
            m.content_blocks.iter().any(|b| {
                matches!(b, crate::contracts::types::ContentBlock::ToolResult(r) if !r.images.is_empty())
            })
        };
        let reusable = memo.filter(|memo| {
            Arc::ptr_eq(&memo.rc, &rc)
                && memo.history.len() <= history.len()
                && memo
                    .history
                    .iter()
                    .zip(history.iter())
                    .all(|(a, b)| std::ptr::eq(a, b))
        });
        // A history with an image the window evicts is not additive: kept
        // out of the memo, so the next estimate is made whole again. A memo
        // exists only for a history without one.
        let whole = |history: &HistorySnapshot| {
            HistoryEstimate::of(
                &crate::runtime::query::request::shared_messages(history),
                &rc,
            )
        };
        let (estimate, additive) = match reusable {
            Some(memo) => {
                let tail: Vec<Arc<Message>> = (memo.history.len()..history.len())
                    .filter_map(|i| history.get_shared(i).cloned())
                    .collect();
                if tail.iter().any(|m| carries_images(m)) {
                    (whole(history), false)
                } else {
                    let more = HistoryEstimate::of(&tail, &rc);
                    let sum = HistoryEstimate {
                        calibrated: memo.calibrated + more.calibrated,
                        uncalibrated: memo.uncalibrated + more.uncalibrated,
                    };
                    (sum, true)
                }
            }
            None => (whole(history), !history.iter().any(carries_images)),
        };
        self.with_state_host(|s| {
            s.history_estimate = additive.then(|| state::HistoryEstimateMemo {
                history: history.clone(),
                rc: rc.clone(),
                calibrated: estimate.calibrated,
                uncalibrated: estimate.uncalibrated,
            });
        });
        estimate
    }

    /// The engine as an [`EngineView`].
    pub fn view(&self) -> Arc<dyn EngineView> {
        Arc::new(self.clone())
    }
}

impl EngineView for QueryEngine {
    fn config(&self) -> Arc<QueryEngineConfig> {
        QueryEngine::config(self)
    }
    fn history(&self, _cx: &CallCx) -> HistorySnapshot {
        QueryEngine::history(self)
    }
    fn state(&self) -> LoopState {
        QueryEngine::state(self)
    }
    fn is_terminal(&self) -> bool {
        QueryEngine::is_terminal(self)
    }
    fn has_final_answer(&self) -> bool {
        QueryEngine::has_final_answer(self)
    }
    fn run_state(&self) -> Arc<RunScopedState> {
        QueryEngine::run_state(self)
    }
    fn total_usage(&self) -> TokenUsage {
        QueryEngine::total_usage(self)
    }
    fn turn_id(&self) -> String {
        QueryEngine::turn_id(self)
    }
    fn new_tool_call_id(&self) -> String {
        QueryEngine::new_tool_call_id()
    }
    fn prompt_text(
        &self,
        cx: &CallCx,
        name: &str,
        context: Map<String, Value>,
    ) -> Result<String, PortError> {
        QueryEngine::prompt_text(self, cx, name, context)
    }
    fn effective_model_name(&self) -> String {
        QueryEngine::effective_model_name(self)
    }
    fn effective_reasoning_effort(&self) -> String {
        QueryEngine::effective_reasoning_effort(self)
    }
    fn effective_tool_policy(&self, _cx: &CallCx) -> Result<ToolVisibilityPolicy, PortError> {
        Ok(QueryEngine::effective_tool_policy(self))
    }
    fn effective_subagent_tool_allowlist(&self) -> Option<Vec<String>> {
        QueryEngine::effective_subagent_tool_allowlist(self)
    }
    fn latest_user_message(&self) -> Option<Message> {
        QueryEngine::latest_user_message(self).map(|m| (*m).clone())
    }
    fn drive_active(&self) -> bool {
        QueryEngine::drive_active(self)
    }
    fn replace_history<'a>(
        &'a self,
        cx: &CallCx,
        messages: HistorySnapshot,
        reason: &str,
    ) -> PortFuture<'a, TurnEvent> {
        let engine = self.clone();
        let cx = cx.fork();
        let reason = reason.to_string();
        crate::ports::native(async move { engine.replace_history(&cx, messages, &reason).await })
    }
    fn slots(&self) -> &EngineSlots {
        QueryEngine::slots(self)
    }
}

/// The manager `QueryEngine.__init__` builds (`query_engine.py:1838-1849`):
/// the config's rc, the blob store, the summariser, the prompt provider
/// (the config's, else the bundled one, `prompt_provider` `:2371`) and the
/// tool roles; then the host's `discovered_tools` seed, cut to the cap.
///
/// The summariser is `self.compaction_llm` (`:1163`): with
/// `compaction_providers`, a `SummariserLadder` over them whose fallback is
/// the run's provider as it is at each call (`_weak_fallback`, read through
/// the drive's ports) and whose per-call deadline is
/// `compaction_summary_timeout_seconds` on the engine's timer; else the
/// `compaction_provider`; else the run's own provider.
fn initial_context_manager(
    config: &QueryEngineConfig,
    ports: &Ports,
    timer: Arc<dyn Timer>,
) -> ContextManager {
    let summariser: Arc<dyn crate::ports::llm::LlmProvider> =
        if ports.compaction_providers.is_empty() {
            ports
                .compaction_provider
                .clone()
                .unwrap_or_else(|| ports.llm.clone())
        } else {
            let fallback: crate::runtime::context::session_compaction::Fallback =
                Arc::new(|cx: &CallCx| Ok(cx.ports().llm.clone()));
            Arc::new(
                crate::runtime::context::session_compaction::SummariserLadder::new(
                    ports.compaction_providers.clone(),
                    fallback,
                    Some(config.rc.compaction_summary_timeout_seconds),
                    timer,
                ),
            )
        };
    let prompts: Arc<dyn PromptTemplateProvider> = match &config.prompt_provider {
        Some(provider) => provider.clone(),
        None => Arc::new(crate::prompts::BundledPromptProvider),
    };
    let manager = ContextManager::new(
        config.rc.clone(),
        ports.blobs.clone(),
        Some(summariser),
        Some(prompts),
        config.tool_roles.clone(),
    );
    if !config.discovered_tools.is_empty() {
        let rows: Vec<RestoreRow> = config
            .discovered_tools
            .iter()
            .map(discovered_tool_row)
            .collect();
        manager.restore_discovered_tools(&rows, false);
        manager.evict_discovered_tools();
    }
    manager
}

/// One `discovered_tools` entry as `restore_discovered_tools` reads it
/// (`context/manager.py:240-262`): a name, or a dict whose `name` must be a
/// non-empty string, `last_used` an int that is not a bool, `group` a
/// string, and `called` counts as false only when it is `False` itself.
fn discovered_tool_row(entry: &config::DiscoveredTool) -> RestoreRow {
    match entry {
        config::DiscoveredTool::Name(name) => RestoreRow::Name(name.clone()),
        config::DiscoveredTool::Entry(row) => RestoreRow::Row {
            name: row.get("name").and_then(Value::as_str).map(str::to_string),
            last_used: row.get("last_used").and_then(Value::as_i64),
            group: row.get("group").and_then(Value::as_str).map(str::to_string),
            called: (row.get("called") == Some(&Value::Bool(false))).then_some(false),
        },
    }
}

/// The engine's timer as one handle: whoever holds it reads the clock the
/// engine has now (`set_timer` replaces it underneath).
pub struct EngineTimer(ArcSwap<Box<dyn Timer>>);

impl Timer for EngineTimer {
    fn now(&self) -> std::time::Duration {
        self.0.load().now()
    }
    fn sleep_until(&self, deadline: std::time::Duration) -> BoxFuture<'static, ()> {
        self.0.load().sleep_until(deadline)
    }
}

/// A cancellation signal no drive uses: for code that needs one outside a
/// drive.
pub fn detached_signal() -> CancelSignal {
    CancelSignal::new()
}
