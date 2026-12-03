// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/turn_policy.py @ ea08fcd: where a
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

/// `TurnContext.stream_cut_reason` of a round the run stopped reading because
/// it had only reasoned, up to `reasoning_only_stream_cut_ratio` of its output
/// cap, without beginning an answer or a tool call.
pub const STREAM_CUT_REASONING_ONLY: &str = "reasoning_only";

str_enum!(
    /// The seams of one turn at which policies are consulted.
    TurnCoordinate {
        /// Before the turn opens its stream — where the bounds of a run are read.
        TurnStart = "turn_start",
        /// Just after this assistant message is counted, where the turn cap bites.
        TurnBudget = "turn_budget",
        /// The stream closed having produced nothing usable.
        EmptyModelTurn = "empty_model_turn",
        /// The round ended because the output budget ran out, mid-sentence or mid-way through a
        /// tool call's arguments.
        OutputTruncated = "output_truncated",
        /// A stream attempt raised instead of finishing — the seam where a run decides between
        /// another endpoint, another attempt, and giving up.
        StreamFailed = "stream_failed",
        /// An assistant turn completed, whether or not it called tools.
        TurnEnd = "turn_end",
        /// The round came back usable, before anything is read off it — where a run decides whether
        /// what came back is the model working or the model repeating itself.
        StreamSettled = "stream_settled",
        /// The round's tool calls are in the transcript and none has been dispatched — the last
        /// moment a call can be refused rather than run.
        ToolCallsReady = "tool_calls_ready",
        /// The model finished with prose and no tool call, before anything is sealed.
        FinishNudge = "finish_nudge",
        /// A finish that carries an answer, before that answer is accepted.
        AnswerFloor = "answer_floor",
        /// The run is about to complete because the model chose to finish.
        VoluntaryFinish = "voluntary_finish",
        /// The run is about to complete because a terminal tool ended the turn.
        TerminalToolFinish = "terminal_tool_finish",
        /// The bottom of a dispatch iteration, before the next one opens.
        IterationEnd = "iteration_end",
        /// Any seam where the turn's next step would be a NEW side effect, and a stop that landed
        /// in the await before it must be seen first.
        CancelCheckpoint = "cancel_checkpoint",
    }
);

str_enum!(
    /// What the loop does after a policy has been consulted.
    TurnDirective {
        /// Nothing happened. Carry on exactly as if the policy were not installed.
        Proceed = "proceed",
        /// Start another assistant message. The loop applies the turn budget and rebuilds the
        /// context the policy asked for, then continues.
        RestartTurn = "restart_turn",
        /// The turn is over. The policy has already emitted its terminal events.
        EndTurn = "end_turn",
    }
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
    /// How many assistant messages this turn has opened.
    pub assistant_message_idx: i64,
    /// Whether a terminal answer has already gone out on this round.
    pub terminal_yielded: bool,
    /// Whether the forced best-effort turn after a stream failure is armed.
    pub backstop_armed: bool,
    /// Whether a policy closed the message as an ordinary one: its calls are answered, and the
    /// next message opens at the top of the loop.
    pub message_closed: bool,
    /// Whether a dispatched call is parked at an approval gate.
    pub approval_pending: bool,
    /// Whether a terminal tool ended the turn.
    pub terminal_tool_completed: bool,
    /// Whether the one nudge towards the terminal tool has been spent.
    pub terminal_nudge_used: bool,
}

/// What one consulted policy asks the loop to do next.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnPolicyOutcome {
    /// The control-flow statement. Everything else here refines it.
    pub directive: TurnDirective,
    /// Grant one more assistant message than the budget currently allows.
    pub extra_turn: bool,
    /// Replace the turn budget outright (a wind-down sets its own).
    pub turn_budget: Option<i64>,
    /// Rebuild the context before the next assistant message opens.
    pub rebuild_context: bool,
    /// Why, for the log — never for control flow.
    pub reason: String,
    /// The calls the turn will actually dispatch, when a policy refused some of what the model
    /// asked for. `None` means "whatever the round produced" — the loop must be able to tell that
    /// apart from an empty list, which is a policy saying the run runs none of them.
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// The turn's flags, shared by the loop and every consultation of the turn.
#[derive(Clone)]
pub struct TurnFlagsCell(Arc<LevelLock<TurnFlags>>);

impl TurnFlagsCell {
    /// A cell holding `flags`.
    pub fn new(flags: TurnFlags) -> Self {
        Self(Arc::new(LevelLock::new(Level::Turn, flags)))
    }

    /// Run `f` on the flags, under the cell's lock.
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
    /// A cell holding `outcome`.
    pub fn new(outcome: TurnPolicyOutcome) -> Self {
        Self(Arc::new(LevelLock::new(Level::Turn, outcome)))
    }

    /// Run `f` on the outcome, under the cell's lock.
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
    /// The run, narrowed to what a policy may touch.
    pub engine: Arc<dyn TurnState>,
    /// The turn-local state shared with the loop.
    pub flags: TurnFlagsCell,
    /// Which seam this consultation is at.
    pub coordinate: TurnCoordinate,
    /// The answer. Each policy writes into a fresh one, so none reads the policy before it; what
    /// the loop reads when the consultation is over is the accumulation — one directive, from the
    /// policy that took the turn, over the grants every policy at the coordinate asked for.
    pub outcome: TurnOutcomeCell,
    /// Whether the round that just closed put visible text in the transcript.
    pub text_emitted: bool,
    /// Whether it produced reasoning.
    pub reasoning_emitted: bool,
    /// Whether a terminal tool is what ended the turn.
    pub terminal_tool_finished: bool,
    /// The number of assistant messages this turn is currently allowed.
    pub turn_budget: i64,
    /// A typed provider failure the turn stored to surface if it ends with no answer, carried with
    /// the terminal kind it should be reported under.
    pub stored_stream_error: Option<(PortError, String)>,
    /// Whether the round that just closed produced tool calls to dispatch.
    pub tool_calls_pending: bool,
    /// The calls themselves, in the order the model asked for them. Empty at every coordinate but
    /// the one that sits between the round and its dispatch, where a policy may still refuse one.
    pub pending_tool_calls: Vec<ToolCall>,
    /// How the round ended, as the provider reported it.
    pub finish_reason: String,
    /// Why the run stopped reading the round before the provider ended it.
    /// [`STREAM_CUT_REASONING_ONLY`] is a round that had only reasoned; its
    /// `finish_reason` reads `length` although the output cap was never
    /// reached. `None` is either a round read to its end or one cut by the
    /// tool-call watch (`stream_tool_call_cut_enabled`), which names no
    /// reason; such a round finishes as `tool_use`.
    pub stream_cut_reason: Option<String>,
    /// What the stream attempt raised, at the seam that answers for it.
    pub stream_error: Option<PortError>,
    /// How much reasoning it produced, in characters.
    pub reasoning_chars: i64,
    /// Whether this round followed tool results — the shape a model that mistakes a tool result for
    /// the last word answers emptily in.
    pub tool_results_ready: bool,
    /// Keep what the round produced before it is retried rather than accepted. A policy that sends
    /// the round round again calls this first, or what the model did produce is lost between
    /// attempts.
    pub record_partial_attempt: Option<TurnCallback>,
    /// Ask the installed policies whether the run has been told to stop, at a seam inside a policy
    /// whose next step would be a NEW side effect. Drains to nothing at every coordinate the loop
    /// does not offer it at; a policy that used it reads :attr:`TurnFlags.terminal_yielded`
    /// afterwards.
    pub cancel_checkpoint: Option<CancelCheckpoint>,
    /// Strip a repeated tail off the round the loop just took, and say what was stripped: the kind
    /// of repetition and how many characters went. The rewrite of the buffers is the loop's — where
    /// the round is held — and what a repetition MEANS for the run is the policy's.
    pub stream_repeat_guard: Option<StreamRepeatGuard>,
    /// Whether the round that just closed dispatched tools. The loop rebuilds the context on its
    /// own way round from one that did, so a policy that asks it to restart there would skip what
    /// that rebuild is bracketed by.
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
            stream_cut_reason: None,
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
            .field("stream_cut_reason", &self.stream_cut_reason)
            .field("reasoning_chars", &self.reasoning_chars)
            .field("tool_results_ready", &self.tool_results_ready)
            .field("dispatched_tools", &self.dispatched_tools)
            .finish_non_exhaustive()
    }
}
