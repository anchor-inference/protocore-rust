// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/provider_failure.py @ 5e0f073.
//!
//! What a run does when the provider it is talking to fails mid-stream.
//!
//! Five failure classes reach this policy and they are answered by ranking
//! three recoveries, not by five separate opinions about the same question:
//!
//! 1. **A different endpoint.** A rate limit, a timeout, a stall and most
//!    provider errors say something about the endpoint rather than about the
//!    request, so a healthy sibling on the run's chain beats every other
//!    recovery - including sleeping on the sick one, which is a bet that this
//!    endpoint recovers and the chain exists precisely for the runs where that
//!    bet is wrong. Whether a failure is that kind of failure is a
//!    classification the adapter attached to it; an unclassified error never
//!    moves the chain.
//! 2. **The same endpoint, later.** Only for the two classes that are transient
//!    by definition, bounded per consecutive-failure streak, and only once the
//!    chain has nothing left to offer.
//! 3. **The answer the run already has.** The model has whatever evidence it
//!    gathered and the partial it produced is in the transcript, so one
//!    narrowed turn usually turns that into an answer. The original error is
//!    stashed while that runs: a wind-down that produces nothing must still
//!    report the provider failure rather than completing silently.
//!
//! Two of the classes are outside that ranking. A context window overflow is
//! about the request, so it is answered by shrinking the request. And an
//! unclassified crash is not a provider failure at all - arming a best-effort
//! turn over one would let a later terminal complete "successfully" and swallow
//! the crash, so it stays terminal and the original error is always surfaced.
//!
//! Whatever the failure, an answer the run has already delivered outranks it: a
//! transient error on a forced continuation turn must not bury a reply the
//! reader has already seen.
//!
//! # Where the exception is read
//!
//! The reference tests an exception with `isinstance` against the provider
//! error classes and reads the `classified` verdict the adapter attached. Here
//! [`ErrorReader`] is that read: it answers the [`LlmError`] a port error is,
//! or `None` for anything outside the family. [`super::super::loop_strategies::llm_error_of`]
//! is the reader for errors the native adapters raise.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::run_ceilings::{TerminalEmitter, WindDownBudget, WindDownEntry};
use super::soft_stop_causes as soft_stop;
use super::{EventSink, NativeTurnPolicy, PolicyResult, RunCounter, RunPredicate, await_port};
use crate::contracts::llm::{LlmError, LlmErrorKind, provider_failure_of};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::ports::{PortError, PortFuture};
use crate::runtime::error_kinds::INTERNAL_ERROR_KIND;
use crate::runtime::events::envelope::TurnEvent;

/// Read a port error as a member of the provider-error family (`isinstance(exc,
/// LLMError)` plus `getattr(exc, "classified")`).
pub type ErrorReader = Arc<dyn Fn(&PortError) -> Option<LlmError> + Send + Sync>;

/// Step the run onto the next provider of its chain; the new provider's name,
/// or empty when the chain did not move (`ChainAdvance(engine, exc, kind=...)`).
pub type ChainAdvance = Arc<
    dyn for<'a> Fn(&'a CallCx, &'a dyn TurnState, &'a PortError, &'a str) -> PortFuture<'a, String>
        + Send
        + Sync,
>;

/// Shrink the request that overflowed, in place (`ContextOverflowRecovery(engine,
/// exc)`); its events go to the sink.
pub type ContextOverflowRecovery = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a PortError,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync,
>;

/// Close the run on an answer it already delivered (`PreservedAnswerFinish(engine,
/// reason=...)`); its events go to the sink.
pub type PreservedAnswerFinish = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a str,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync,
>;

/// Say on the wire that the run moved to another provider
/// (`FallbackAnnouncer(engine, advanced_to, exc, error_class)`).
pub type FallbackAnnouncer = Arc<
    dyn Fn(&CallCx, &dyn TurnState, &str, &PortError, Option<&str>) -> Result<TurnEvent, PortError>
        + Send
        + Sync,
>;

/// Say on the wire that the run will try the same provider again
/// (`RetryAnnouncer(engine, kind, attempt, delay, exc)`).
pub type RetryAnnouncer = Arc<
    dyn Fn(&CallCx, &dyn TurnState, &str, i64, f64, &PortError) -> Result<TurnEvent, PortError>
        + Send
        + Sync,
>;

/// The arguments of a [`ModelChangeAnnouncer`]: the model the run left, the one
/// it is on now, and why.
#[non_exhaustive]
pub struct ModelChange<'a> {
    /// The model the run left.
    pub left: &'a str,
    /// The model it is on now.
    pub advanced_to: &'a str,
    /// Why it changed.
    pub reason: &'a str,
    /// The failure that made it change.
    pub exc: &'a PortError,
    /// The failure's class name.
    pub error_class: &'a str,
}

/// Say which model the run left and which it is on now, and why.
pub type ModelChangeAnnouncer = Arc<
    dyn Fn(&CallCx, &dyn TurnState, ModelChange<'_>) -> Result<TurnEvent, PortError> + Send + Sync,
>;

/// The rung of the chain the run is on, named as the chain names it
/// (`CurrentRung`).
pub type CurrentRung = super::RunFn<String>;

/// Record what the failed attempt spent (`UsageCommit(engine, kind=...,
/// input_tokens=..., output_tokens=..., success=...)`).
pub type UsageCommit = Arc<
    dyn Fn(&CallCx, &dyn TurnState, &str, i64, i64, bool) -> Result<Option<TurnEvent>, PortError>
        + Send
        + Sync,
>;

/// How long to wait before the `attempt`-th retry (`BackoffSeconds(rc, attempt,
/// exc)`).
pub type BackoffSeconds = Arc<dyn Fn(&LoopConstants, i64, &PortError) -> f64 + Send + Sync>;

/// Hold still for the backoff, returning early if the run is told to stop
/// (`BackoffWait(engine, delay)`).
pub type BackoffWait =
    Arc<dyn for<'a> Fn(&'a CallCx, &'a dyn TurnState, f64) -> PortFuture<'a, ()> + Send + Sync>;

/// Write down that the turn crashed, or that a stream attempt failed
/// (`CrashLogger`, `FailureLogger`).
pub type ErrorLogger =
    Arc<dyn Fn(&CallCx, &dyn TurnState, &PortError) -> Result<(), PortError> + Send + Sync>;

/// Store the failure a wind-down is started for, so the finish seam can report
/// it if the wind-down writes nothing (`turn.stored_stream_error = (exc,
/// kind)`).
///
/// The reference assigns the field of the turn it was handed; the turn is read
/// only here, so the loop that owns the field is handed the pair instead and
/// offers it back on the contexts of later seams (`TurnContext::
/// stored_stream_error`).
pub type StoreStreamError = Arc<dyn Fn(PortError, String) + Send + Sync>;

/// The callables [`ProviderFailurePolicy`] is built from, by their names in the
/// reference's constructor.
pub struct ProviderFailureArgs {
    /// Moves the provider chain to its next rung.
    pub advance_chain: ChainAdvance,
    /// Recovers from a context-window refusal.
    pub context_overflow: ContextOverflowRecovery,
    /// Whether an answer streamed before the failure was preserved.
    pub has_preserved_answer: RunPredicate,
    /// Whether the run has a terminal tool's result.
    pub has_terminal_tool_result: RunPredicate,
    /// Whether the run has a final answer.
    pub has_final_answer: RunPredicate,
    /// Whether this run has produced anything at all - a word of prose, a tool
    /// call or a tool result - that a final answer could be about.
    pub produced_output: RunPredicate,
    /// Ends the run on the preserved answer.
    pub preserved_finish: PreservedAnswerFinish,
    /// Starts the wind-down.
    pub wind_down: WindDownEntry,
    /// The wind-down's budget.
    pub wind_down_budget: WindDownBudget,
    /// Ends the run with a model failure.
    pub llm_terminal: TerminalEmitter,
    /// Announces a fallback to the next rung.
    pub fallback_event: FallbackAnnouncer,
    /// Announces a retry.
    pub retry_event: RetryAnnouncer,
    /// Records the usage of the failed attempt.
    pub commit_usage: UsageCommit,
    /// The backoff before a retry, in seconds.
    pub backoff: BackoffSeconds,
    /// Whether the run is still entitled to spend time on another attempt: not
    /// cancelled, and not out of wall clock.
    pub may_retry: RunPredicate,
    /// Waits out the backoff.
    pub await_backoff: BackoffWait,
    /// Counts the retries of the run.
    pub retries: RunCounter,
    /// Logs a crash of the stream.
    pub log_crash: ErrorLogger,
    /// Logs a provider failure.
    pub log_failure: ErrorLogger,
    /// Stores the stream's error on the engine.
    pub store_stream_error: StoreStreamError,
    /// Reads the failure's class and verdict.
    pub error_reader: ErrorReader,
    /// Announces a change of model, when the host listens.
    pub model_changed_event: Option<ModelChangeAnnouncer>,
    /// Reads the chain's rung in use, when there is a chain.
    pub current_rung: Option<CurrentRung>,
    /// Draw one in-place retry from the run's recovery budget; `false` when it
    /// refuses.
    pub draw_retry: Option<RunPredicateMut>,
}

/// A [`RunPredicate`] that is also allowed to spend something (`RecoveryDraw`).
pub type RunPredicateMut = RunPredicate;

/// How [`ProviderFailurePolicy::recover`] is to treat a failure class.
#[derive(Clone, Copy, Debug, Default)]
struct Recovery {
    retryable: bool,
    wind_down_when_stuck: bool,
    retry_before_advance: bool,
}

/// Rank the recoveries a failed stream attempt has, and take the best.
pub struct ProviderFailurePolicy {
    args: ProviderFailureArgs,
}

impl ProviderFailurePolicy {
    /// The policy's name.
    pub const NAME: &'static str = "provider_failure";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 3] = [
        TurnCoordinate::StreamFailed,
        TurnCoordinate::StreamSettled,
        TurnCoordinate::FinishNudge,
    ];

    /// The policy of `args`.
    pub fn new(args: ProviderFailureArgs) -> Self {
        Self { args }
    }

    /// Report the failure a wind-down was started for, if it wrote nothing.
    ///
    /// The stored error is the run's outcome ONLY when the wind-down it began
    /// produced neither a terminal tool result nor a final answer. A wind-down
    /// that got the model to write its answer did the job it exists for, and
    /// re-raising the upstream failure over that answer would throw the
    /// recovery away and report a run that answered as a run that failed.
    async fn stored_failure_is_the_outcome(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let Some((exc, kind)) = &turn.stored_stream_error else {
            return Ok(());
        };
        let engine: &dyn TurnState = &*turn.engine;
        if (self.args.has_terminal_tool_result)(cx, engine)?
            || (self.args.has_final_answer)(cx, engine)?
        {
            return Ok(());
        }
        (self.args.llm_terminal)(cx, engine, exc, kind, out).await?;
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::EndTurn;
            outcome.reason = kind.clone();
        });
        Ok(())
    }

    // -- the request was the problem ----------------------------------------

    async fn shrink_the_request(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        exc: &PortError,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        (self.args.context_overflow)(cx, engine, exc, out).await?;
        if engine.is_terminal(cx)? {
            turn.flags.with(|flags| flags.terminal_yielded = true);
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "llm_context_window_exceeded".to_owned();
            });
            return Ok(());
        }
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::RestartTurn;
            outcome.rebuild_context = true;
            outcome.reason = "context_window_recovered".to_owned();
        });
        Ok(())
    }

    // -- the endpoint was the problem ---------------------------------------

    async fn recover(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        exc: &PortError,
        kind: &str,
        how: Recovery,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;

        if how.retry_before_advance && how.retryable && (args.retries.read)(cx, engine)? == 0 {
            self.retry_in_place(cx, turn, exc, kind, out).await?;
            if turn.outcome.snapshot().directive != TurnDirective::Proceed {
                return Ok(());
            }
        }

        let left = match &args.current_rung {
            Some(current) => current(cx, engine)?,
            None => String::new(),
        };
        let advanced_to = await_port(cx, (args.advance_chain)(cx, engine, exc, kind)).await?;
        if !advanced_to.is_empty() {
            // Said before the restart, so it precedes the new model's first
            // delta: a fallback reopens the stream inside the same assistant
            // message, and no second message_start marks the switch.
            if let Some(announce) = &args.model_changed_event {
                out.emit(announce(
                    cx,
                    engine,
                    ModelChange {
                        left: &left,
                        advanced_to: &advanced_to,
                        reason: "provider_chain_advance",
                        exc,
                        error_class: kind,
                    },
                )?)
                .await?;
            }
            // The partial the reader already saw live is in the transcript, and
            // the rebuild the loop does next is what puts it in front of the
            // replacement provider. Without it the new provider answers a
            // conversation that does not contain the output on the screen.
            let error_class = if kind == "llm_provider_error" {
                None
            } else {
                Some(kind)
            };
            out.emit((args.fallback_event)(
                cx,
                engine,
                &advanced_to,
                exc,
                error_class,
            )?)
            .await?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::RestartTurn;
                outcome.rebuild_context = true;
                outcome.reason = "model_fallback_triggered".to_owned();
            });
            return Ok(());
        }

        if how.retryable {
            self.retry_in_place(cx, turn, exc, kind, out).await?;
            if turn.outcome.snapshot().directive != TurnDirective::Proceed {
                return Ok(());
            }
        }

        // A wind-down asks the model for the best answer its evidence supports,
        // and a run whose every request the endpoint refused has no evidence: no
        // prose, no tool call, nothing done. Asked to close anyway it invents the
        // run - it reports on work it never started, and the failure reaches the
        // operator as a polite summary of nothing instead of as an error. So the
        // wind-down is for runs that got somewhere; a run that produced nothing
        // fails on the provider's own error, which is the true thing to say about
        // it. Once a tool result exists the partial IS an outcome, and closing on
        // it is honest.
        let wound = if how.wind_down_when_stuck && (args.produced_output)(cx, engine)? {
            let failure = (args.error_reader)(exc)
                .as_ref()
                .and_then(provider_failure_of);
            (args.wind_down)(
                cx,
                engine,
                soft_stop::CAUSE_PROVIDER_ERROR,
                Some(&format!(
                    "{}: {}",
                    exception_name(exc),
                    exc.raised().message()
                )),
                failure.as_ref(),
            )?
        } else {
            Vec::new()
        };
        if !wound.is_empty() {
            (args.store_stream_error)(exc.clone(), kind.to_owned());
            let idx = turn.flags.with(|flags| flags.assistant_message_idx);
            let budget = (args.wind_down_budget)(cx, engine, idx)?;
            turn.outcome
                .with(|outcome| outcome.turn_budget = Some(budget));
            for event in wound {
                out.emit(event).await?;
            }
            await_port(cx, engine.persist_snapshot(cx)).await?;
            turn.flags.with(|flags| flags.backstop_armed = true);
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.rebuild_context = true;
                outcome.reason = "provider_error_wind_down".to_owned();
            });
            return Ok(());
        }

        self.terminal(cx, turn, exc, kind, out).await
    }

    /// Try the same endpoint again, bounded by the failure streak.
    ///
    /// The bound is per consecutive-failure streak rather than per run: a
    /// stream that succeeds gives the whole budget back, so an unrelated blip
    /// later in the same run is not charged for this one.
    async fn retry_in_place(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        exc: &PortError,
        kind: &str,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        let rc = engine.rc(cx)?;
        if (args.retries.read)(cx, engine)? >= rc.llm_transient_error_retry_max_attempts {
            return Ok(());
        }
        if !(args.may_retry)(cx, engine)? {
            // Cancelled, or out of wall clock. The attempt budget may be
            // untouched and it does not matter: nobody is waiting for the
            // answer another attempt would produce.
            return Ok(());
        }
        if let Some(draw) = &args.draw_retry
            && !draw(cx, engine)?
        {
            // The run's one recovery budget is spent across the layers: the
            // chain advances and re-asks before this retry drew from it too.
            return Ok(());
        }
        let usage = engine.total_usage(cx)?;
        let spent = (args.commit_usage)(
            cx,
            engine,
            "inference",
            usage.this_turn_input,
            usage.this_turn_output,
            false,
        )?;
        if let Some(spent) = spent {
            out.emit(spent).await?;
        }
        let attempt = (args.retries.charge)(cx, engine)?;
        let delay = (args.backoff)(&rc, attempt, exc);
        out.emit((args.retry_event)(cx, engine, kind, attempt, delay, exc)?)
            .await?;
        // Persisted before the pause by the attempt that failed, so a crash
        // during the backoff does not lose what the reader already saw. The wait
        // itself ends early on a cancel; the loop's own cancel checkpoint is
        // what then routes the restarted turn to its cancelled terminal.
        await_port(cx, (args.await_backoff)(cx, engine, delay)).await?;
        if !(args.may_retry)(cx, engine)? {
            // The pause ended because the run was told to stop or ran out of
            // wall clock. Opening another provider request now would only be
            // cancelled at its first delta; leave the directive as it stands so
            // the loop's own cancel checkpoint takes the turn.
            return Ok(());
        }
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::RestartTurn;
            outcome.rebuild_context = true;
            outcome.reason = "transient_llm_error_retry".to_owned();
        });
        Ok(())
    }

    // -- nothing recovered it -----------------------------------------------

    async fn terminal(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        exc: &PortError,
        kind: &str,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        if (args.has_preserved_answer)(cx, engine)? {
            // A forced continuation turn failed over a reply the reader has
            // already been given. Reporting the failure would bury it.
            (args.preserved_finish)(cx, engine, "stream_error_completed_answer_preserved", out)
                .await?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "stream_error_completed_answer_preserved".to_owned();
            });
            return Ok(());
        }
        (args.llm_terminal)(cx, engine, exc, kind, out).await?;
        turn.flags.with(|flags| flags.terminal_yielded = true);
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::EndTurn;
            outcome.reason = kind.to_owned();
        });
        Ok(())
    }

    async fn crash(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        exc: &PortError,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        // Written here as well as by the terminal emitter: this record names the
        // turn the crash landed on, and it is written even if driving the
        // terminal then raises in turn.
        (self.args.log_crash)(cx, engine, exc)?;
        (self.args.llm_terminal)(cx, engine, exc, INTERNAL_ERROR_KIND, out).await?;
        turn.flags.with(|flags| flags.terminal_yielded = true);
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::EndTurn;
            outcome.reason = INTERNAL_ERROR_KIND.to_owned();
        });
        Ok(())
    }
}

/// `type(exc).__name__`: the last segment of the first class of the chain.
fn exception_name(exc: &PortError) -> String {
    let class = exc.raised().classes().first().map_or("Exception", |c| &**c);
    class.rsplit('.').next().unwrap_or(class).to_owned()
}

/// Whether a permanent refusal could be caused by the tool surface the
/// wind-down removes.
pub fn wind_down_may_help(error: &LlmError) -> bool {
    !classified_reason(error).is_some_and(|reason| reason.is_surface_independent())
}

/// The adapter's attached verdict reason on `error`, or none when it carries no
/// verdict.
fn classified_reason(error: &LlmError) -> Option<crate::contracts::llm::ProviderFailureReason> {
    error.classified.as_ref().map(|verdict| verdict.reason)
}

/// Whether the adapter that raised `error` says another attempt is worth it.
///
/// Read off the exception rather than decided from its type here, because the
/// adapter is the only party that saw the response: it classifies the status
/// and the body and pins the verdict on what it raises. The class defaults in
/// `contracts::llm` are what an adapter that classified nothing gets, so this
/// policy never has to guess. An adapter may also attach its classification
/// without touching the exception's flag: the classification's `retryable` then
/// decides, and a classification that carries no flag is read by its reason,
/// where one naming a permanent answer outranks the class default.
pub fn says_retryable(error: &LlmError) -> bool {
    if !error.retryable {
        return false;
    }
    // The verdict's own flag outranks its reason. The adapter set both from the
    // same response, and the flag is its answer to exactly this question; the
    // reason is a coarser name that can say "server_error" about a reply whose
    // body the adapter read as final.
    if let Some(verdict) = &error.classified {
        return verdict.retryable;
    }
    true
}

impl NativeTurnPolicy for ProviderFailurePolicy {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn coordinates(&self) -> &[TurnCoordinate] {
        &Self::COORDINATES
    }

    fn apply<'a>(
        &'a self,
        cx: &'a CallCx,
        turn: &'a TurnContext,
        out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(async move {
            let engine: &dyn TurnState = &*turn.engine;
            if turn.coordinate == TurnCoordinate::StreamSettled {
                // A stream came back whole, so the consecutive-failure streak
                // this policy retries against is broken: a later, independent
                // blip in the same run gets the whole in-place budget rather
                // than the remainder of an unrelated one. The count is read and
                // charged here; giving it back is the same decision and belongs
                // beside them, not in the loop that happens to notice the clean
                // round.
                (self.args.retries.reset)(cx, engine)?;
                return Ok(());
            }

            if turn.coordinate == TurnCoordinate::FinishNudge {
                return self.stored_failure_is_the_outcome(cx, turn, out).await;
            }

            let Some(exc) = &turn.stream_error else {
                return Ok(());
            };
            // Written before the recovery is chosen, so the log says what the
            // run was recovering FROM even when the recovery then succeeds and
            // leaves no other trace of the failure.
            (self.args.log_failure)(cx, engine, exc)?;

            let Some(error) = (self.args.error_reader)(exc) else {
                return self.crash(cx, turn, exc, out).await;
            };

            match error.kind {
                LlmErrorKind::ContextWindowExceeded => {
                    self.shrink_the_request(cx, turn, exc, out).await
                }
                // A stream that went quiet is as often a queue, or a model
                // thinking longer than the budget, as a hang, and it delivered
                // nothing. So the first silence of a streak is answered on the
                // same provider, before the chain moves: a large model's slow
                // tail once demoted the run onto a weaker provider (and then
                // onto one out of quota) for a single long think the next
                // attempt would have finished. A second silence in a row is the
                // endpoint's, and the chain gets it.
                LlmErrorKind::StreamIdle => {
                    self.recover(
                        cx,
                        turn,
                        exc,
                        "llm_stream_idle",
                        Recovery {
                            retryable: says_retryable(&error),
                            wind_down_when_stuck: true,
                            retry_before_advance: true,
                        },
                        out,
                    )
                    .await
                }
                // The only two classes that are transient by definition, and so
                // the only two that get the same endpoint a second time. Nothing
                // winds down after them: a bounded retry that ran out has
                // already spent the time a wind-down would need.
                LlmErrorKind::RateLimit | LlmErrorKind::Timeout => {
                    let kind = if error.kind == LlmErrorKind::RateLimit {
                        "llm_rate_limit"
                    } else {
                        "llm_timeout"
                    };
                    self.recover(
                        cx,
                        turn,
                        exc,
                        kind,
                        Recovery {
                            retryable: says_retryable(&error),
                            ..Recovery::default()
                        },
                        out,
                    )
                    .await
                }
                // The adapters' catch-all: a 5xx, a dropped connection, a
                // refused request. The first two pass on a retry and the third
                // costs one more call against a cached prompt, so the bounded
                // retry comes before the wind-down here too - unless the
                // adapter, which had the response in front of it, said the
                // failure is permanent. A permanent refusal still winds down
                // when its cause could lie in the tool surface: the wind-down's
                // request carries the same history but only the finalizing
                // tool, so a tool definition the endpoint rejects, or a request
                // too large with every tool on it, is served there. Refusals
                // the surface cannot cause (credentials, billing, an unknown
                // model, a content policy, the history itself) are refused the
                // same way a turn later, so for those the chain is the only
                // recovery and otherwise the run fails on the provider's own
                // words.
                LlmErrorKind::Provider => {
                    let retryable = says_retryable(&error);
                    self.recover(
                        cx,
                        turn,
                        exc,
                        "llm_provider_error",
                        Recovery {
                            retryable,
                            wind_down_when_stuck: retryable || wind_down_may_help(&error),
                            retry_before_advance: false,
                        },
                        out,
                    )
                    .await
                }
                // Outside the five classes the reference tests: the base
                // `LLMError` and `MaxOutputTokensExhausted` are LLM errors but
                // none of the five, so they fall to the crash branch exactly as
                // any other exception does.
                LlmErrorKind::Base | LlmErrorKind::MaxOutputTokensExhausted => {
                    self.crash(cx, turn, exc, out).await
                }
            }
        })
    }
}
