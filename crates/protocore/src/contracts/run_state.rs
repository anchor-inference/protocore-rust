// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/run_state.py @ 0e80b0c: the per-run
//! state a tool call can reach, one typed object shared by reference.
//!
//! [`RunScopedState`] is a handle: clones share one state, and equality is
//! identity (the reference carries the object through a model by reference,
//! never by value). Its data is reached inside [`RunScopedState::with`],
//! under a [`LevelLock`] at the innermost level, so nothing under it awaits,
//! calls a port or takes another lock. A field the reference types `Any`
//! and the crate never looks inside is a [`HostValue`]; the cancel event is
//! a port.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::recovery::{RecoveryBounds, RecoveryBudget, count_of, mint_recovery_budget};
use crate::contracts::tools::MetaMap;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::drive::CallCx;
use crate::ports::{CancelEventPort, HostValue, PortError};

/// How many times in a row the same tool failed the same way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsecutiveErrorStreak {
    /// The tool that failed.
    pub tool_name: Option<String>,
    /// The canonical signature of the failure.
    pub signature: Option<String>,
    /// How many times in a row it failed so.
    pub count: i64,
}

/// A streak counted against one canonical error signature.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SignatureStreak {
    /// The canonical error signature.
    pub signature: Option<String>,
    /// How many times in a row it was seen.
    pub count: i64,
}

/// A streak counted against one tool name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolStreak {
    /// The tool.
    pub tool_name: Option<String>,
    /// How many times in a row it was seen.
    pub count: i64,
}

/// Per-tool call counts and the advisory warnings they have produced.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ToolCallSoftCapState {
    /// How many times each tool was called in the run.
    pub counts: IndexMap<String, i64>,
    /// The warnings the soft caps produced, in order.
    pub warnings: Vec<Map<String, Value>>,
    /// The host's lock object, if it gave one.
    pub lock: Option<HostValue>,
    /// The lock the counter would take (`lock`, else the run's shared
    /// lock) cannot be awaited (it has no `__aenter__`): the counter mints a
    /// lock of its own, as it does for none. Set by the host's side when it
    /// reads its object in.
    pub lock_unusable: bool,
    /// The counter counted without a lock it could take and minted one of
    /// its own (`lock = asyncio.Lock(); cap_state.lock = lock`,
    /// `tool_dispatch.py:363-368`): the host's side makes that lock and
    /// stores it on its object as `lock` when it writes the state back.
    pub lock_minted: bool,
}

/// The work ledger shared by a run tree, as the run state snapshots it.
pub trait RunWorkLedgerState: Send + Sync + fmt::Debug {
    /// `RunWorkLedger.to_snapshot()`.
    fn to_snapshot(&self) -> Map<String, Value>;

    /// `RunWorkLedger.charge_tokens(input_tokens=, output_tokens=)`: add one
    /// LLM call to the tree total; a negative figure counts as zero.
    ///
    /// Called from every engine of the tree against the same ledger, so an
    /// implementor holds a lock of its own for it (level `Cell`) and the
    /// caller does not hold the run state's lock (`RunScopedState::with`)
    /// while it charges. The default is the read-only implementor's: it
    /// states a ledger and charges nothing.
    fn charge_tokens(&self, _input_tokens: i64, _output_tokens: i64) {}

    /// The implementor as `Any`, for a host binding that hands the same
    /// ledger back to its own object of the run state; `None` for one that
    /// has no such object.
    fn as_any_arc(self: Arc<Self>) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        None
    }
}

/// The concurrency budget shared by a run tree, as the run state snapshots it.
pub trait SubagentTreeBudgetState: Send + Sync + fmt::Debug {
    /// How many subagent runs the tree may run at once.
    fn capacity(&self) -> i64;
    /// How many run now.
    fn in_use(&self) -> i64;

    /// The implementor as `Any` (see [`RunWorkLedgerState::as_any_arc`]).
    fn as_any_arc(self: Arc<Self>) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        None
    }
}

/// The tree-budget permit of an executing child run, as the dispatch uses
/// it around a join on its own children (`SubagentTreePermit`). The slot
/// it holds lives in one place, the implementor; the host's object of the
/// permit (`RunScopedData::subagent_tree_permit`) reads and writes the same
/// one.
pub trait SubagentTreePermitState: Send + Sync + fmt::Debug {
    /// Whether the permit holds its slot now.
    fn held(&self) -> bool;
    /// `await permit.release_while_waiting()`: give the slot back while the
    /// run waits on its children; a no-op when it holds none.
    fn release_while_waiting(&self);
    /// `await permit.reacquire()`: wait for a slot again; ready at once when
    /// the permit holds one. Dropping the future before it completes leaves
    /// the permit without a slot and the budget's queue without the waiter.
    fn reacquire(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
}

/// What restores the tree-wide allowances a snapshot states, and mints them
/// on first use: the types of `runtime::run_work_budget` and
/// `runtime::subagent_budget`.
pub trait RunAllowances {
    /// `mint_run_work_ledger(rc)`.
    fn mint_run_work_ledger(&self) -> Arc<dyn RunWorkLedgerState>;
    /// `RunWorkLedger.from_snapshot(payload)`.
    fn run_work_ledger_from_snapshot(
        &self,
        payload: &Map<String, Value>,
    ) -> Arc<dyn RunWorkLedgerState>;
    /// `SubagentTreeBudget(capacity)`.
    fn subagent_tree_budget(&self, capacity: i64) -> Arc<dyn SubagentTreeBudgetState>;
}

/// The run's recovery budget where it lives (`run_state.recovery_budget`):
/// the operations the turn makes on it (`query.py:521`, `:620`, `:842`,
/// `:853`, `:3300-3304`, `:3917`, `:5990`) and the reads a snapshot and
/// `recoverable_after` make. `cx` is the drive the call is made from, when
/// there is one: a host's budget is then reached on the drive's own way to
/// the host. `settle` runs once per answered round (`:3917`). A budget is minted with `bounds` on first use
/// (`ensure_recovery_budget(rc)`), as the reference's property does.
///
/// [`NativeRecoveryBudget`] holds the value for a Rust host. A host whose
/// run state is an object of its own implements it over that object, with
/// no copy: each call reads and writes the host's budget. What the host's
/// object raises is the call's error, and the turn lets it out as the
/// reference lets the method's exception out; the native budget never
/// fails.
pub trait RecoveryBudgetState: Send + Sync + fmt::Debug {
    /// The budget's values now; `None` while nothing minted one.
    fn values(&self, cx: Option<&CallCx>) -> Result<Option<RecoveryBudget>, PortError>;
    /// `ensure_recovery_budget(rc)`: mint one if there is none.
    fn ensure(&self, cx: Option<&CallCx>, bounds: &RecoveryBounds) -> Result<(), PortError>;
    /// `budget.permits()`, minting first.
    fn permits(
        &self,
        cx: Option<&CallCx>,
        bounds: &RecoveryBounds,
        now: Option<f64>,
    ) -> Result<bool, PortError>;
    /// `budget.draw(kind)`, minting first.
    fn draw(
        &self,
        cx: Option<&CallCx>,
        bounds: &RecoveryBounds,
        kind: &str,
        now: Option<f64>,
    ) -> Result<bool, PortError>;
    /// `budget.settle()`, minting first.
    fn settle(&self, cx: Option<&CallCx>, bounds: &RecoveryBounds) -> Result<(), PortError>;
    /// A snapshot's budget restored (`RecoveryBudget.from_dict(...)`).
    fn restore(&self, cx: Option<&CallCx>, budget: RecoveryBudget) -> Result<(), PortError>;
    /// `run_state.recovery_budget = None` (a re-arm without a budget).
    fn clear(&self, cx: Option<&CallCx>) -> Result<(), PortError>;
    /// Whether the budget lives on a host's object (every call reaches the
    /// host) rather than in the crate.
    fn held_by_host(&self) -> bool {
        false
    }
    /// Make `to` where the budget lives from now on: in one step under the
    /// budget's lock, read the values held and send every later call to
    /// `to`, so a call made concurrently lands either before the read (and
    /// is in the values) or on `to`. With `minted_only` nothing is handed
    /// over while no budget was minted. A budget that cannot hand itself
    /// over answers [`HandOver::Kept`].
    fn hand_over(&self, to: Arc<dyn RecoveryBudgetState>, minted_only: bool) -> HandOver {
        let _ = (to, minted_only);
        HandOver::Kept
    }
}

/// The run's adaptive safety band (`run_state.adaptive_safety_band`, typed
/// `Any` by the reference): all the loop asks of it is `current()`, the
/// tokens a request's output budget gives up for the prompt's estimate
/// drifting. `cx` is the drive the request is built in; a host's band is
/// reached on the drive's own way to the host. What the band raises is the
/// error; the loop decides what to make of it.
pub trait AdaptiveSafetyBandState: Send + Sync + fmt::Debug {
    /// `int(band.current())`.
    fn current(&self, cx: &CallCx) -> Result<i64, PortError>;
}

/// What [`RecoveryBudgetState::hand_over`] did.
#[derive(Debug)]
pub enum HandOver {
    /// Handed over; the values held at that moment.
    Handed(Option<RecoveryBudget>),
    /// Nothing changed.
    Kept,
}

/// [`RecoveryBudgetState`] holding its value, until it is handed over
/// ([`RecoveryBudgetState::hand_over`]): from then on every call goes to
/// where the budget lives now.
pub struct NativeRecoveryBudget(LevelLock<NativeHeld>);

struct NativeHeld {
    budget: Option<RecoveryBudget>,
    handed_to: Option<Arc<dyn RecoveryBudgetState>>,
}

impl fmt::Debug for NativeRecoveryBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NativeRecoveryBudget")
            .field(&self.0.with(|held| held.budget.clone()))
            .finish()
    }
}

impl NativeRecoveryBudget {
    /// A budget holding `budget` until it is handed over.
    pub fn new(budget: Option<RecoveryBudget>) -> Arc<Self> {
        Arc::new(Self(LevelLock::new(
            Level::Cell,
            NativeHeld {
                budget,
                handed_to: None,
            },
        )))
    }

    /// `f` on the held value, or where the budget was handed over to. The
    /// handed-over budget is called after the lock is let go.
    fn held<R>(
        &self,
        f: impl FnOnce(&mut Option<RecoveryBudget>) -> R,
    ) -> Result<R, Arc<dyn RecoveryBudgetState>> {
        self.0.with(|held| match &held.handed_to {
            Some(to) => Err(to.clone()),
            None => Ok(f(&mut held.budget)),
        })
    }

    fn minted<R>(
        &self,
        bounds: &RecoveryBounds,
        f: impl FnOnce(&mut RecoveryBudget) -> R,
    ) -> Result<R, Arc<dyn RecoveryBudgetState>> {
        self.held(|held| f(held.get_or_insert_with(|| mint_recovery_budget(bounds))))
    }
}

impl RecoveryBudgetState for NativeRecoveryBudget {
    fn values(&self, cx: Option<&CallCx>) -> Result<Option<RecoveryBudget>, PortError> {
        match self.held(|held| held.clone()) {
            Ok(values) => Ok(values),
            Err(to) => to.values(cx),
        }
    }
    fn ensure(&self, cx: Option<&CallCx>, bounds: &RecoveryBounds) -> Result<(), PortError> {
        match self.minted(bounds, |_| ()) {
            Ok(()) => Ok(()),
            Err(to) => to.ensure(cx, bounds),
        }
    }
    fn permits(
        &self,
        cx: Option<&CallCx>,
        bounds: &RecoveryBounds,
        now: Option<f64>,
    ) -> Result<bool, PortError> {
        match self.minted(bounds, |budget| budget.permits(now, 0.0)) {
            Ok(permits) => Ok(permits),
            Err(to) => to.permits(cx, bounds, now),
        }
    }
    fn draw(
        &self,
        cx: Option<&CallCx>,
        bounds: &RecoveryBounds,
        kind: &str,
        now: Option<f64>,
    ) -> Result<bool, PortError> {
        match self.minted(bounds, |budget| budget.draw(kind, now)) {
            Ok(drawn) => Ok(drawn),
            Err(to) => to.draw(cx, bounds, kind, now),
        }
    }
    fn settle(&self, cx: Option<&CallCx>, bounds: &RecoveryBounds) -> Result<(), PortError> {
        match self.minted(bounds, RecoveryBudget::settle) {
            Ok(()) => Ok(()),
            Err(to) => to.settle(cx, bounds),
        }
    }
    fn restore(&self, cx: Option<&CallCx>, budget: RecoveryBudget) -> Result<(), PortError> {
        let mut budget = Some(budget);
        match self.held(|held| *held = budget.take()) {
            Ok(()) => Ok(()),
            Err(to) => to.restore(cx, budget.take().expect("not taken when handed over")),
        }
    }
    fn clear(&self, cx: Option<&CallCx>) -> Result<(), PortError> {
        match self.held(|held| *held = None) {
            Ok(()) => Ok(()),
            Err(to) => to.clear(cx),
        }
    }
    fn hand_over(&self, to: Arc<dyn RecoveryBudgetState>, minted_only: bool) -> HandOver {
        self.0.with(|held| {
            if held.handed_to.is_some() || (minted_only && held.budget.is_none()) {
                return HandOver::Kept;
            }
            held.handed_to = Some(to);
            HandOver::Handed(held.budget.clone())
        })
    }
}

/// Everything one run carries across its own tool calls.
#[derive(Clone, Default)]
pub struct RunScopedData {
    /// The run's constants as the host gave them.
    pub rc: Option<HostValue>,
    /// The root run of the tree this run belongs to.
    pub root_run_id: Option<String>,
    /// The host's cancel event; `None` and an event take different paths.
    pub cancel_event: Option<Arc<dyn CancelEventPort>>,
    /// The lock the run's tools share, as the host gave it.
    pub tool_shared_state_lock: Option<HostValue>,
    /// The ledger of the run's background work.
    pub run_work_ledger: Option<Arc<dyn RunWorkLedgerState>>,
    /// Where the run's recovery budget lives; `None` until the first use
    /// gives the state a [`NativeRecoveryBudget`] (see
    /// [`RunScopedData::recovery_budget_slot`]).
    pub recovery_budget: Option<Arc<dyn RecoveryBudgetState>>,
    /// The concurrency budget of the run tree's subagents.
    pub subagent_tree_budget: Option<Arc<dyn SubagentTreeBudgetState>>,
    /// The executing child's tree-budget permit.
    pub subagent_tree_permit: Option<HostValue>,
    /// The same permit as the crate drives it, read off the host's object
    /// when it is the native one; `None` for no permit or a foreign one.
    pub subagent_tree_permit_native: Option<Arc<dyn SubagentTreePermitState>>,
    /// The advisory per-tool call caps.
    pub tool_call_soft_caps: IndexMap<String, i64>,
    /// The calls counted against those caps and their warnings.
    pub tool_call_soft_cap_state: ToolCallSoftCapState,
    /// The current streak of one tool failing the same way.
    pub consecutive_error: Option<ConsecutiveErrorStreak>,
    /// The current streak of transport failures.
    pub transport_down: Option<SignatureStreak>,
    /// Whether the transport-down notice is due before the next request.
    pub transport_down_injection_pending: bool,
    /// The current streak of string-type argument errors of one tool.
    pub string_type: Option<ToolStreak>,
    /// The run's tool preconditions already met.
    pub satisfied_preconditions: BTreeSet<String>,
    /// The permission grants the session gave during the run.
    pub session_grants: Vec<HostValue>,
    /// `tool_error_counter`: the host's `IRunToolErrorCounter`, as the
    /// dispatcher calls it.
    pub tool_error_counter: Option<Arc<dyn crate::ports::stores::RunToolErrorCounter>>,
    /// `refused_call_counter`: the host's `IRunRefusedCallCounter`, as the
    /// wind-down's refusals report to it.
    pub refused_call_counter: Option<Arc<dyn crate::ports::stores::RunRefusedCallCounter>>,
    /// The calibrated drift margin the host wired onto the run; `None`
    /// for a run without one.
    pub adaptive_safety_band: Option<Arc<dyn AdaptiveSafetyBandState>>,
    /// Metadata the run carries for its tools.
    pub run_metadata: MetaMap,
    /// What the host stored on the state for itself.
    pub host: MetaMap,
    /// The way to the host's own object of this state, when it has one.
    pub host_sync: Option<Arc<dyn RunStateHostSync>>,
    /// The name of a tree allowance (`run_work_ledger`,
    /// `subagent_tree_budget`) the host's object holds as an object the
    /// crate cannot read (not the native type): the handle's value is then
    /// not the host's, and a snapshot refuses rather than state the wrong
    /// one.
    pub foreign_allowance: Option<&'static str>,
    /// The tree allowances the host's object was last seen holding (put
    /// there by the host, or by the crate when it minted or restored one).
    /// A field the host has since set to `None` while the handle still
    /// holds that same allowance is the host dropping it: the handle drops
    /// it too, and the next `ensure_*` mints a fresh one, as the
    /// reference's would.
    pub allowances_on_host: AllowancesOnHost,
}

/// See [`RunScopedData::allowances_on_host`].
#[derive(Clone, Default)]
pub struct AllowancesOnHost {
    /// The ledger of the run's background work.
    pub run_work_ledger: Option<Arc<dyn RunWorkLedgerState>>,
    /// The concurrency budget of the run tree's subagents.
    pub subagent_tree_budget: Option<Arc<dyn SubagentTreeBudgetState>>,
}

/// The host's object of a run state, kept in step with the handle at the
/// boundaries where the crate reads or writes it. An error says the two
/// could not be kept in step; the caller fails with it rather than run on
/// state one side never saw.
pub trait RunStateHostSync: Send + Sync {
    /// Read into the handle what the host's object holds now.
    fn pull(&self, cx: &crate::ports::drive::CallCx) -> Result<(), PortError>;
    /// Write into the host's object what the crate wrote into the handle.
    fn push(&self, cx: &crate::ports::drive::CallCx) -> Result<(), PortError>;
}

impl fmt::Debug for RunScopedData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunScopedData")
            .field("root_run_id", &self.root_run_id)
            .field("cancel_event", &self.cancel_event.is_some())
            .field("run_work_ledger", &self.run_work_ledger)
            .field("recovery_budget", &self.recovery_budget)
            .field("subagent_tree_budget", &self.subagent_tree_budget)
            .field("tool_call_soft_caps", &self.tool_call_soft_caps)
            .field("consecutive_error", &self.consecutive_error)
            .field("transport_down", &self.transport_down)
            .field(
                "transport_down_injection_pending",
                &self.transport_down_injection_pending,
            )
            .field("string_type", &self.string_type)
            .field("satisfied_preconditions", &self.satisfied_preconditions)
            .finish_non_exhaustive()
    }
}

/// A copy of the cells a parallel batch must not decide the order of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TranscriptOrderedState {
    /// The current streak of one tool failing the same way.
    pub consecutive_error: Option<ConsecutiveErrorStreak>,
    /// The current streak of transport failures.
    pub transport_down: Option<SignatureStreak>,
    /// Whether the transport-down notice is due.
    pub transport_down_injection_pending: bool,
    /// The current streak of string-type argument errors.
    pub string_type: Option<ToolStreak>,
    /// The tool preconditions already met.
    pub satisfied_preconditions: BTreeSet<String>,
    /// The calls counted against the soft caps.
    pub soft_cap_counts: IndexMap<String, i64>,
}

impl RunScopedData {
    /// Drop the streaks and the one-shot signal that goes with them; the
    /// soft-cap state starts over, keeping its lock.
    pub fn clear_run_scoped_streaks(&mut self) {
        self.consecutive_error = None;
        self.transport_down = None;
        self.transport_down_injection_pending = false;
        self.string_type = None;
        self.tool_call_soft_cap_state = ToolCallSoftCapState {
            lock: self.tool_call_soft_cap_state.lock.clone(),
            lock_unusable: self.tool_call_soft_cap_state.lock_unusable,
            lock_minted: self.tool_call_soft_cap_state.lock_minted,
            ..ToolCallSoftCapState::default()
        };
    }

    /// Copy the cells whose meaning is "in the order the model asked".
    pub fn transcript_state(&self) -> TranscriptOrderedState {
        TranscriptOrderedState {
            consecutive_error: self.consecutive_error.clone(),
            transport_down: self.transport_down.clone(),
            transport_down_injection_pending: self.transport_down_injection_pending,
            string_type: self.string_type.clone(),
            satisfied_preconditions: self.satisfied_preconditions.clone(),
            soft_cap_counts: self.tool_call_soft_cap_state.counts.clone(),
        }
    }

    /// Put the cells back the way [`RunScopedData::transcript_state`] found them.
    pub fn restore_transcript_state(&mut self, saved: &TranscriptOrderedState) {
        self.consecutive_error = saved.consecutive_error.clone();
        self.transport_down = saved.transport_down.clone();
        self.transport_down_injection_pending = saved.transport_down_injection_pending;
        self.string_type = saved.string_type.clone();
        self.satisfied_preconditions = saved.satisfied_preconditions.clone();
        self.tool_call_soft_cap_state.counts = saved.soft_cap_counts.clone();
    }

    /// Where the run's recovery budget lives, a [`NativeRecoveryBudget`]
    /// made here if the state has none. Its operations are called after
    /// this state's lock is let go (a host's budget takes the host's lock).
    pub fn recovery_budget_slot(&mut self) -> Arc<dyn RecoveryBudgetState> {
        self.recovery_budget
            .get_or_insert_with(|| NativeRecoveryBudget::new(None))
            .clone()
    }

    /// The tree's work ledger, minted here if the run has none.
    pub fn ensure_run_work_ledger(
        &mut self,
        allowances: &dyn RunAllowances,
    ) -> Arc<dyn RunWorkLedgerState> {
        self.run_work_ledger
            .get_or_insert_with(|| allowances.mint_run_work_ledger())
            .clone()
    }

    /// The tree's concurrency budget, minted at first fan-out.
    pub fn ensure_subagent_tree_budget(
        &mut self,
        capacity: i64,
        allowances: &dyn RunAllowances,
    ) -> Arc<dyn SubagentTreeBudgetState> {
        self.subagent_tree_budget
            .get_or_insert_with(|| allowances.subagent_tree_budget(capacity))
            .clone()
    }

    /// Restore what [`RunScopedState::to_snapshot`] stated, leaving the rest
    /// alone; a tree budget already present is kept.
    ///
    /// The recovery budget is restored where it lives; a host's budget is
    /// reached through the host, so this is not called under the lock of a
    /// [`RunScopedState`] holding this data.
    pub fn apply_snapshot(
        &mut self,
        payload: &Value,
        allowances: &dyn RunAllowances,
    ) -> Result<(), PortError> {
        let Value::Object(payload) = payload else {
            return Ok(());
        };
        if let Some(Value::Object(ledger)) = payload.get("run_work_ledger") {
            self.run_work_ledger = Some(allowances.run_work_ledger_from_snapshot(ledger));
        }
        if let Some(restored) = payload
            .get("recovery_budget")
            .and_then(RecoveryBudget::from_dict)
        {
            self.recovery_budget_slot().restore(None, restored)?;
        }
        if let Some(Value::Object(budget)) = payload.get("subagent_tree_budget")
            && let Some(capacity) = count_of(budget.get("capacity"))
            && self.subagent_tree_budget.is_none()
        {
            self.subagent_tree_budget = Some(allowances.subagent_tree_budget(capacity));
        }
        Ok(())
    }
}

/// The per-run state, shared by reference.
#[derive(Clone)]
pub struct RunScopedState(Arc<LevelLock<RunScopedData>>);

impl RunScopedState {
    /// A fresh state holding `data`.
    pub fn new(data: RunScopedData) -> Self {
        Self(Arc::new(LevelLock::new(Level::Cell, data)))
    }

    /// Read into the handle what the host's object of this state holds now;
    /// nothing for a state the crate made.
    pub fn pull_from_host(&self, cx: &crate::ports::drive::CallCx) -> Result<(), PortError> {
        match self.with(|d| d.host_sync.clone()) {
            Some(sync) => sync.pull(cx),
            None => Ok(()),
        }
    }

    /// Write into the host's object what the crate wrote into the handle.
    pub fn push_to_host(&self, cx: &crate::ports::drive::CallCx) -> Result<(), PortError> {
        match self.with(|d| d.host_sync.clone()) {
            Some(sync) => sync.push(cx),
            None => Ok(()),
        }
    }

    /// Read or change the data, synchronously, under the state's lock.
    pub fn with<R>(&self, f: impl FnOnce(&mut RunScopedData) -> R) -> R {
        self.0.with(f)
    }

    /// State the allowances a resumed run must not be handed afresh
    /// (`run_state.to_snapshot()`).
    ///
    /// Only the handles are read under this state's lock. The shared ledger
    /// and the tree budget take a lock of their own at the same level, so
    /// they are read after this one is let go; asking them under it is a
    /// lock-order panic. A host's recovery budget that fails to state its
    /// values fails the snapshot.
    pub fn to_snapshot(&self) -> Result<Map<String, Value>, PortError> {
        let (ledger, budget, recovery) = self.with(|data| {
            (
                data.run_work_ledger.clone(),
                data.subagent_tree_budget.clone(),
                data.recovery_budget.clone(),
            )
        });
        let recovery = match recovery {
            Some(slot) => slot.values(None)?.map(|budget| budget.to_dict()),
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

    /// Restore what [`RunScopedState::to_snapshot`] stated. The allowances
    /// are made before the lock is taken, so a constructor of theirs that
    /// locks cannot run under it. A host's recovery budget that refuses the
    /// restore fails it.
    pub fn apply_snapshot(
        &self,
        payload: &Value,
        allowances: &dyn RunAllowances,
    ) -> Result<(), PortError> {
        let Value::Object(map) = payload else {
            return Ok(());
        };
        let ledger = match map.get("run_work_ledger") {
            Some(Value::Object(ledger)) => Some(allowances.run_work_ledger_from_snapshot(ledger)),
            _ => None,
        };
        let capacity = match map.get("subagent_tree_budget") {
            Some(Value::Object(budget)) => count_of(budget.get("capacity")),
            _ => None,
        };
        let budget = capacity.map(|capacity| allowances.subagent_tree_budget(capacity));
        let recovery = map
            .get("recovery_budget")
            .and_then(RecoveryBudget::from_dict);
        let slot = self.with(|data| {
            if let Some(ledger) = ledger {
                data.run_work_ledger = Some(ledger);
            }
            if data.subagent_tree_budget.is_none() {
                data.subagent_tree_budget = budget;
            }
            recovery.is_some().then(|| data.recovery_budget_slot())
        });
        if let (Some(slot), Some(recovery)) = (slot, recovery) {
            slot.restore(None, recovery)?;
        }
        Ok(())
    }

    /// The same state (`is`), not an equal one.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Default for RunScopedState {
    fn default() -> Self {
        Self::new(RunScopedData::default())
    }
}

impl PartialEq for RunScopedState {
    fn eq(&self, other: &Self) -> bool {
        self.ptr_eq(other)
    }
}

impl fmt::Debug for RunScopedState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RunScopedState({:p})", Arc::as_ptr(&self.0))
    }
}
