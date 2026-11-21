// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the turn's entries
//! after a pause, and the live control it reads between messages.
//!
//! The entries a host resumes a run through - `resume` (`query.py:2067`),
//! `resume_interrupts` (`:12616`), `answer_pending` (`:12761`),
//! `resume_approved_tool` (`:12815`) - and the live-control points of the
//! loop: the reload before every assistant message (`_reload_live_control`,
//! `:1585`), the persist after a queue changed (`_persist_live_control`,
//! `:1593`), the queued input a stop hands back (`restore_queued_items`),
//! and the steer / follow-up injected between messages (`:1635`, `:1644`).
//! What is not built is [`TurnError::Unbuilt`].

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::interrupt::{
    InterruptKind, InterruptResolution, find_interrupt_for_call, release_interrupt,
};
use crate::contracts::types::{ContentBlock, Message, OPERATOR_WORDS_METADATA_KEY, ToolCall};
use crate::ports::drive::CallCx;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::intent;
use crate::runtime::live_control::{
    KIND_FOLLOW_UP, KIND_STEER, QueueEntry, QueuedPrompt, placed_as_user_message, placed_count,
};
use crate::runtime::loop_state::LoopState;
use crate::runtime::query_engine::{QueryEngine, TurnError};

const AREA: &str = "resume";

/// The keyword arguments of `resume(engine, snapshot, *, ...)`.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ResumeArgs {
    /// The call a person approved, to run first.
    pub approved_tool_call: Option<ToolCall>,
    /// A message to continue with.
    pub message: Option<Message>,
    /// Whether the call parked for approval is abandoned rather than run.
    pub abandon_approval: bool,
    /// The decisions on open interrupts, by interrupt id.
    pub resolutions: Option<IndexMap<String, InterruptResolution>>,
    /// Whether some interrupts may stay open.
    pub allow_partial_resolution: bool,
}

/// `resume(engine, snapshot, ...)` (`query.py:2067`): the run restored from
/// `snapshot` and driven on, its events through `cx`.
pub async fn resume(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _snapshot: &Map<String, Value>,
    _args: ResumeArgs,
) -> Result<(), TurnError> {
    Err(TurnError::unbuilt(AREA, "resume"))
}

/// `resume_interrupts(engine, resolutions, *, allow_partial)`
/// (`query.py:12616`): every decision checked before any is acted on, then
/// acted on in order inside one drive.
pub async fn resume_interrupts(
    engine: &QueryEngine,
    cx: &mut CallCx,
    resolutions: &IndexMap<String, InterruptResolution>,
    allow_partial: bool,
) -> Result<(), TurnError> {
    let now_ms = (engine.clock().time() * 1000.0) as i64;
    let plan = crate::contracts::interrupt::plan_resolution(
        &engine.pending_interrupts(),
        resolutions,
        allow_partial,
        Some(now_ms),
    )
    .map_err(|e| resolution_error(e.0))?;
    in_driving_turn(engine, cx, |engine, cx| {
        Box::pin(resume_interrupts_driven(engine, cx, plan))
    })
    .await
}

async fn resume_interrupts_driven(
    engine: &QueryEngine,
    cx: &mut CallCx,
    plan: Vec<(
        crate::contracts::interrupt::PendingInterrupt,
        InterruptResolution,
    )>,
) -> Result<(), TurnError> {
    use crate::contracts::interrupt::InterruptDecision;
    if engine.stop_requested() {
        for (interrupt, _) in &plan {
            release_by_id(engine, &interrupt.interrupt_id);
        }
        if engine.state() == LoopState::Awaiting {
            engine.transition_to(LoopState::Running)?;
        }
        return dispatch_cancel_teardown(engine, cx).await;
    }
    if engine.state() == LoopState::Awaiting {
        engine.transition_to(LoopState::Running)?;
        super::persist_snapshot(engine, cx).await?;
    }
    for (interrupt, resolution) in plan {
        // Released before the decision is acted on: an approved call
        // re-enters the dispatch, which must not read it as still parked.
        release_by_id(engine, &interrupt.interrupt_id);
        match resolution.decision {
            InterruptDecision::Abandon => {
                abandon_parked_call(engine, &interrupt);
                continue;
            }
            InterruptDecision::Deny => {
                let text = engine.rc().tool_result_approval_denied_placeholder.clone();
                settle_parked_call(engine, &interrupt.tool_call_id, &text, false, false);
                continue;
            }
            InterruptDecision::Answer => {
                settle_parked_call(
                    engine,
                    &interrupt.tool_call_id,
                    resolution.answer.as_deref().unwrap_or(""),
                    false,
                    interrupt.kind == InterruptKind::Question,
                );
                continue;
            }
            _ => {}
        }
        if history_has_tool_result(engine, &interrupt.tool_call_id) {
            continue;
        }
        let mut tool_call = tool_call_from_history(engine, &interrupt.tool_call_id)?;
        if let Some(updated) = &resolution.updated_input {
            tool_call = apply_updated_input(engine, &tool_call, updated.clone());
        }
        let mut sink = super::dispatch::RoundSink::plain();
        super::dispatch::dispatch_tool_preapproved(engine, cx, &tool_call, &mut sink).await?;
    }
    finish_resumed_drive(engine, cx, true).await
}

/// `redispatch_external_calls(engine)`: every parked external call handed
/// to its tool again, now that its executor is back.
///
/// The resume of an `external_call` interrupt is not an answer the host
/// composes but the same call dispatched again, through the whole path a
/// fresh call takes, with the gate skipped because it already let the call
/// through once; the tool owes the repeat the executor's own answer, keyed
/// by the call's id. The calls go in the order they were parked. One whose
/// executor is still away parks again under the identity it already had and
/// the run stays `AWAITING`; when nothing is left parked the run is
/// `RUNNING` and nothing is driven (the caller opens the next turn with
/// `run(None)`). A stopped run hands nothing over; a call whose result is
/// already in the history is released without running the tool again; an
/// approval or a question parked beside them stays parked.
pub async fn redispatch_external_calls(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    in_driving_turn(engine, cx, |engine, cx| {
        Box::pin(redispatch_external_calls_driven(engine, cx))
    })
    .await
}

async fn redispatch_external_calls_driven(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    let external = crate::contracts::interrupt::interrupts_of_kind(
        &engine.pending_interrupts(),
        InterruptKind::ExternalCall,
    );
    if engine.stop_requested() || external.is_empty() {
        return Ok(());
    }
    // Every parked call is found in the history before anything moves: an
    // interrupt naming a call the history does not hold is refused with the
    // run still AWAITING and nothing handed over.
    let mut calls: std::collections::HashMap<String, ToolCall> = std::collections::HashMap::new();
    for interrupt in &external {
        if !history_has_tool_result(engine, &interrupt.tool_call_id) {
            calls.insert(
                interrupt.interrupt_id.clone(),
                tool_call_from_history(engine, &interrupt.tool_call_id)?,
            );
        }
    }
    if engine.state() == LoopState::Awaiting {
        engine.transition_to(LoopState::Running)?;
    }
    // `dispatch_parking_holds(..., park=_park_pause_interrupt,
    // parked=reparked)`: a call whose executor is still away parks again.
    let mut sink = super::dispatch::RoundSink::new();
    for interrupt in external {
        if engine.stop_requested() {
            break;
        }
        if history_has_tool_result(engine, &interrupt.tool_call_id) {
            release_by_id(engine, &interrupt.interrupt_id);
            continue;
        }
        // `calls[interrupt.interrupt_id]`: every call without a result was
        // looked up above.
        let Some(tool_call) = calls.get(&interrupt.interrupt_id).cloned() else {
            return Err(TurnError::Internal(format!(
                "KeyError: {}",
                crate::prompts::str_repr(&interrupt.interrupt_id)
            )));
        };
        // Released only once the call has an answer, not before it is
        // dispatched: parking a call that is still recorded keeps the
        // identity the host was handed instead of minting a second one.
        let held = sink.parked.len();
        super::dispatch::dispatch_tool_preapproved(engine, cx, &tool_call, &mut sink).await?;
        if sink.parked.len() == held {
            release_by_id(engine, &interrupt.interrupt_id);
        }
    }
    if let Some(last) = sink.parked.last() {
        let event = super::dispatch::interrupt_parked_event(engine, last)?;
        super::yield_event(engine, cx, event).await?;
    }
    if !engine.pending_interrupts().is_empty() && engine.state() == LoopState::Running {
        engine.transition_to(LoopState::Awaiting)?;
    }
    super::persist_snapshot(engine, cx).await
}

/// The close of a resumed drive (`query.py:12731-12758`, `:12866-12891`):
/// back to `AWAITING` with a `message_stop` while anything is still parked,
/// else the `message_stop` and `COMPLETED`.
async fn finish_resumed_drive(
    engine: &QueryEngine,
    cx: &mut CallCx,
    persist_when_done: bool,
) -> Result<(), TurnError> {
    let stop = || {
        let usage = engine.total_usage();
        let mut payload = Map::new();
        payload.insert("turn_id".into(), Value::String(engine.turn_id()));
        payload.insert("stop_reason".into(), Value::from("tool_use"));
        payload.insert("tokens_used".into(), super::tokens_used_payload(&usage));
        payload.insert(
            "cache_hit_rate".into(),
            Value::from(usage.this_turn_cache_hit_rate()),
        );
        super::turn_event(engine, EventType::MessageStop, payload)
    };
    if !engine.pending_interrupts().is_empty() {
        if engine.state() == LoopState::Running {
            engine.transition_to(LoopState::Awaiting)?;
        }
        super::persist_snapshot(engine, cx).await?;
        return super::yield_event(engine, cx, stop()).await;
    }
    if persist_when_done {
        super::persist_snapshot(engine, cx).await?;
    }
    super::yield_event(engine, cx, stop()).await?;
    if !engine.is_terminal() {
        engine.transition_to(LoopState::Completed)?;
    }
    Ok(())
}

fn release_by_id(engine: &QueryEngine, interrupt_id: &str) {
    engine.with_state_host(|s| {
        s.pending_interrupts = release_interrupt(&s.pending_interrupts, Some(interrupt_id), None);
    });
}

/// `engine.clear_pending_approval(tool_call_id)` (`query_engine.py:3148`).
fn clear_pending_approval(engine: &QueryEngine, tool_call_id: &str) {
    engine.with_state_host(|s| {
        s.pending_interrupts = release_interrupt(&s.pending_interrupts, None, Some(tool_call_id));
    });
}

/// `_emit_dispatch_cancel_teardown(engine)` (`query.py:3191`).
async fn dispatch_cancel_teardown(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    super::helpers::synthesize_missing_tool_results(engine)?;
    let from = engine.state();
    engine.transition_to(LoopState::Cancelled)?;
    super::yield_event(
        engine,
        cx,
        super::state_change(engine, from, LoopState::Cancelled, "stop_requested"),
    )
    .await?;
    let mut payload = Map::new();
    payload.insert("turn_id".into(), Value::String(engine.turn_id()));
    payload.insert(
        "stop_reason".into(),
        Value::from(crate::contracts::types::StopReason::Cancelled.as_str()),
    );
    super::yield_event(
        engine,
        cx,
        super::turn_event(engine, EventType::MessageStop, payload),
    )
    .await
}

/// `async with engine.driving_turn():` (`query_engine.py:2112`) around a
/// resumed drive: the drive bound for `stop()`, then on every way out the
/// handle dropped, the soft stop left, the snapshot persisted and the
/// run's own background work retired.
async fn in_driving_turn<F>(engine: &QueryEngine, cx: &mut CallCx, body: F) -> Result<(), TurnError>
where
    F: for<'a> FnOnce(
        &'a QueryEngine,
        &'a mut CallCx,
    ) -> futures::future::BoxFuture<'a, Result<(), TurnError>>,
{
    use crate::ports::drive::TurnScope;
    let id = cx.drive();
    let scoped = async {
        let host = engine.host();
        if let Some(host) = &host {
            host.enter_drive(cx)?;
        }
        engine.set_active(cx, true);
        let result = body(engine, &mut *cx).await;
        engine.set_active(cx, false);
        if let Some(host) = &host {
            host.leave_drive(cx);
        }
        if engine.is_terminal() {
            super::terminal::soft_stop_leave(engine)?;
        }
        super::persist_snapshot(engine, cx).await?;
        super::retire_own_background_work(engine, cx).await?;
        result
    };
    if TurnScope::current() == Some(id) {
        scoped.await
    } else {
        TurnScope::run(id, scoped).await
    }
}

/// `_parsed_arguments(arguments_json)` (`query.py:12913`).
fn parsed_arguments(arguments_json: &str) -> Value {
    let text = if arguments_json.is_empty() {
        "{}"
    } else {
        arguments_json
    };
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(arguments_json.to_owned()))
}

/// `_tool_call_from_history(engine, tool_call_id)` (`query.py:11040`).
fn tool_call_from_history(engine: &QueryEngine, tool_call_id: &str) -> Result<ToolCall, TurnError> {
    for message in engine.history().iter() {
        for block in &message.content_blocks {
            if let ContentBlock::ToolUse(used) = block
                && used.tool_call_id == tool_call_id
            {
                let text = if used.arguments_json.is_empty() {
                    "{}"
                } else {
                    used.arguments_json.as_str()
                };
                let arguments = match serde_json::from_str::<Value>(text) {
                    Ok(Value::Object(map)) => map,
                    _ => Map::new(),
                };
                let mut call = ToolCall::new(used.name.clone(), arguments);
                call.id = tool_call_id.to_owned();
                return Ok(call);
            }
        }
    }
    Err(resolution_error(format!(
        "the call {} an interrupt parked is not in this run's history; the snapshot and the \
         interrupt describe different runs",
        crate::prompts::str_repr(tool_call_id)
    )))
}

/// `_apply_updated_input(engine, tool_call, updated_input)` (`query.py:11066`).
fn apply_updated_input(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    updated_input: Map<String, Value>,
) -> ToolCall {
    let mut corrected = ToolCall::new(tool_call.name.clone(), updated_input);
    corrected.id = tool_call.id.clone();
    let arguments_json = crate::json_utils::encode::dumps_serde(
        &Value::Object(corrected.arguments.clone()),
        crate::json_utils::encode::DumpOptions {
            ensure_ascii: false,
            ..Default::default()
        },
    );
    let history = engine.history();
    let mut rebuilt = crate::ports::engine_view::HistorySnapshot::new();
    let mut changed = false;
    for i in 0..history.len() {
        let Some(shared) = history.get_shared(i) else {
            continue;
        };
        let touches = shared
            .content_blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse(u) if u.tool_call_id == tool_call.id));
        if touches {
            let mut message = (**shared).clone();
            for block in message.content_blocks.iter_mut() {
                if let ContentBlock::ToolUse(used) = block
                    && used.tool_call_id == tool_call.id
                    && used.arguments_json != arguments_json
                {
                    used.arguments_json = arguments_json.clone();
                    changed = true;
                }
            }
            rebuilt.push(std::sync::Arc::new(message));
        } else {
            rebuilt.push(shared.clone());
        }
    }
    if changed {
        engine.set_history(rebuilt);
    }
    let fingerprint =
        intent::fingerprint_arguments(&corrected.name, &Value::Object(corrected.arguments.clone()));
    engine.with_state_host(|s| {
        if let Some(at) = intent::find_intent(&s.open_intents, &tool_call.id) {
            s.open_intents[at].arguments_fingerprint = fingerprint;
        }
    });
    corrected
}

/// `_assert_history_has_matching_pending_tool_use(engine, tool_call)`
/// (`query.py:12929`).
fn assert_history_has_matching_pending_tool_use(
    engine: &QueryEngine,
    tool_call: &ToolCall,
) -> Result<(), TurnError> {
    let value_error = |message: String| {
        TurnError::Port(crate::ports::PortError::exception(
            [
                "builtins.ValueError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            message,
        ))
    };
    let pending = engine.pending_interrupts();
    let parked = find_interrupt_for_call(&pending, &tool_call.id);
    if parked.is_none_or(|p| p.kind != InterruptKind::Approval) {
        let expected: Vec<String> =
            crate::contracts::interrupt::interrupts_of_kind(&pending, InterruptKind::Approval)
                .iter()
                .map(|i| crate::prompts::str_repr(&i.tool_call_id))
                .collect();
        return Err(value_error(format!(
            "approved tool call is not a parked approval: expected one of [{}], got {}",
            expected.join(", "),
            crate::prompts::str_repr(&tool_call.id)
        )));
    }
    let expected_fingerprint =
        intent::fingerprint_arguments(&tool_call.name, &Value::Object(tool_call.arguments.clone()));
    for message in engine.history().iter() {
        for block in &message.content_blocks {
            let ContentBlock::ToolUse(used) = block else {
                continue;
            };
            if used.tool_call_id != tool_call.id {
                continue;
            }
            if used.name != tool_call.name {
                return Err(value_error(format!(
                    "approved tool call does not match pending tool name: {}",
                    tool_call.id
                )));
            }
            if intent::fingerprint_arguments(&used.name, &parsed_arguments(&used.arguments_json))
                != expected_fingerprint
            {
                return Err(value_error(format!(
                    "approved tool call does not match pending tool input: {}",
                    tool_call.id
                )));
            }
            return Ok(());
        }
    }
    Err(value_error(format!(
        "approved tool call is not pending in history: {}",
        tool_call.id
    )))
}

/// The qualified name of `InterruptResolutionError` and its base.
const INTERRUPT_RESOLUTION_ERROR: [&str; 2] = [
    "protocore.contracts.interrupt.InterruptResolutionError",
    "builtins.ValueError",
];

/// `raise InterruptResolutionError(message)`.
fn resolution_error(message: String) -> TurnError {
    TurnError::Port(crate::ports::PortError::exception(
        INTERRUPT_RESOLUTION_ERROR,
        message,
    ))
}

/// `_history_has_tool_result(engine, tool_call_id)` (`query.py:12905`).
pub fn history_has_tool_result(engine: &QueryEngine, tool_call_id: &str) -> bool {
    engine.history().iter().any(|message| {
        message.content_blocks.iter().any(
            |block| matches!(block, ContentBlock::ToolResult(r) if r.tool_call_id == tool_call_id),
        )
    })
}

/// `_settle_parked_call(engine, *, tool_call_id, content, is_error,
/// operator_reply)` (`query.py:11104`): the result written where the
/// tool's would have gone, the durable record settled and dropped, the
/// call's name forgotten.
pub fn settle_parked_call(
    engine: &QueryEngine,
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    operator_reply: bool,
) {
    let mut metadata = Map::new();
    if operator_reply {
        metadata.insert(OPERATOR_WORDS_METADATA_KEY.into(), Value::Bool(true));
    }
    crate::runtime::query::helpers::insert_tool_result_after_use(
        engine,
        tool_call_id,
        content,
        is_error,
        metadata,
    );
    engine.with_state_host(|s| {
        if let Some(at) = intent::find_intent(&s.open_intents, tool_call_id) {
            intent::settle_intent(&mut s.open_intents[at], content);
            // `_forget_intent`: the record whose call history now answers.
            s.open_intents.remove(at);
        }
    });
    super::stream::forget_tool_name(engine, tool_call_id);
}

/// `_abandon_parked_call(engine, interrupt)`: close a parked call that will
/// never be answered, with what is true of it. A call held at a gate or on
/// a question never reached an effect worth hiding, and is closed as never
/// approved. An external call did: it was handed to an executor that went
/// away, so it may have run or may still be running, and telling the model
/// it never ran invites the repeat the pause exists to prevent; it is
/// closed with the unknown outcome a call lost in flight gets.
pub fn abandon_parked_call(
    engine: &QueryEngine,
    interrupt: &crate::contracts::interrupt::PendingInterrupt,
) {
    if interrupt.kind == InterruptKind::ExternalCall {
        close_external_call_as_unknown(engine, &interrupt.tool_call_id);
        return;
    }
    abandon_pending_approval(engine, &interrupt.tool_call_id);
}

/// `_close_external_call_as_unknown(engine, tool_call_id)`: an abandoned
/// external call answered with the unknown-outcome text, its intent settled
/// as unknown and forgotten, the call's name forgotten.
pub fn close_external_call_as_unknown(engine: &QueryEngine, tool_call_id: &str) {
    let rc = engine.rc();
    let text =
        engine.with_state_host(
            |s| match intent::find_intent(&s.open_intents, tool_call_id) {
                Some(at) => intent::unknown_outcome_text(&s.open_intents[at], &rc).to_owned(),
                None => rc.tool_result_unknown_outcome_placeholder.clone(),
            },
        );
    crate::runtime::query::helpers::insert_tool_result_after_use(
        engine,
        tool_call_id,
        &text,
        false,
        Map::new(),
    );
    engine.with_state_host(|s| {
        if let Some(at) = intent::find_intent(&s.open_intents, tool_call_id) {
            intent::settle_unknown(&mut s.open_intents[at]);
            // `_forget_intent`.
            s.open_intents.remove(at);
        }
    });
    super::stream::forget_tool_name(engine, tool_call_id);
}

/// `_abandon_pending_approval(engine, tool_call_id)` (`query.py:2226`): the
/// parked call closed with the result that says it was never approved and
/// never ran, and its durable record settled.
pub fn abandon_pending_approval(engine: &QueryEngine, tool_call_id: &str) {
    let text = engine
        .rc()
        .tool_result_approval_abandoned_placeholder
        .clone();
    settle_parked_call(engine, tool_call_id, &text, false, false);
}

/// `_message_text(message)` (`query.py:10987`): the text blocks of a
/// message joined by newlines.
pub fn message_text(message: &Message) -> String {
    message
        .content_blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `answer_pending(engine, tool_call_id, content, *, is_error,
/// operator_words)` (`query.py:12761`): the answer written as the result of
/// the call that asked, the wait released, the run out of `AWAITING` once
/// nothing else is parked, and a snapshot persisted. An approval, or a call
/// the run is not waiting on, is refused with nothing changed.
pub async fn answer_pending(
    engine: &QueryEngine,
    cx: &mut CallCx,
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    operator_words: bool,
) -> Result<(), TurnError> {
    let open = engine.with_state_host(|s| s.pending_interrupts.clone());
    let Some(waiting) = find_interrupt_for_call(&open, tool_call_id).cloned() else {
        let ids: Vec<String> = open
            .iter()
            .map(|i| crate::prompts::str_repr(&i.tool_call_id))
            .collect();
        return Err(resolution_error(format!(
            "this run is not waiting on call {}; it is waiting on [{}]",
            crate::prompts::str_repr(tool_call_id),
            ids.join(", ")
        )));
    };
    if waiting.kind == InterruptKind::Approval {
        return Err(resolution_error(format!(
            "call {} is parked for an approval, which is decided rather than answered; \
             resolve it with resume_interrupts or resume_approved_tool",
            crate::prompts::str_repr(tool_call_id)
        )));
    }
    if !history_has_tool_result(engine, tool_call_id) {
        settle_parked_call(
            engine,
            tool_call_id,
            content,
            is_error,
            operator_words && waiting.kind == InterruptKind::Question,
        );
    }
    engine.with_state_host(|s| {
        s.pending_interrupts =
            release_interrupt(&s.pending_interrupts, Some(&waiting.interrupt_id), None);
    });
    let still_waiting = engine.with_state_host(|s| !s.pending_interrupts.is_empty());
    if engine.state() == LoopState::Awaiting && !still_waiting {
        engine.transition_to(LoopState::Running)?;
    }
    super::persist_snapshot(engine, cx).await
}

/// `resume_approved_tool(engine, tool_call)` (`query.py:12815`): one
/// approved call run through the dispatch with its approval given.
pub async fn resume_approved_tool(
    engine: &QueryEngine,
    cx: &mut CallCx,
    tool_call: &ToolCall,
) -> Result<(), TurnError> {
    let tool_call = tool_call.clone();
    in_driving_turn(engine, cx, move |engine, cx| {
        Box::pin(async move {
            if history_has_tool_result(engine, &tool_call.id) {
                clear_pending_approval(engine, &tool_call.id);
                return Ok(());
            }
            if engine.stop_requested() {
                clear_pending_approval(engine, &tool_call.id);
                if engine.state() == LoopState::Awaiting {
                    engine.transition_to(LoopState::Running)?;
                }
                return dispatch_cancel_teardown(engine, cx).await;
            }
            assert_history_has_matching_pending_tool_use(engine, &tool_call)?;
            if engine.state() == LoopState::Awaiting {
                engine.transition_to(LoopState::Running)?;
                super::persist_snapshot(engine, cx).await?;
            }
            let mut sink = super::dispatch::RoundSink::plain();
            super::dispatch::dispatch_tool_preapproved(engine, cx, &tool_call, &mut sink).await?;
            clear_pending_approval(engine, &tool_call.id);
            finish_resumed_drive(engine, cx, false).await
        })
    })
    .await
}

/// What `restore_queued_items(engine)` handed back: `_restored_queue_text`
/// of the items, and each item's `to_dict()`.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct RestoredQueue {
    /// The items' text, as the next user message carries it.
    pub text: String,
    /// Each item as its JSON object.
    pub items: Vec<Value>,
}

/// `_restored_queue_text(items)` (`query.py:1600`): the stripped texts of
/// the items that have any, a blank line between two.
pub fn restored_queue_text<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    texts
        .into_iter()
        .map(crate::runtime::skill_index::py_strip)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `restore_queued_items(engine)` (`runtime/live_control.py:182`): the
/// steer and follow-up queues drained, each item whole, steers first;
/// `_restored_queue_text(items)` (`query.py:1601`) beside them.
pub fn restore_queued_items(engine: &QueryEngine) -> Result<RestoredQueue, TurnError> {
    // `engine._steer_queue = []; engine._follow_up_queue = []`, where a
    // list the host holds as a queue can no longer change under it.
    let items = engine.read_queues({
        let engine = engine.clone();
        move || engine.replace_live_queues(|_| true, |q| q.restore())
    });
    let text = restored_queue_text(items.iter().map(|item| item.text.as_str()));
    Ok(RestoredQueue {
        text,
        items: items
            .iter()
            .map(|item| Value::Object(item.to_dict()))
            .collect(),
    })
}

/// `_reload_live_control(engine)` (`query.py:1585`): the host's
/// `reload_live_control`, when it has one.
pub async fn reload_live_control(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    let Some(host) = engine
        .host()
        .filter(|host| host.has_attr("reload_live_control"))
    else {
        return Ok(());
    };
    host.call_attr_with_engine(cx, "reload_live_control")
        .await?;
    Ok(())
}

/// `_persist_live_control(engine)` (`query.py:1593`): the host's
/// `persist_live_control`, when it has one.
pub async fn persist_live_control(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    let Some(host) = engine
        .host()
        .filter(|host| host.has_attr("persist_live_control"))
    else {
        return Ok(());
    };
    host.call_attr_with_engine(cx, "persist_live_control")
        .await?;
    Ok(())
}

/// What a placement took out of a queue: the items placed, how many are
/// left, and the queue as it was before (assigned afresh).
type Placed = (Vec<QueuedPrompt>, usize, Vec<QueueEntry>);

/// What a placement took out of a queue: the items placed and how many are
/// left.
type Taken = (Vec<QueuedPrompt>, usize);

/// The placement of [`inject_queue_into_history`] on the state: the front of
/// the steer queue (`steer`) or the follow-up queue placed into the history,
/// the rest assigned as the queue afresh.
fn take_placed(
    engine: &QueryEngine,
    steer: bool,
    enabled: bool,
    mode: crate::contracts::runtime_constants::QueueDrainMode,
) -> Result<Option<Taken>, TurnError> {
    let placed = engine.with_state_host(|s| -> Result<Option<Placed>, TurnError> {
        let queue = if steer {
            &mut s.live_queues.steer
        } else {
            &mut s.live_queues.follow_up
        };
        if !enabled || queue.is_empty() {
            return Ok(None);
        }
        // `[QueuedPrompt.from_dict(raw) for raw in raw_queue]`.
        let items = queue
            .iter()
            .map(|raw| match raw {
                QueueEntry::Dict(map) => QueuedPrompt::from_dict(map)
                    .map_err(|missing| TurnError::Internal(format!("KeyError: '{}'", missing.0))),
                QueueEntry::Prompt(item) => Ok(item.clone()),
                QueueEntry::Other { .. } => Err(TurnError::Internal(
                    "a queued entry that is not a dict cannot be placed".into(),
                )),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let count = placed_count(items.len(), mode);
        let Some(message) = placed_as_user_message(&items[..count]) else {
            return Ok(None);
        };
        s.history.push(message);
        let remaining: Vec<QueueEntry> = items[count..]
            .iter()
            .map(|item| QueueEntry::Dict(item.to_dict()))
            .collect();
        let left = remaining.len();
        // `engine._steer_queue = remaining_dicts` (or the follow-up's).
        let old = std::mem::replace(queue, remaining);
        // `note_placed(engine, [item.id for item in placed])`: the write-back
        // calls consumed exactly what this `queue_update` names.
        s.live_queues
            .note_placed(items[..count].iter().map(|item| item.id.as_str()));
        Ok(Some((items[..count].to_vec(), left, old)))
    })?;
    let Some((placed, remaining, old)) = placed else {
        return Ok(None);
    };
    engine.replaced_lists(|r| {
        if steer {
            r.steer_queue.note(|| old);
        } else {
            r.follow_up_queue.note(|| old);
        }
    });
    Ok(Some((placed, remaining)))
}

/// `_inject_queue_into_history(engine, kind=..., raw_queue=..., mode=...)`
/// (`query.py:1604-1632`): the front of the queue placed as one user
/// message, the rest left queued: the steer queue for `kind` `"steer"`,
/// the follow-up queue for any other.
pub fn inject_queue_into_history(
    engine: &QueryEngine,
    kind: &str,
    mode: crate::contracts::runtime_constants::QueueDrainMode,
) -> Result<Option<TurnEvent>, TurnError> {
    let enabled = engine.rc().steer_follow_up_enabled;
    let steer = kind == KIND_STEER;
    // The host may hold the queue as a list of its own: read where it can no
    // longer change until the rest is assigned, as the reference reads
    // `engine._steer_queue` right here (the placement appends to the history
    // and reads none of it).
    let placed = engine.read_queues({
        let engine = engine.clone();
        move || take_placed(&engine, steer, enabled, mode)
    })?;
    let Some((placed, remaining)) = placed else {
        return Ok(None);
    };
    let mut payload = Map::new();
    payload.insert(
        "placed".into(),
        Value::Array(
            placed
                .iter()
                .map(|item| Value::from(item.id.clone()))
                .collect(),
        ),
    );
    payload.insert("kind".into(), Value::from(kind));
    payload.insert("remaining".into(), Value::from(remaining));
    Ok(Some(super::turn_event(
        engine,
        EventType::QueueUpdate,
        payload,
    )))
}

/// `_inject_steer_into_history(engine)` (`query.py:1635`).
pub fn inject_steer_into_history(engine: &QueryEngine) -> Result<Option<TurnEvent>, TurnError> {
    inject_queue_into_history(engine, KIND_STEER, engine.rc().steer_default_mode)
}

/// `_inject_follow_up_into_history(engine)` (`query.py:1644`).
pub fn inject_follow_up_into_history(engine: &QueryEngine) -> Result<Option<TurnEvent>, TurnError> {
    inject_queue_into_history(engine, KIND_FOLLOW_UP, engine.rc().follow_up_default_mode)
}

/// `_model_changed_event(engine, *restored_rung, reason="snapshot_restore")`
/// (`query.py:2434-2439`): the rung a restore re-seated the run on,
/// announced by the first drive after it.
pub fn restored_model_change_event(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<Option<TurnEvent>, TurnError> {
    let Some((from, to)) = engine.with_state(cx, |s| s.restored_model_change.take()) else {
        return Ok(None);
    };
    let mut payload = Map::new();
    payload.insert("from".into(), Value::from(from));
    payload.insert("to".into(), Value::from(to));
    payload.insert("reason".into(), Value::from("snapshot_restore"));
    payload.insert("error_class".into(), Value::Null);
    payload.insert("failure".into(), Value::Null);
    Ok(Some(TurnEvent::new(
        EventType::ModelChanged,
        engine.config().run_id.clone(),
        payload,
    )))
}
