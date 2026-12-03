// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/truncated_tool_call.py @ 0e80b0c.
//!
//! A tool call the model started writing and never finished.
//!
//! The model opens a call, streams part of its arguments, and then the round
//! ends with anything but a length cap: an ordinary stop, or a `tool_use` some
//! servers report for a call they cut. What arrives is a call whose arguments
//! were salvaged by closing the braces the model never sent - parseable, and
//! wrong. Dispatching it fails on validation, and the model reads that as "the
//! tool is broken" rather than as "the arguments were too big", which is the
//! one thing it needed to learn.
//!
//! So the call is not dispatched. Each truncated call gets a synthetic error
//! result that says, in both languages, how much it managed to emit and what
//! size to chunk to, the transcript keeps that instruction, and the message ends
//! as an ordinary one that made tool calls, so the turn is run again from a
//! rebuilt context after the compaction and turn-end seams every such message
//! passes. The count is bounded per message, because a
//! model stuck in a "`{`, stop" loop would otherwise spend the whole run on it,
//! and a clean round gives the whole count back.
//!
//! The calls the model DID finish in the same message are still dispatched: the
//! truncation is one call's problem, and dropping its siblings would throw away
//! work the model completed. That dispatch is a second entry into the dispatch
//! path, so it carries the same two guarantees the main one does - no new call
//! after a stop is observed, and every call a gate holds is parked, not just the
//! first.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::run_ceilings::TerminalEmitter;
use super::sibling_walk::{
    CallParker, ToolDispatcher, dispatch_parking_holds, prose_gate_just_injected,
};
use super::{
    EventSink, NativeTurnPolicy, PolicyResult, RunCounter, cancel_checkpoint, llm_port_error,
};
use crate::contracts::interrupt::PendingInterrupt;
use crate::contracts::llm::{LlmError, LlmErrorKind};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::contracts::types::{ContentBlock, Message, MessageRole, ToolCall, ToolResultBlock};
use crate::json_utils::encode::{DumpOptions, dumps_serde};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::loop_state::LoopState;

/// The one envelope that tells the host everything the run is now waiting on
/// (`ParkedAnnouncer(engine, first_wait)`).
pub type ParkedAnnouncer = Arc<
    dyn Fn(&CallCx, &dyn TurnState, &PendingInterrupt) -> Result<TurnEvent, PortError>
        + Send
        + Sync,
>;

/// Whether the result this call left in history ends the run
/// (`ResultIsTerminal(engine, call_id)`).
pub type ResultIsTerminal =
    Arc<dyn Fn(&CallCx, &dyn TurnState, &str) -> Result<bool, PortError> + Send + Sync>;

/// Decide which of a message's calls may run, and hold the refusals where the
/// dispatcher finds them (`CallAdmission`). Returns the refused call ids, each
/// with its reason.
pub type CallAdmission = super::CallsFn<IndexMap<String, String>>;

/// Mark the message just ended as one that is asked for again, so the next one
/// spends what is left of its per-message limit instead of starting one of its
/// own; or take the mark off, when nothing will ask for it again
/// (`CarryMessageCalls`).
pub type CarryMessageCalls = super::HistoryAppender;

/// Why an admission turned a call away: it came after the per-message limit
/// (`NOT_ADMITTED_PER_MESSAGE`).
pub const NOT_ADMITTED_PER_MESSAGE: &str = "per_message";

/// Why an admission turned a call away: it came after what the run's
/// tool-call budget had left (`NOT_ADMITTED_BUDGET`).
pub const NOT_ADMITTED_BUDGET: &str = "budget";

/// The envelope a synthetic, never-dispatched call's error result travels in
/// (`RecoveryResultEvent(engine, call_id, message)`).
pub type RecoveryResultEvent =
    Arc<dyn Fn(&CallCx, &dyn TurnState, &str, &str) -> Result<TurnEvent, PortError> + Send + Sync>;

/// A rough lines-per-chunk proxy: source and prose both run near this.
pub const CHARS_PER_LINE: i64 = 50;

/// The payload size the chunk-count estimate is quoted against.
pub const ESTIMATE_TARGET_BYTES: i64 = 10_240;

/// The callables [`TruncatedToolCallRecoveryPolicy`] is built from, by their
/// names in the reference's constructor.
pub struct TruncatedToolCallArgs {
    /// Counts the recoveries of the run.
    pub recoveries: RunCounter,
    /// Ends the run with a model failure.
    pub llm_terminal: TerminalEmitter,
    /// Dispatches one tool call.
    pub dispatch: ToolDispatcher,
    /// Parks a call that waits for a person.
    pub park: CallParker,
    /// Announces a parked call.
    pub parked_event: ParkedAnnouncer,
    /// Whether a call's result is terminal.
    pub result_is_terminal: ResultIsTerminal,
    /// Decides which calls of the message may run.
    pub admit: CallAdmission,
    /// Marks the message just ended as one asked for again.
    pub carry_message_calls: CarryMessageCalls,
    /// Takes the mark off: nothing asks for the message again.
    pub release_message_calls: CarryMessageCalls,
    /// Pairs orphan calls with results.
    pub pair_orphans: super::HistoryAppender,
    /// Emits the result of a recovered call.
    pub recovery_result_event: RecoveryResultEvent,
}

/// Teach the model to chunk, instead of dispatching half a call.
pub struct TruncatedToolCallRecoveryPolicy {
    args: TruncatedToolCallArgs,
}

impl TruncatedToolCallRecoveryPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "truncated_tool_call_recovery";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::ToolCallsReady];

    /// The policy of `args`.
    pub fn new(args: TruncatedToolCallArgs) -> Self {
        Self { args }
    }

    /// Pin a synthetic error result onto one truncated call.
    ///
    /// The message is rendered in both languages and joined, because the run
    /// does not know which one the reader speaks, and it carries three numbers
    /// rather than a scolding: how much the model emitted, what a chunk should
    /// weigh, and how many chunks a large payload will take. The chunk count is
    /// floored at two - a message that says "send it in one chunk" contradicts
    /// the instruction not to retry as-is.
    fn teach_one(
        &self,
        cx: &CallCx,
        engine: &dyn TurnState,
        call: &ToolCall,
    ) -> Result<TurnEvent, PortError> {
        let chunk_bytes = engine.rc(cx)?.tool_call_max_input_chunk_bytes;
        let partial_length = dumps_serde(
            &Value::Object(call.arguments.clone()),
            DumpOptions {
                ensure_ascii: false,
                ..DumpOptions::default()
            },
        )
        .chars()
        .count();
        let mut placeholders = Map::new();
        placeholders.insert("tool_name".to_owned(), Value::from(call.name.clone()));
        placeholders.insert("partial_length".to_owned(), Value::from(partial_length));
        placeholders.insert("chunk_bytes".to_owned(), Value::from(chunk_bytes));
        placeholders.insert(
            "chunk_bytes_lines".to_owned(),
            Value::from((chunk_bytes.div_euclid(CHARS_PER_LINE)).max(1)),
        );
        placeholders.insert(
            "chunk_count_estimate".to_owned(),
            Value::from((ESTIMATE_TARGET_BYTES.div_euclid(chunk_bytes) + 1).max(2)),
        );
        let message = format!(
            "{}\n\n{}",
            engine.prompt_text(cx, "tool_call_truncation_recovery_en", placeholders.clone())?,
            engine.prompt_text(cx, "tool_call_truncation_recovery_ru", placeholders)?,
        );
        let mut result = ToolResultBlock::new(call.id.clone(), message.clone());
        result.is_error = true;
        let mut history = engine.history(cx)?;
        history.push(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(result)],
        ));
        engine.set_history(cx, history)?;
        // The dispatcher has no further use for the id -> name mapping once the
        // synthetic result is written; the same cleanup a real dispatch does.
        engine.forget_tool_name(cx, &call.id)?;
        (self.args.recovery_result_event)(cx, engine, &call.id, &message)
    }

    /// Dispatch every non-truncated call of the message that is admitted, in
    /// order.
    ///
    /// The stop check is repeated before each one rather than taken once: the
    /// yields above, the snapshot, and each dispatch's own awaits are all gaps
    /// a cancel can land in, and a cancel that landed in one of them must not be
    /// followed by a NEW side effect. It is asked through the turn's own
    /// checkpoint rather than read off the engine, so a host that replaced what
    /// a stop MEANS is obeyed here too.
    async fn dispatch_the_rest(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        truncated: &[ToolCall],
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        turn.flags.with(|flags| {
            flags.approval_pending = false;
            flags.terminal_tool_completed = false;
        });
        // The calls to skip are named by id, which is what the sibling recovery
        // walk does. Identity is what the question is actually about, and
        // asking it the same way in both places is what keeps the two from
        // answering it differently later.
        let cut_ids: BTreeSet<&str> = truncated.iter().map(|call| call.id.as_str()).collect();
        // The siblings are held to the same admission as the main dispatch: a
        // message may not run more calls here than it could have run there.
        // The calls refused are answered by the dispatcher, in this walk and
        // in the order the model asked.
        let siblings: Vec<ToolCall> = turn
            .pending_tool_calls
            .iter()
            .filter(|c| !cut_ids.contains(c.id.as_str()))
            .cloned()
            .collect();
        (args.admit)(cx, engine, &siblings)?;
        // The message ends one way or another below - closed, or parked for a
        // decision the run resumes from - and the one that asks for the cut
        // call again is the same fan-out, so it spends what is left of this
        // one's per-message limit, with the slot of the cut call itself kept.
        (args.carry_message_calls)(cx, engine)?;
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
                // The run is over: nothing asks for this message again.
                (args.release_message_calls)(cx, engine)?;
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
                // Something in this message is already held for a decision, so
                // nothing behind it may end the run: the seal below and the
                // announcement both assume the turn is free to move on, and a
                // run already on its way to AWAITING cannot also be completed.
                continue;
            }
            if prose_gate_just_injected(cx, engine)? {
                // The gate refused this call and asked for the answer in prose.
                // Dispatching the siblings behind it would file their results
                // after that question, so the batch stops here and the
                // corrective round carries what is left.
                break;
            }
            if (args.result_is_terminal)(cx, engine, &call.id)? {
                turn.flags
                    .with(|flags| flags.terminal_tool_completed = true);
                break;
            }
        }

        if let Some(first) = parked.first() {
            turn.flags.with(|flags| flags.approval_pending = true);
            engine.transition_to(cx, LoopState::Awaiting)?;
            super::await_port(cx, engine.persist_snapshot(cx)).await?;
            out.emit((args.parked_event)(cx, engine, first)?).await?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "approval_pending".to_owned();
            });
            return Ok(());
        }

        if turn.flags.with(|flags| flags.terminal_tool_completed) {
            // The terminal call ends the run, so the cut call is not asked for
            // again.
            (args.release_message_calls)(cx, engine)?;
            (args.pair_orphans)(cx, engine)?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "terminal_tool_completed".to_owned();
            });
        }
        Ok(())
    }
}

impl NativeTurnPolicy for TruncatedToolCallRecoveryPolicy {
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
            let args = &self.args;
            // Any finish but the length cap, which the output-cap policy
            // resumes. Only `stop` used to count, so a cut call a server closed
            // with `tool_use` was dispatched on its brace-repaired arguments and
            // wrote half a file.
            let truncated: Vec<ToolCall> = turn
                .pending_tool_calls
                .iter()
                .filter(|call| call.args_partial_truncated && !call.truncated_by_output_cap)
                .cloned()
                .collect();
            if truncated.is_empty() {
                // A clean round. Give the whole per-message count back, so one
                // early truncation does not permanently consume a slot.
                (args.recoveries.reset)(cx, engine)?;
                return Ok(());
            }

            let bound = engine
                .rc(cx)?
                .tool_call_max_truncation_recoveries_per_message;
            if (args.recoveries.read)(cx, engine)? >= bound {
                let error = llm_port_error(LlmError::new(
                    LlmErrorKind::Provider,
                    "tool_call_max_truncation_recoveries_per_message exhausted \
                     (model kept emitting partial tool args + stop)",
                    None,
                    None,
                ));
                (args.llm_terminal)(cx, engine, &error, "tool_call_truncated_exhausted", out)
                    .await?;
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::EndTurn;
                    outcome.reason = "tool_call_truncated_exhausted".to_owned();
                });
                return Ok(());
            }

            (args.recoveries.charge)(cx, engine)?;
            for call in &truncated {
                out.emit(self.teach_one(cx, engine, call)?).await?;
            }
            super::await_port(cx, engine.persist_snapshot(cx)).await?;

            self.dispatch_the_rest(cx, turn, &truncated, out).await?;
            if turn.outcome.snapshot().directive != TurnDirective::Proceed {
                return Ok(());
            }

            // The message ends like any message that made tool calls: its results
            // are in history, and the driver hands it to the end every such
            // message goes through - compaction, the turn-end policies and steer
            // injection - before the next one opens and asks for the cut call
            // again. That next message is the same fan-out asked again, and it
            // carries the count set above rather than a limit of its own.
            super::await_port(cx, engine.persist_snapshot(cx)).await?;
            turn.flags.with(|flags| flags.message_closed = true);
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "tool_call_truncated".to_owned();
            });
            Ok(())
        })
    }
}
