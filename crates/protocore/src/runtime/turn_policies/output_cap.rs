// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/output_cap.py @ 0e80b0c.
//!
//! A round the output budget cut short, and the two shapes that takes.
//!
//! The model runs out of output tokens mid-sentence, or mid-way through writing
//! a tool call's arguments. Neither is a finished turn, and both used to be
//! answered by branches that grew inside the driver until they no longer agreed
//! with each other.
//!
//! **Cut mid-prose.** The partial goes into the transcript and the model is
//! asked to resume from where it stopped. Nothing is lost and nothing is
//! repeated.
//!
//! **Cut mid-call.** The call is never dispatched: its arguments were closed by
//! the parser, not by the model, so running it would write a truncated file and
//! the model would never learn why. What happens instead depends on what the cut
//! left behind. When the call was a chunkable write whose partial body did
//! survive, those bytes are landed with a clean synthetic write - the work is
//! real, and the file it belongs to is now known to be one being written in
//! pieces. When nothing survived, the call gets a recovery instruction naming
//! its path and a smaller budget for the first chunk, so the retry fits under
//! the cap, lands bytes, and the convergence driver can take over from there.
//! Either way the siblings the model DID finish in the same message are
//! dispatched: the truncation is one call's problem.
//!
//! Both shapes debit the same per-message count, because they are the same
//! budget being spent twice. Past it the run winds down - a model that packed an
//! oversized call on every round is asked for a compact answer on a surface with
//! nothing else on it - and the count is deliberately left spent, so the
//! wind-down cannot re-enter the recovery it just exhausted.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use super::run_ceilings::{TerminalEmitter, WindDownBudget, WindDownEntry};
use super::sibling_walk::{
    CallParker, ToolDispatcher, dispatch_parking_holds, prose_gate_just_injected,
};
use super::soft_stop_causes as soft_stop;
use super::truncated_tool_call::{ParkedAnnouncer, ResultIsTerminal};
use super::{
    CallFn, CallsFn, EventSink, HistoryAppender, MaybeStrFn, NativeTurnPolicy, PolicyResult,
    PolicyStop, RunCounter, RunFn, RunPredicate, await_port, cancel_checkpoint, llm_port_error,
};
use crate::contracts::interrupt::PendingInterrupt;
use crate::contracts::llm::{LlmError, LlmErrorKind};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::contracts::types::{
    ContentBlock, Message, MessageRole, SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
    SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE, TextBlock, ToolCall,
};
use crate::exec::emitter::Closed;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::loop_state::LoopState;

/// The text a run is nudged with when the cap cut it mid-sentence.
pub const RESUME_PROMPT: &str =
    "Resume directly from where you left off, without preamble or repetition.";

/// Land a partial body with a clean synthetic write (`land_partial`): its
/// events go to the sink.
pub type LandPartial = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a ToolCall,
            &'a str,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync,
>;

/// A [`LandPartial`] from a closure.
pub fn land_partial<F>(f: F) -> LandPartial
where
    F: for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a ToolCall,
            &'a str,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// What the run knows about a write the output cap cut in half
/// (`TruncationSalvage`).
///
/// Grouped rather than passed one by one because these answer a single
/// question - what, if anything, of this call can be kept - and a policy that
/// took them separately would let a caller supply four of them.
#[derive(Clone)]
pub struct TruncationSalvage {
    /// The path this call was writing to, or `None` when it names none.
    pub state_path: CallFn<Option<String>>,
    /// The partial body the parser recovered, or empty when it recovered none.
    pub partial_content: Arc<dyn Fn(&ToolCall) -> String + Send + Sync>,
    /// Land that partial with a clean synthetic write.
    pub land_partial: LandPartial,
    /// The instruction a call with nothing to salvage is answered with.
    pub recovery_text: CallsFn<String>,
    /// Whether this truncation is a content mutation at all.
    pub is_content_mutation: CallFn<bool>,
    /// The paths a set of truncated calls was writing to, for the record.
    pub paths: CallsFn<Vec<String>>,
    /// Whether the convergence driver is on for this run at all.
    pub driver_enabled: RunPredicate,
    /// The built-in writes whose content can be sent in chunks.
    pub chunkable_names: RunFn<BTreeSet<String>>,
    /// Remember that this path is a large file the model is part-way through.
    pub note_truncated: MaybeStrFn<()>,
    /// Advance the stall clock for a recovery turn that landed no bytes.
    pub register_turn: HistoryAppender,
}

/// A state-change event carrying a payload the policy composed itself
/// (`StatePayloadEvent`).
pub type StatePayloadEvent = Arc<
    dyn Fn(&CallCx, &dyn TurnState, Map<String, Value>) -> Result<TurnEvent, PortError>
        + Send
        + Sync,
>;

/// Pin the recovery count as spent, so a wind-down cannot re-enter recovery
/// (`BackstopPin`).
pub type BackstopPin = HistoryAppender;

/// The callables [`OutputCapRecoveryPolicy`] is built from, by their names in
/// the reference's constructor.
pub struct OutputCapArgs {
    /// Counts the recoveries of the run.
    pub recoveries: RunCounter,
    /// Salvages what a cut message completed.
    pub salvage: TruncationSalvage,
    /// Dispatches one tool call.
    pub dispatch: ToolDispatcher,
    /// Parks a call that waits for a person.
    pub park: CallParker,
    /// Announces a parked call.
    pub parked_event: ParkedAnnouncer,
    /// Whether a call's result is terminal.
    pub result_is_terminal: ResultIsTerminal,
    /// Pairs orphan calls with results.
    pub pair_orphans: HistoryAppender,
    /// Starts the wind-down.
    pub wind_down: WindDownEntry,
    /// The wind-down's budget.
    pub wind_down_budget: WindDownBudget,
    /// Pins the output backstop for the next round.
    pub pin_backstop: BackstopPin,
    /// Ends the run with a model failure.
    pub llm_terminal: TerminalEmitter,
    /// Emits a state change with its payload.
    pub state_event: StatePayloadEvent,
    /// `_forced_terminal.request_mode(engine) is not None`: a forced terminal
    /// request is open. The mode itself belongs to the dispatch area's
    /// `forced_terminal` module; the policy only asks whether there is one.
    pub forcing_request_open: RunPredicate,
}

/// Answer a round the output budget cut short, whichever way it cut it.
pub struct OutputCapRecoveryPolicy {
    args: OutputCapArgs,
}

/// `str(value)` of the one payload field a park reads.
fn py_str(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "None".to_owned(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(other) => crate::json_utils::marker::text(other),
    }
}

/// The sink a landing runs into: every event passes on, and a
/// `tool_call_pending` is also parked (defensively - the synthetic write is
/// pre-approved, so the gate does not fire).
struct LandingSink<'s> {
    cx: &'s CallCx,
    engine: &'s dyn TurnState,
    park: &'s CallParker,
    held: &'s mut Option<PendingInterrupt>,
    out: &'s mut dyn EventSink,
    failure: Option<PortError>,
}

impl EventSink for LandingSink<'_> {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        Box::pin(async move {
            if event.kind == EventType::ToolCallPending {
                let call_id = py_str(event.payload.get("tool_call_id").or(Some(&Value::from(""))));
                match (self.park)(self.cx, self.engine, &call_id, Some(&event)) {
                    Ok(wait) => *self.held = Some(wait),
                    Err(error) => {
                        self.failure = Some(error);
                        return Err(Closed);
                    }
                }
            }
            self.out.emit(event).await
        })
    }
}

impl OutputCapRecoveryPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "output_cap_recovery";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::OutputTruncated];

    /// The policy of `args`.
    pub fn new(args: OutputCapArgs) -> Self {
        Self { args }
    }

    fn append_synthetic(
        cx: &CallCx,
        engine: &dyn TurnState,
        text: &str,
        origin: &str,
    ) -> Result<(), PortError> {
        let mut message = Message::new(
            MessageRole::User,
            vec![ContentBlock::Text(TextBlock::new(text))],
        );
        message.metadata.insert(
            SYNTHETIC_RECOVERY_METADATA_KEY.to_owned(),
            Value::from(origin),
        );
        let mut history = engine.history(cx)?;
        history.push(message);
        engine.set_history(cx, history)
    }

    // -- cut mid-sentence ---------------------------------------------------

    async fn cut_mid_prose(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        turn.record_partial_attempt()?;
        if (args.recoveries.read)(cx, engine)? >= engine.rc(cx)?.max_output_recovery_rounds {
            return self
                .exhausted(cx, turn, "max_output_recovery_rounds exhausted", out)
                .await;
        }
        let round_index = (args.recoveries.charge)(cx, engine)?;
        Self::append_synthetic(
            cx,
            engine,
            RESUME_PROMPT,
            SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
        )?;
        let state = engine.state(cx)?.as_str();
        let mut payload = Map::new();
        payload.insert("from".to_owned(), Value::from(state));
        payload.insert("to".to_owned(), Value::from(state));
        payload.insert(
            "reason".to_owned(),
            Value::from("max_output_token_recovery"),
        );
        payload.insert("round".to_owned(), Value::from(round_index));
        out.emit((args.state_event)(cx, engine, payload)?).await?;
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::RestartTurn;
            outcome.rebuild_context = true;
            outcome.reason = "max_output_token_recovery".to_owned();
        });
        Ok(())
    }

    // -- cut mid-call -------------------------------------------------------

    async fn cut_mid_call(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        cut_calls: &[ToolCall],
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        turn.record_partial_attempt()?;
        if (args.recoveries.read)(cx, engine)? >= engine.rc(cx)?.max_output_recovery_rounds {
            // The model packed an oversized call - a large list argument, say -
            // and ran out of budget on every round of trying again.
            return self
                .exhausted(
                    cx,
                    turn,
                    "max_output_recovery_rounds exhausted (mid-tool-call truncation)",
                    out,
                )
                .await;
        }
        let round_index = (args.recoveries.charge)(cx, engine)?;

        let salvage_jobs = self.salvageable(cx, engine, cut_calls)?;
        let salvaged_ids: BTreeSet<&str> = salvage_jobs
            .iter()
            .map(|(call, _)| call.id.as_str())
            .collect();

        self.dispatch_the_siblings(cx, turn, cut_calls, out).await?;
        if turn.outcome.snapshot().directive != TurnDirective::Proceed {
            return Ok(());
        }

        self.land_the_partials(cx, turn, &salvage_jobs, out).await?;
        if turn.outcome.snapshot().directive != TurnDirective::Proceed {
            return Ok(());
        }

        if !salvage_jobs.is_empty() {
            // The original truncated calls are never dispatched. Pairing them
            // with the interrupted-result placeholder keeps the provider's own
            // attempt reload-safe, while the clean synthetic write beside it
            // records the mutation that actually reached disk.
            (args.pair_orphans)(cx, engine)?;
        }

        let unsalvaged: Vec<ToolCall> = cut_calls
            .iter()
            .filter(|call| !salvaged_ids.contains(call.id.as_str()))
            .cloned()
            .collect();
        let mut resume_text = String::new();
        if !unsalvaged.is_empty() {
            resume_text = (args.salvage.recovery_text)(cx, engine, &unsalvaged)?;
            for call in &unsalvaged {
                if (args.salvage.is_content_mutation)(cx, engine, call)? {
                    // A chunkable write cut before any body left no bytes but IS
                    // a large file in progress: latching its real path means the
                    // smaller-chunk retry engages the driver as soon as it
                    // lands one.
                    let path = (args.salvage.state_path)(cx, engine, call)?;
                    (args.salvage.note_truncated)(cx, engine, path.as_deref())?;
                }
            }
        }
        // A recovery turn that salvaged nothing added no bytes and restarts
        // without reaching the end-of-turn seam, so the stall clock is advanced
        // here. A salvage that DID land bytes has already reset it, which makes
        // this a correct no-op there.
        (args.salvage.register_turn)(cx, engine)?;
        if !resume_text.is_empty() {
            Self::append_synthetic(
                cx,
                engine,
                &resume_text,
                SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE,
            )?;
        }
        let state = engine.state(cx)?.as_str();
        let names = |calls: &[ToolCall]| -> Value {
            Value::Array(
                calls
                    .iter()
                    .map(|call| Value::from(call.name.clone()))
                    .collect(),
            )
        };
        let strings =
            |items: Vec<String>| Value::Array(items.into_iter().map(Value::from).collect());
        let mut payload = Map::new();
        payload.insert("from".to_owned(), Value::from(state));
        payload.insert("to".to_owned(), Value::from(state));
        payload.insert(
            "reason".to_owned(),
            Value::from("tool_call_truncation_recovery"),
        );
        payload.insert("round".to_owned(), Value::from(round_index));
        payload.insert("tools".to_owned(), names(cut_calls));
        payload.insert(
            "paths".to_owned(),
            strings((args.salvage.paths)(cx, engine, cut_calls)?),
        );
        if !salvage_jobs.is_empty() {
            let salvaged: Vec<ToolCall> =
                salvage_jobs.iter().map(|(call, _)| call.clone()).collect();
            payload.insert(
                "salvaged_paths".to_owned(),
                strings((args.salvage.paths)(cx, engine, &salvaged)?),
            );
        }
        out.emit((args.state_event)(cx, engine, payload)?).await?;
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::RestartTurn;
            outcome.rebuild_context = true;
            outcome.reason = "tool_call_truncation_recovery".to_owned();
        });
        Ok(())
    }

    /// The cut calls whose partial body is worth landing, and that body.
    ///
    /// Four conditions, all of them: the convergence driver is on, the tool is a
    /// built-in chunkable write (salvage dispatches a built-in write, so a tenant
    /// tool flagged as one keeps its own recovery rather than being silently
    /// rewritten), a real target path resolves, and a non-empty partial body was
    /// recovered. Anything else keeps the recovery instruction - a pathless call
    /// with content must never be dropped.
    fn salvageable(
        &self,
        cx: &CallCx,
        engine: &dyn TurnState,
        cut_calls: &[ToolCall],
    ) -> Result<Vec<(ToolCall, String)>, PortError> {
        let salvage = &self.args.salvage;
        if !(salvage.driver_enabled)(cx, engine)? {
            return Ok(Vec::new());
        }
        let chunkable = (salvage.chunkable_names)(cx, engine)?;
        let mut jobs = Vec::new();
        for call in cut_calls {
            if !chunkable.contains(&call.name) {
                continue;
            }
            if (salvage.state_path)(cx, engine, call)?.is_none() {
                continue;
            }
            let partial = (salvage.partial_content)(call);
            if !partial.is_empty() {
                jobs.push((call.clone(), partial));
            }
        }
        Ok(jobs)
    }

    /// Run the calls the model finished alongside the one it did not.
    ///
    /// The cap ends the stream, so every complete call precedes the truncated
    /// tail one and dispatching them here preserves the order the model asked
    /// for. Skipping them would leave their calls unanswered, and the wire
    /// repair would then show the model synthetic errors for work it had
    /// actually finished.
    async fn dispatch_the_siblings(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        cut_calls: &[ToolCall],
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        let cut_ids: BTreeSet<&str> = cut_calls.iter().map(|call| call.id.as_str()).collect();
        let mut parked: Vec<PendingInterrupt> = Vec::new();
        for call in &turn.pending_tool_calls {
            if cut_ids.contains(call.id.as_str()) {
                continue;
            }
            if !parked.is_empty() && engine.stop_requested(cx)? {
                // A cancelled run waits for nothing: the decisions this same
                // message parked a moment ago can no longer be acted on, and the
                // teardown below is about to answer their calls with synthetic
                // errors - a wait witnessing an answered call is a question the
                // host can never close.
                for held_wait in &parked {
                    engine.release_interrupt(cx, &held_wait.interrupt_id)?;
                }
                parked.clear();
                turn.flags.with(|flags| flags.approval_pending = false);
            }
            cancel_checkpoint(cx, turn, out).await?;
            if turn.flags.with(|flags| flags.terminal_yielded) {
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::EndTurn;
                    outcome.reason = "stop_requested".to_owned();
                });
                return Ok(());
            }
            let held_count = parked.len();
            dispatch_parking_holds(
                cx,
                engine,
                call,
                &args.dispatch,
                &args.park,
                &mut parked,
                out,
            )
            .await?;
            if parked.len() > held_count {
                continue;
            }
            if !parked.is_empty() {
                continue;
            }
            if prose_gate_just_injected(cx, engine)? {
                // The gate refused this call and asked for the answer in prose.
                // Dispatching the siblings behind it would file their results
                // after that question, so the batch stops here and the
                // corrective round carries what is left.
                return Ok(());
            }
            if (args.result_is_terminal)(cx, engine, &call.id)? {
                turn.flags
                    .with(|flags| flags.terminal_tool_completed = true);
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::EndTurn;
                    outcome.reason = "terminal_tool_completed".to_owned();
                });
                return Ok(());
            }
        }
        if let Some(first) = parked.first() {
            turn.flags.with(|flags| flags.approval_pending = true);
            engine.transition_to(cx, LoopState::Awaiting)?;
            await_port(cx, engine.persist_snapshot(cx)).await?;
            out.emit((args.parked_event)(cx, engine, first)?).await?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "approval_pending".to_owned();
            });
        }
        Ok(())
    }

    /// Write each salvageable partial to disk with a clean synthetic call.
    ///
    /// The synthetic write is pre-approved - it is the run recovering the
    /// model's OWN content, not a new request - so the gate never fires and the
    /// park below is defensive. The stop checkpoint before each one is not: the
    /// write mutates a workspace, and one performed after a cancel is a side
    /// effect nobody asked for.
    async fn land_the_partials(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        salvage_jobs: &[(ToolCall, String)],
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        for (call, partial) in salvage_jobs {
            cancel_checkpoint(cx, turn, out).await?;
            if turn.flags.with(|flags| flags.terminal_yielded) {
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::EndTurn;
                    outcome.reason = "stop_requested".to_owned();
                });
                return Ok(());
            }
            let mut held: Option<PendingInterrupt> = None;
            let mut sink = LandingSink {
                cx,
                engine,
                park: &args.park,
                held: &mut held,
                out,
                failure: None,
            };
            let landed = (args.salvage.land_partial)(cx, engine, call, partial, &mut sink).await;
            if let Some(error) = sink.failure.take() {
                return Err(PolicyStop::Port(error));
            }
            landed?;
            if let Some(held) = held {
                engine.transition_to(cx, LoopState::Awaiting)?;
                await_port(cx, engine.persist_snapshot(cx)).await?;
                out.emit((args.parked_event)(cx, engine, &held)?).await?;
                turn.flags.with(|flags| flags.approval_pending = true);
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::EndTurn;
                    outcome.reason = "approval_pending".to_owned();
                });
                return Ok(());
            }
        }
        Ok(())
    }

    // -- the count is spent -------------------------------------------------

    async fn exhausted(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        message: &str,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        let wound = (args.wind_down)(cx, engine, soft_stop::CAUSE_OUTPUT_TOKEN_BUDGET, None, None)?;
        if !wound.is_empty() {
            let idx = turn.flags.with(|flags| flags.assistant_message_idx);
            let budget = (args.wind_down_budget)(cx, engine, idx)?;
            turn.outcome
                .with(|outcome| outcome.turn_budget = Some(budget));
            // The count is left spent on purpose. Refreshing it per message
            // would hand the wind-down turns a whole new recovery budget and
            // let them re-enter the loop they were started to escape; with it
            // spent, a re-truncation during the wind-down reaches this branch
            // again and the terminal below takes over.
            (args.pin_backstop)(cx, engine)?;
            for event in wound {
                out.emit(event).await?;
            }
            await_port(cx, engine.persist_snapshot(cx)).await?;
            turn.flags.with(|flags| flags.backstop_armed = true);
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.rebuild_context = true;
                outcome.reason = "output_length_wind_down".to_owned();
            });
            return Ok(());
        }
        let error = llm_port_error(LlmError::new(
            LlmErrorKind::MaxOutputTokensExhausted,
            message,
            None,
            None,
        ));
        (args.llm_terminal)(cx, engine, &error, "output_length_exhausted", out).await?;
        turn.flags.with(|flags| flags.terminal_yielded = true);
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::EndTurn;
            outcome.reason = "output_length_exhausted".to_owned();
        });
        Ok(())
    }
}

impl NativeTurnPolicy for OutputCapRecoveryPolicy {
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
            let cut_calls: Vec<ToolCall> = turn
                .pending_tool_calls
                .iter()
                .filter(|call| call.truncated_by_output_cap)
                .cloned()
                .collect();
            if !cut_calls.is_empty() {
                // The trigger is the provider-agnostic truncation signal under
                // ANY finish reason, not only a length cap: a content-less write
                // cut at the cap can arrive reported as an ordinary tool-use
                // finish, and a gate that read the finish reason missed it and
                // dispatched the broken call.
                return self.cut_mid_call(cx, turn, &cut_calls, out).await;
            }

            if (turn.finish_reason == "length" || turn.finish_reason.is_empty())
                && turn.pending_tool_calls.is_empty()
                && !engine.stop_requested(cx)?
                // A forced terminal call after a delivered answer has no prose to
                // resume: its text is suppressed, and asking the model to carry
                // on under a finished answer invites a second one. The forcing
                // retries such a round on its own budget.
                && !(self.args.forcing_request_open)(cx, engine)?
                && !(turn.finish_reason == "length"
                    && turn.reasoning_emitted
                    && !turn.text_emitted)
            {
                // An empty finish reason is folded in here. Some providers end
                // the stream cleanly with no finish delta at all, and reading
                // that as a normal completion let a mid-sentence partial be
                // persisted as the run's final answer. A finish-less, call-less
                // stream is an incomplete turn, and gets the same bounded resume
                // a length cap does. A reasoning-only length cut has its own
                // recovery ladder in EmptyModelTurnPolicy and must not be
                // persisted as prose here. A cancel also leaves the finish
                // reason empty, which is why a stopped run is excluded: an
                // interrupted turn is not recovered.
                return self.cut_mid_prose(cx, turn, out).await;
            }
            Ok(())
        })
    }
}
