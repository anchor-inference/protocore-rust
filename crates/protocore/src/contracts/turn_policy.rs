// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/turn_policy.py @ 5e0f073: where a
//! product decision about a turn may live. `ITurnState` and `ITurnPolicy`
//! are port traits (`crate::ports::policy`); this module holds the values a
//! consultation carries.
//!
//! The reference hands a policy one `TurnContext` whose `flags` and
//! `outcome` the policy changes in place and the loop reads afterwards. Here
//! those two are shared cells ([`TurnFlagsCell`], [`TurnOutcomeCell`]): a
//! clone of the context shares them, and each is reached inside a
//! synchronous closure under its own lock - one at a time, never both at once.

use std::fmt;
use std::sync::Arc;

use crate::contracts::types::{ToolCall, str_enum};
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortError;
use crate::ports::contract::TurnEvent;
use crate::ports::drive::PortStream;
use crate::ports::policy::TurnState;

str_enum!(
    /// The seams of one turn at which policies are consulted.
    TurnCoordinate {
        TurnStart = "turn_start",
        TurnBudget = "turn_budget",
        EmptyModelTurn = "empty_model_turn",
        OutputTruncated = "output_truncated",
        StreamFailed = "stream_failed",
        TurnEnd = "turn_end",
        StreamSettled = "stream_settled",
        ToolCallsReady = "tool_calls_ready",
        FinishNudge = "finish_nudge",
        AnswerFloor = "answer_floor",
        VoluntaryFinish = "voluntary_finish",
        TerminalToolFinish = "terminal_tool_finish",
        IterationEnd = "iteration_end",
        CancelCheckpoint = "cancel_checkpoint",
    }
);

str_enum!(
    /// What the loop does after a policy has been consulted.
    TurnDirective { Proceed = "proceed", RestartTurn = "restart_turn", EndTurn = "end_turn" }
);

#[allow(clippy::derivable_impls)] // the enum is declared by str_enum!, which takes no #[default]
impl Default for TurnDirective {
    fn default() -> Self {
        Self::Proceed
    }
}

/// Turn-local state that both the loop and its policies read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnFlags {
    pub assistant_message_idx: i64,
    pub terminal_yielded: bool,
    pub backstop_armed: bool,
    pub approval_pending: bool,
    pub terminal_tool_completed: bool,
    pub terminal_nudge_used: bool,
}

/// What one consulted policy asks the loop to do next.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnPolicyOutcome {
    pub directive: TurnDirective,
    pub extra_turn: bool,
    pub turn_budget: Option<i64>,
    pub rebuild_context: bool,
    pub reason: String,
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// The turn's flags, shared by the loop and every consultation of the turn.
#[derive(Clone)]
pub struct TurnFlagsCell(Arc<LevelLock<TurnFlags>>);

impl TurnFlagsCell {
    pub fn new(flags: TurnFlags) -> Self {
        Self(Arc::new(LevelLock::new(Level::Turn, flags)))
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut TurnFlags) -> R) -> R {
        self.0.with(f)
    }

    /// The flags as they are now.
    pub fn snapshot(&self) -> TurnFlags {
        self.with(|flags| flags.clone())
    }
}

impl fmt::Debug for TurnFlagsCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TurnFlagsCell({:p})", Arc::as_ptr(&self.0))
    }
}

/// The outcome of one consultation, written by the policy, read by the loop.
#[derive(Clone)]
pub struct TurnOutcomeCell(Arc<LevelLock<TurnPolicyOutcome>>);

impl TurnOutcomeCell {
    pub fn new(outcome: TurnPolicyOutcome) -> Self {
        Self(Arc::new(LevelLock::new(Level::Turn, outcome)))
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut TurnPolicyOutcome) -> R) -> R {
        self.0.with(f)
    }

    /// The outcome as it is now.
    pub fn snapshot(&self) -> TurnPolicyOutcome {
        self.with(|outcome| outcome.clone())
    }

    /// Whether `other` is this cell (a clone of it), not just an equal
    /// outcome.
    pub fn same_cell(&self, other: &TurnOutcomeCell) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Default for TurnOutcomeCell {
    fn default() -> Self {
        Self::new(TurnPolicyOutcome::default())
    }
}

impl fmt::Debug for TurnOutcomeCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TurnOutcomeCell({:p})", Arc::as_ptr(&self.0))
    }
}

/// A callback the loop offers at a coordinate (`record_partial_attempt`):
/// what it raises leaves the policy that called it.
pub type TurnCallback = Arc<dyn Fn() -> Result<(), PortError> + Send + Sync>;
/// The cancel checkpoint the loop offers: an event source.
pub type CancelCheckpoint =
    Arc<dyn Fn() -> Result<Box<dyn PortStream<TurnEvent>>, PortError> + Send + Sync>;
/// The repeat probe the loop offers: the repeated text and its count, if any.
pub type StreamRepeatGuard = Arc<dyn Fn() -> Option<(String, i64)> + Send + Sync>;

/// One consultation: the run, the turn's flags, and what just happened.
/// A callback the loop did not offer at this coordinate is `None`, which
/// does what the reference's default does (nothing, no events, no repeat).
#[derive(Clone)]
#[non_exhaustive]
pub struct TurnContext {
    pub engine: Arc<dyn TurnState>,
    pub flags: TurnFlagsCell,
    pub coordinate: TurnCoordinate,
    pub outcome: TurnOutcomeCell,
    pub text_emitted: bool,
    pub reasoning_emitted: bool,
    pub terminal_tool_finished: bool,
    pub turn_budget: i64,
    pub stored_stream_error: Option<(PortError, String)>,
    pub tool_calls_pending: bool,
    pub pending_tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
    pub stream_error: Option<PortError>,
    pub reasoning_chars: i64,
    pub tool_results_ready: bool,
    pub record_partial_attempt: Option<TurnCallback>,
    pub cancel_checkpoint: Option<CancelCheckpoint>,
    pub stream_repeat_guard: Option<StreamRepeatGuard>,
    pub dispatched_tools: bool,
}

impl TurnContext {
    /// A consultation at `coordinate` with every optional field at its default.
    pub fn new(
        engine: Arc<dyn TurnState>,
        flags: TurnFlagsCell,
        coordinate: TurnCoordinate,
    ) -> Self {
        Self {
            engine,
            flags,
            coordinate,
            outcome: TurnOutcomeCell::default(),
            text_emitted: false,
            reasoning_emitted: false,
            terminal_tool_finished: false,
            turn_budget: 0,
            stored_stream_error: None,
            tool_calls_pending: false,
            pending_tool_calls: Vec::new(),
            finish_reason: String::new(),
            stream_error: None,
            reasoning_chars: 0,
            tool_results_ready: false,
            record_partial_attempt: None,
            cancel_checkpoint: None,
            stream_repeat_guard: None,
            dispatched_tools: false,
        }
    }

    /// Run the loop's `record_partial_attempt`, when it offered one; what
    /// it raised is the policy's to raise.
    pub fn record_partial_attempt(&self) -> Result<(), PortError> {
        match &self.record_partial_attempt {
            Some(callback) => callback(),
            None => Ok(()),
        }
    }

    /// The loop's repeat probe, when it offered one.
    pub fn stream_repeat(&self) -> Option<(String, i64)> {
        self.stream_repeat_guard.as_ref().and_then(|guard| guard())
    }
}

impl fmt::Debug for TurnContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnContext")
            .field("coordinate", &self.coordinate)
            .field("flags", &self.flags)
            .field("outcome", &self.outcome)
            .field("text_emitted", &self.text_emitted)
            .field("reasoning_emitted", &self.reasoning_emitted)
            .field("terminal_tool_finished", &self.terminal_tool_finished)
            .field("turn_budget", &self.turn_budget)
            .field("tool_calls_pending", &self.tool_calls_pending)
            .field("finish_reason", &self.finish_reason)
            .field("reasoning_chars", &self.reasoning_chars)
            .field("tool_results_ready", &self.tool_results_ready)
            .field("dispatched_tools", &self.dispatched_tools)
            .finish_non_exhaustive()
    }
}
