// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/__init__.py @ 5e0f073.
//!
//! The turn policies and the order the core consults them in. Each module of
//! this package holds one product decision that used to be a branch inside
//! the turn driver. The order is declared once, in [`TURN_POLICY_ORDER`], and
//! it is the core's, not the caller's: an unsealed file is sealed *before* the
//! guard that asks whether the turn produced an answer, because a seal
//! produces one.
//!
//! A [`TurnPolicyRegistry`] consults, in order, every policy registered at the
//! coordinate, and stops at the first one that answers anything but
//! [`TurnDirective::Proceed`].
//!
//! # How a policy is written here
//!
//! A reference policy is an async generator over a `TurnContext`: it yields
//! the events the loop forwards and writes its answer to `turn.outcome`. A
//! native policy is a [`NativeTurnPolicy`]: an async `apply` that hands each
//! event to an [`EventSink`] at the moment it is produced (the same lockstep
//! as the generator: the policy resumes when the consumer has taken the
//! event) and writes its answer to `turn.outcome`. [`DriveSink`] is the sink
//! over the drive's own emit; [`VecSink`] collects, for tests.
//!
//! What a policy needs from the loop that the loop owns (its primitives:
//! dispatching a tool, closing a run with a terminal answer, building the
//! wire identity of an event) is a *seam trait* of the policy's module
//! (`RunCeilingsSeams`, ...). The reference passes these as dozens of
//! callables built in `runtime/query.py`; here the loop implements one trait
//! per policy, and a method that is a generator there takes an [`EventSink`]
//! here. Nothing in this package calls the loop except through those traits.
//!
//! A policy a host installs (a [`TurnPolicy`] port) is adapted to a
//! [`NativeTurnPolicy`] by [`HostTurnPolicy`].

pub mod answer_floor;
pub mod cancellation;
pub mod compaction;
pub mod effort_classifier;
pub mod empty_completion;
pub mod empty_model_turn;
pub mod longfile;
pub mod output_cap;
pub mod provider_failure;
pub mod repeat_guard;
pub mod run_ceilings;
pub mod run_settled;
pub mod sibling_walk;
pub mod soft_stop_causes;
pub mod terminal_nudge;
pub mod terminal_tool_finish;
pub mod truncated_tool_call;
pub mod turn_context;

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::contracts::turn_policy::{
    TurnContext, TurnCoordinate, TurnDirective, TurnOutcomeCell, TurnPolicyOutcome,
};
use crate::contracts::types::ToolCall;
use crate::exec::emitter::Closed;
use crate::ports::contract::TurnEvent;
use crate::ports::drive::{CallCx, PortStream};
use crate::ports::policy::{TurnPolicy, TurnState};
use crate::ports::{PortError, PortFuture};

/// The order the core consults policies in, whatever order they were built in.
/// A name absent from this tuple is not a policy this core knows about, and
/// the registry says so at construction rather than at the seam.
pub const TURN_POLICY_ORDER: [&str; 13] = [
    "longfile_convergence",
    "run_ceilings",
    "empty_model_turn",
    "truncated_tool_call_recovery",
    "output_cap_recovery",
    "terminal_nudge",
    "answer_floor",
    "empty_completion_guard",
    "terminal_tool_finish",
    "per_iteration_compaction",
    "stream_loop_guard",
    "provider_failure",
    "cancellation",
];

/// A policy was registered under a name the core's order does not carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownTurnPolicyError {
    /// The name it was registered under.
    pub name: String,
}

impl std::fmt::Display for UnknownTurnPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = crate::prompts::str_repr(&self.name);
        write!(
            f,
            "unknown turn policy {name}: add it to TURN_POLICY_ORDER, which is what fixes where \
             it runs relative to the others"
        )
    }
}

impl std::error::Error for UnknownTurnPolicyError {}

/// A policy answered a coordinate with a directive that seam cannot obey.
///
/// A finish is not a place the loop can be sent back from: the tool that
/// ended the run has already produced its result and the history it left is
/// the run's last word. A policy that asks for a restart there is asking for
/// something the loop would have to drop on the floor, and dropping it quietly
/// is how a directive comes to mean nothing.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "turn policy answered '{coordinate}' with '{directive}': this seam honours 'proceed' and \
     'end_turn' only",
    coordinate = coordinate.as_str(),
    directive = directive.as_str()
)]
#[non_exhaustive]
pub struct UnsupportedTurnDirectiveError {
    /// The coordinate it was returned at.
    pub coordinate: TurnCoordinate,
    /// The directive that coordinate does not take.
    pub directive: TurnDirective,
}

impl UnsupportedTurnDirectiveError {
    /// The error of `directive` at `coordinate`.
    pub fn new(coordinate: TurnCoordinate, directive: TurnDirective) -> Self {
        Self {
            coordinate,
            directive,
        }
    }
}

/// Why a policy stopped before it finished.
#[derive(Clone, Debug, thiserror::Error)]
pub enum PolicyStop {
    /// The consumer closed the event stream: the turn runs its teardown and
    /// emits nothing more (the reference's `GeneratorExit` at a `yield`).
    #[error("the event consumer closed the stream")]
    Closed,
    /// A port the policy called raised: the exception goes up as itself.
    #[error(transparent)]
    Port(#[from] PortError),
}

impl From<Closed> for PolicyStop {
    fn from(_: Closed) -> Self {
        PolicyStop::Closed
    }
}

/// Await a port call the way the turn does: when the drive is cancelled
/// meanwhile the call is cancelled and awaited, and the outcome is the
/// `CancelledError` the awaiting coroutine would see.
pub async fn await_port<T: Send>(cx: &CallCx, call: PortFuture<'_, T>) -> Result<T, PortError> {
    match crate::exec::cancel::cancellable_task(cx.cancel(), call).await {
        Ok(outcome) => outcome,
        Err(_) => Err(PortError::cancelled()),
    }
}

/// An [`LlmError`](crate::contracts::llm::LlmError) as the exception a port raises: its class chain, its message
/// and the error itself as the origin, so a reader that wants the native value
/// finds it (`LLMProviderError(detail)`, `MaxOutputTokensExhausted(message)`).
pub fn llm_port_error(error: crate::contracts::llm::LlmError) -> PortError {
    let raised = crate::ports::Raised::new(error.kind.class_chain(), error.message.clone())
        .with_origin(crate::ports::HostValue::new(error));
    PortError::Exception(raised)
}

/// A terminal of the loop driven for an exception (`TerminalEmitter` called as
/// `terminal(engine, exc, kind=kind)`): the failure that ends the run and the
/// kind that names it; its events go to the sink.
pub type LlmTerminal = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a PortError,
            &'a str,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync,
>;

/// An [`LlmTerminal`] from a closure.
pub fn llm_terminal<F>(f: F) -> LlmTerminal
where
    F: for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a PortError,
            &'a str,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// The turn's cancel checkpoint (`async for event in turn.cancel_checkpoint()`):
/// what the loop offers there goes to the sink; at a coordinate the loop offers
/// none, it drains to nothing.
pub async fn cancel_checkpoint(
    cx: &CallCx,
    turn: &TurnContext,
    out: &mut dyn EventSink,
) -> PolicyResult {
    let Some(checkpoint) = &turn.cancel_checkpoint else {
        return Ok(());
    };
    let mut stream = checkpoint()?;
    pump(cx, &mut *stream, out).await
}

/// What a policy returns: it has said everything through the sink and
/// `turn.outcome`, or it stopped.
pub type PolicyResult<T = ()> = Result<T, PolicyStop>;

/// Where a policy's events go, one at a time.
///
/// `emit` is the reference's `yield event`: it returns when the consumer has
/// taken the event and asked for the next one. Under it a policy holds no
/// native lock (see [`crate::exec::lock`]).
pub trait EventSink: Send {
    /// Hand `event` to the consumer and wait until it took it.
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>>;
}

/// The drive's own sink: events go to the consumer of the drive.
pub struct DriveSink<'a> {
    cx: &'a CallCx,
}

impl<'a> DriveSink<'a> {
    /// The sink of the drive `cx` runs in.
    pub fn new(cx: &'a CallCx) -> Self {
        Self { cx }
    }
}

impl EventSink for DriveSink<'_> {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        self.cx.emit(event)
    }
}

/// A sink that keeps what it is given. The sink of the policies' own tests.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct VecSink {
    /// The events, in order.
    pub events: Vec<TurnEvent>,
}

impl EventSink for VecSink {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        self.events.push(event);
        Box::pin(std::future::ready(Ok(())))
    }
}

/// A sink that hands everything on to another and keeps a copy of nothing.
impl<S: EventSink + ?Sized> EventSink for &mut S {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        (**self).emit(event)
    }
}

/// One product decision about a turn, consulted at named seams
/// (`ITurnPolicy`, `contracts/turn_policy.py:306`).
pub trait NativeTurnPolicy: Send + Sync {
    /// The policy's identity, and its place in the core's fixed order.
    fn name(&self) -> &str;

    /// The seams at which this policy wants to be consulted.
    fn coordinates(&self) -> &[TurnCoordinate];

    /// Run at `turn.coordinate`, handing the events the loop forwards to
    /// `out` as they happen. Whatever the loop must do next is written to
    /// `turn.outcome`.
    ///
    /// Never called with a native lock held; the policy takes none across an
    /// `.await`.
    fn apply<'a>(
        &'a self,
        cx: &'a CallCx,
        turn: &'a TurnContext,
        out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult>;
}

/// A question about the run the loop already knows how to answer, or a
/// change to it (`Callable[[Any], T]`): the run goes in as the narrowed view
/// a policy reads. A loop that needs more than that view captures its own
/// handle to the run and ignores the argument.
pub type RunFn<T> = Arc<dyn Fn(&CallCx, &dyn TurnState) -> Result<T, PortError> + Send + Sync>;

/// A [`RunFn`] about one tool call of the round.
pub type CallFn<T> =
    Arc<dyn Fn(&CallCx, &dyn TurnState, &ToolCall) -> Result<T, PortError> + Send + Sync>;

/// A [`RunFn`] about the tool calls of the round.
pub type CallsFn<T> =
    Arc<dyn Fn(&CallCx, &dyn TurnState, &[ToolCall]) -> Result<T, PortError> + Send + Sync>;

/// A [`RunFn`] that takes a path or a mode, when there is one.
pub type MaybeStrFn<T> =
    Arc<dyn Fn(&CallCx, &dyn TurnState, Option<&str>) -> Result<T, PortError> + Send + Sync>;

/// A yes/no question about the run that the loop already knows how to answer
/// (`RunPredicate`).
pub type RunPredicate = RunFn<bool>;

/// Append a message to the run's history (`HistoryAppender`). The loop owns
/// what the text is; a policy owns the decision that the moment calls for it.
pub type HistoryAppender = RunFn<()>;

/// A state-change event that reports no transition (`StateChangeEmitter`): a
/// policy saying something happened, at a run that stayed where it was. The
/// loop builds it because building it needs the wire identity of the round.
pub type StateChangeEmitter =
    Arc<dyn Fn(&CallCx, &dyn TurnState, &str) -> Result<TurnEvent, PortError> + Send + Sync>;

/// A callable of the loop that is an async generator in the reference
/// (`Callable[[Any], AsyncIterator[TurnEvent]]`): it hands its events to the
/// sink as it produces them and is done when it returns.
pub type EventSource = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync,
>;

/// An [`EventSource`] from a closure; the closure's lifetimes are inferred
/// as the type of the alias needs them.
pub fn event_source<F>(f: F) -> EventSource
where
    F: for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// One of the run's own bounded counts, reachable without owning the run.
///
/// A policy owns the decision the count feeds, not the field it lives in: the
/// field stays an attribute of the run, and the policy is handed the three
/// things it may do to it.
#[derive(Clone)]
pub struct RunCounter {
    /// How much of the count is spent.
    pub read: RunFn<i64>,
    /// Spend one, and say which one this was.
    pub charge: RunFn<i64>,
    /// Give the whole count back.
    pub reset: RunFn<()>,
}

/// A policy the host installed (`ports::policy::TurnPolicy`), as a native one.
///
/// `name` and `coordinates` are read once, when the turn assembles its set
/// of policies at its start ([`HostTurnPolicy::connect`]); `apply` pumps the
/// async iterator the host returns into the sink.
pub struct HostTurnPolicy {
    inner: Arc<dyn TurnPolicy>,
    name: String,
    coordinates: Vec<TurnCoordinate>,
}

impl HostTurnPolicy {
    /// The host's policy `inner`, its name and coordinates read now.
    pub fn connect(cx: &CallCx, inner: Arc<dyn TurnPolicy>) -> Result<Self, PortError> {
        let name = inner.name(cx)?;
        let coordinates = inner.coordinates(cx)?;
        Ok(Self {
            inner,
            name,
            coordinates,
        })
    }
}

impl NativeTurnPolicy for HostTurnPolicy {
    fn name(&self) -> &str {
        &self.name
    }

    fn coordinates(&self) -> &[TurnCoordinate] {
        &self.coordinates
    }

    fn apply<'a>(
        &'a self,
        cx: &'a CallCx,
        turn: &'a TurnContext,
        out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(async move {
            let mut stream = self.inner.apply(cx, turn.clone())?;
            pump(cx, &mut *stream, out).await
        })
    }
}

/// `async for event in stream: yield event`: every event of a host's async
/// iterator goes to the sink as it arrives. When the consumer has closed the
/// stream the iterator is closed with it (`aclose`) and the policy stops; an
/// iterator that raised is finished, so there is nothing to close.
pub async fn pump(
    cx: &CallCx,
    stream: &mut dyn PortStream<TurnEvent>,
    out: &mut dyn EventSink,
) -> PolicyResult {
    loop {
        let Some(event) = await_port(cx, stream.next(cx)).await? else {
            return Ok(());
        };
        if out.emit(event).await.is_err() {
            await_port(cx, stream.aclose(cx)).await?;
            return Err(PolicyStop::Closed);
        }
    }
}

/// The installed policies, indexed by coordinate, ordered by the core.
#[derive(Clone, Default)]
pub struct TurnPolicyRegistry {
    policies: Vec<Arc<dyn NativeTurnPolicy>>,
}

impl TurnPolicyRegistry {
    /// The registry of `policies`, in the order [`TURN_POLICY_ORDER`] fixes
    /// (policies of one name keep the order they were given in). A name the
    /// order does not carry is an [`UnknownTurnPolicyError`].
    pub fn new(
        policies: impl IntoIterator<Item = Arc<dyn NativeTurnPolicy>>,
    ) -> Result<Self, UnknownTurnPolicyError> {
        let mut ordered = Vec::new();
        for policy in policies {
            let index = order_index(policy.name())?;
            ordered.push((index, policy));
        }
        // `sorted` of the reference is stable; so is this.
        ordered.sort_by_key(|(index, _)| *index);
        Ok(Self {
            policies: ordered.into_iter().map(|(_, policy)| policy).collect(),
        })
    }

    /// Every installed policy, in the order they are consulted.
    pub fn policies(&self) -> &[Arc<dyn NativeTurnPolicy>] {
        &self.policies
    }

    /// This set with `other`'s policies substituted in by name.
    ///
    /// A policy of `other` displaces the one this set carries under the same
    /// name, and a name this set does not carry is added. Nothing is removed:
    /// substitution is how a decision is replaced, and a set that replaced the
    /// whole registry would take the core's own bounds with it.
    pub fn merged_with(&self, other: &TurnPolicyRegistry) -> Self {
        let mut by_name: Vec<Arc<dyn NativeTurnPolicy>> = Vec::new();
        for policy in self.policies.iter().chain(other.policies.iter()) {
            // A `dict` keeps the position of a key a later value replaces.
            match by_name.iter().position(|kept| kept.name() == policy.name()) {
                Some(at) => by_name[at] = policy.clone(),
                None => by_name.push(policy.clone()),
            }
        }
        Self::new(by_name).expect("the names of two registries were checked at their construction")
    }

    /// The policies consulted at `coordinate`, in order.
    pub fn at(&self, coordinate: TurnCoordinate) -> Vec<Arc<dyn NativeTurnPolicy>> {
        self.policies
            .iter()
            .filter(|policy| policy.coordinates().contains(&coordinate))
            .cloned()
            .collect()
    }

    /// Consult every policy at `turn.coordinate` until one takes the turn.
    ///
    /// Each policy writes into a fresh outcome, so it can never read the one
    /// before it as if it were its own. What the caller reads afterwards in
    /// `turn.outcome` is the accumulation of the consultation, not the last
    /// policy's copy: a directive is a statement about control flow and
    /// belongs to the single policy that took the turn, but `extra_turn`,
    /// `rebuild_context` and `turn_budget` are GRANTS, and a policy that asks
    /// for one while answering `proceed` is asking the loop, not the policy
    /// after it. A reset per policy loses exactly those, and loses them
    /// silently - the grant is still made, the loop simply never hears it.
    ///
    /// With no policy at the coordinate `turn.outcome` is left as it was.
    pub async fn apply(
        &self,
        cx: &CallCx,
        turn: &mut TurnContext,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        self.apply_observed(cx, turn, out, &|_| {}).await
    }

    /// [`apply`](Self::apply), telling `outcome_now` every cell
    /// `turn.outcome` is set to as it is set: a fresh one before each
    /// policy, the consultation's granted one after it (one cell for the
    /// whole consultation, as the reference keeps one `granted` object).
    pub async fn apply_observed(
        &self,
        cx: &CallCx,
        turn: &mut TurnContext,
        out: &mut dyn EventSink,
        outcome_now: &(dyn Fn(&TurnOutcomeCell) + Send + Sync),
    ) -> PolicyResult {
        let mut granted = TurnPolicyOutcome::default();
        let granted_cell = TurnOutcomeCell::default();
        for policy in self.at(turn.coordinate) {
            turn.outcome = TurnOutcomeCell::default();
            outcome_now(&turn.outcome);
            policy.apply(cx, turn, out).await?;
            let spoken = turn.outcome.snapshot();
            granted.extra_turn = granted.extra_turn || spoken.extra_turn;
            granted.rebuild_context = granted.rebuild_context || spoken.rebuild_context;
            if spoken.turn_budget.is_some() {
                granted.turn_budget = spoken.turn_budget;
            }
            if !spoken.reason.is_empty() {
                granted.reason = spoken.reason.clone();
            }
            if spoken.tool_calls.is_some() {
                granted.tool_calls = spoken.tool_calls.clone();
            }
            granted.directive = spoken.directive;
            granted_cell.with(|cell| *cell = granted.clone());
            turn.outcome = granted_cell.clone();
            outcome_now(&turn.outcome);
            if spoken.directive != TurnDirective::Proceed {
                return Ok(());
            }
        }
        Ok(())
    }
}

/// The place of `name` in [`TURN_POLICY_ORDER`] (`_order_index`).
pub fn order_index(name: &str) -> Result<usize, UnknownTurnPolicyError> {
    TURN_POLICY_ORDER
        .iter()
        .position(|known| *known == name)
        .ok_or_else(|| UnknownTurnPolicyError {
            name: name.to_owned(),
        })
}
