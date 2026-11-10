// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the tool round.
//!
//! The turn's loop (`super::stream_one_assistant_message`) hands the calls
//! of an assistant message to [`dispatch_tool_calls`] - the inline block of
//! `_stream_one_assistant_message` from the per-message cap to the end of
//! the batching walk (`query.py:4151-4797`) - and reads back what the
//! round left: the calls a gate parked, and whether a corrective turn went
//! in. The turn's start replays the outcomes the store recorded
//! (`_replay_recorded_tool_outcomes`, `:11349`), settles the intents a run
//! left open (`_settle_interrupted_tool_intents`, `:11197`) and forgets the
//! answered ones (`_discard_answered_tool_outcomes`, `:11433`). What is not
//! built is [`TurnError::Unbuilt`].

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::terminal::LOGGER;
use crate::contracts::interrupt::PendingInterrupt;
use crate::contracts::tool_outcome::{ToolInvocationRecord, ToolInvocationState};
use crate::contracts::turn_policy::TurnFlagsCell;
use crate::contracts::types::ToolCall;
use crate::contracts::types::{
    ContentBlock, ContractModel, Message, MessageRole, ToolResultBlock, ToolUseBlock,
};
use crate::json_utils::loads_lenient;
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::runtime::events::EventType;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::intent;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::tool_outcomes::{result_position, unanswered_tool_uses};
use crate::runtime::turn_policies::TurnPolicyRegistry;

const AREA: &str = "dispatch";

/// `block.content[:200]`: what a replayed result settles its intent with.
const INTENT_RESULT_PREVIEW_CHARS: usize = 200;

/// What one tool round left for the loop.
#[derive(Clone, Debug, Default)]
pub struct DispatchRound {
    /// `parked_calls`: every call of the message a gate held, in the order
    /// the model asked for them.
    pub parked_calls: Vec<PendingInterrupt>,
    /// `self_verify_injected`: a corrective turn went in and the walk
    /// stopped without finalising.
    pub self_verify_injected: bool,
}

/// The tool round of `_stream_one_assistant_message` (`query.py:4151-4797`):
/// the per-message cap, the calls held for rules, the hook predicate and
/// its cancel checkpoint, the parallel and delegation partitions, and the
/// walk over `pending_tool_calls` in batches. Every result lands in the
/// history; `max_messages` grows by the corrective turns it grants.
pub async fn dispatch_tool_calls(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _flags: &TurnFlagsCell,
    _policies: &TurnPolicyRegistry,
    _pending_tool_calls: &[ToolCall],
    _max_messages: &mut i64,
) -> Result<DispatchRound, TurnError> {
    Err(TurnError::unbuilt(
        AREA,
        "the tool round of _stream_one_assistant_message",
    ))
}

/// `_interrupt_parked_event(engine, parked_calls[0])` (`query.py:11018`):
/// the one announcement of a message whose calls a gate held.
pub fn interrupt_parked_event(
    _engine: &QueryEngine,
    _parked: &PendingInterrupt,
) -> Result<TurnEvent, TurnError> {
    Err(TurnError::unbuilt(AREA, "_interrupt_parked_event"))
}

/// `_parsed_arguments(arguments_json)` (`query.py:12913`): the values a
/// stored `tool_use` stands for (`json.loads(arguments_json or "{}")`), or
/// the text itself when it is not JSON.
pub fn parsed_arguments(arguments_json: &str) -> Value {
    let text = if arguments_json.is_empty() {
        "{}"
    } else {
        arguments_json
    };
    loads_lenient(text).unwrap_or_else(|_| Value::String(arguments_json.to_owned()))
}

/// Whether `record` answers the unanswered `use_`: the same call id and the
/// digest of the same arguments (`query.py:11376-11380`).
fn answers(record: &ToolInvocationRecord, use_: &ToolUseBlock) -> bool {
    intent::fingerprint_arguments(&use_.name, &parsed_arguments(&use_.arguments_json))
        == record.arguments_digest
}

/// The calls of `history` no result answers yet.
fn unanswered_of(history: &HistorySnapshot) -> IndexMap<String, ToolUseBlock> {
    let messages: Vec<Message> = history.to_vec();
    unanswered_tool_uses(&messages)
}

/// `place_result_in_source_order(engine.history, block)` over the engine's
/// history, the messages shared.
fn place_in_history(engine: &QueryEngine, block: ToolResultBlock) -> bool {
    let history = engine.history();
    let Some(at) = result_position(
        &(0..history.len())
            .filter_map(|i| history.get_shared(i).cloned())
            .collect::<Vec<_>>(),
        &block.tool_call_id,
    ) else {
        return false;
    };
    let mut messages: Vec<Arc<Message>> = (0..history.len())
        .filter_map(|i| history.get_shared(i).cloned())
        .collect();
    messages.insert(
        at,
        Arc::new(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(block)],
        )),
    );
    engine.set_history(messages.into_iter().collect());
    true
}

/// `_replay_recorded_tool_outcomes(engine)` (`query.py:11349`): place the
/// outcomes the store holds for calls history has not answered. A finished
/// record is placed as the result (a `tool_result` event marked
/// `replayed`), settling and forgetting its intent; a started one moves the
/// call's intent to in flight (committing one when there is none), so the
/// sweep reports its outcome as unknown. The snapshot is written before the
/// store forgets anything.
pub async fn replay_recorded_tool_outcomes(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    let Some(store) = cx.ports().tool_outcome_store.clone() else {
        return Ok(());
    };
    let config = engine.config();
    let records = store
        .list_run(cx, &config.tenant_id, &config.run_id)
        .await?;
    if records.is_empty() {
        return Ok(());
    }
    let unanswered = unanswered_of(&engine.history());
    let mut placed = false;
    for record in records {
        let Some(use_) = unanswered.get(&record.tool_call_id) else {
            continue;
        };
        if !answers(&record, use_) {
            continue;
        }
        if record.state == ToolInvocationState::Finished
            && let Some(outcome) = record.outcome.clone()
        {
            let block =
                ToolResultBlock::from_json(Value::Object(outcome)).map_err(TurnError::Internal)?;
            if !place_in_history(engine, block.clone()) {
                continue;
            }
            placed = true;
            let preview: String = block
                .content
                .chars()
                .take(INTENT_RESULT_PREVIEW_CHARS)
                .collect();
            engine.with_state(cx, |s| {
                // `settle_intent(intent, ...)` then `_forget_intent`: the
                // record leaves the open list either way.
                if let Some(at) = intent::find_intent(&s.open_intents, &record.tool_call_id) {
                    let mut settled = s.open_intents.remove(at);
                    intent::settle_intent(&mut settled, preview);
                }
            });
            // `engine.forget_tool_name(...)`: the native engine keeps no
            // pending call names, so there is nothing to forget.
            tracing::warn!(
                target: LOGGER,
                "DIAG query.tool_outcome.replayed run={} tool={} call_id={}",
                config.run_id,
                record.tool_name,
                record.tool_call_id,
            );
            let mut payload = Map::new();
            payload.insert(
                "tool_call_id".into(),
                Value::from(record.tool_call_id.clone()),
            );
            payload.insert("content".into(), Value::from(block.content.clone()));
            payload.insert("is_error".into(), Value::Bool(block.is_error));
            payload.insert("replayed".into(), Value::Bool(true));
            if !block.images.is_empty() {
                payload.insert(
                    "images".into(),
                    Value::Array(
                        block
                            .images
                            .iter()
                            .map(|image| Value::Object(image.event_entry()))
                            .collect(),
                    ),
                );
            }
            let event = super::turn_event(engine, EventType::ToolResult, payload);
            super::yield_event(engine, cx, event).await?;
            continue;
        }
        let arguments = parsed_arguments(&use_.arguments_json);
        engine.with_state(cx, |s| {
            match intent::find_intent(&s.open_intents, &record.tool_call_id) {
                None => {
                    let mut made = intent::commit_intent(
                        &record.tool_name,
                        &record.tool_call_id,
                        &config.rc,
                        &arguments,
                        intent::DISPATCHED,
                        &config.tool_roles,
                    );
                    made.repeat_safe = record.repeat_safe;
                    s.open_intents.push(made);
                }
                // The batch snapshot recorded the call before its gate; the
                // store says it got past it. A parked or questioning call is
                // left alone.
                Some(at) if s.open_intents[at].state == intent::RESERVED => {
                    intent::mark_dispatched(&mut s.open_intents[at]);
                }
                Some(_) => {}
            }
        });
    }
    if placed {
        super::persist_snapshot(engine, cx).await?;
    }
    Ok(())
}

/// `_discard_answered_tool_outcomes(engine)` (`query.py:11433`): forget
/// every record whose call history now answers, or never held.
pub async fn discard_answered_tool_outcomes(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    let Some(store) = cx.ports().tool_outcome_store.clone() else {
        return Ok(());
    };
    let config = engine.config();
    let records = store
        .list_run(cx, &config.tenant_id, &config.run_id)
        .await?;
    if records.is_empty() {
        return Ok(());
    }
    let unanswered = unanswered_of(&engine.history());
    let done: Vec<String> = records
        .iter()
        .filter(|record| {
            !unanswered
                .get(&record.tool_call_id)
                .is_some_and(|use_| answers(record, use_))
        })
        .map(|record| record.invocation_id.clone())
        .collect();
    if !done.is_empty() {
        store
            .discard(cx, &config.tenant_id, &config.run_id, done)
            .await?;
    }
    Ok(())
}

/// `if engine.open_intents: async for evt in
/// _settle_interrupted_tool_intents(engine)` (`query.py:2454`,
/// `:11197`). The native state carries no open intents until the area
/// builds them, so a run never has one to settle.
pub async fn settle_interrupted_tool_intents(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
) -> Result<(), TurnError> {
    Ok(())
}
