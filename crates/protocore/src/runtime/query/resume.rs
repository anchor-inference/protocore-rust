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
use crate::contracts::types::{
    ContentBlock, Message, MessageRole, OPERATOR_WORDS_METADATA_KEY, ToolCall, ToolResultBlock,
};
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
pub struct ResumeArgs {
    pub approved_tool_call: Option<ToolCall>,
    pub message: Option<Message>,
    pub abandon_approval: bool,
    pub resolutions: Option<IndexMap<String, InterruptResolution>>,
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
/// (`query.py:12616`).
pub async fn resume_interrupts(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _resolutions: &IndexMap<String, InterruptResolution>,
    _allow_partial: bool,
) -> Result<(), TurnError> {
    Err(TurnError::unbuilt(AREA, "resume_interrupts"))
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

/// `_insert_tool_result_after_use(engine.history, ...)` (`query.py:11460`):
/// the result placed directly after the assistant turn that made the call.
fn insert_tool_result_after_use(
    engine: &QueryEngine,
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    metadata: Map<String, Value>,
) -> bool {
    let history = engine.history();
    let Some(index) = history.iter().position(|m| {
        m.role == MessageRole::Assistant
            && m.content_blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse(u) if u.tool_call_id == tool_call_id))
    }) else {
        return false;
    };
    let mut block = ToolResultBlock::new(tool_call_id.to_owned(), content.to_owned());
    block.is_error = is_error;
    block.metadata = metadata;
    let result = Message::new(MessageRole::Tool, vec![ContentBlock::ToolResult(block)]);
    let mut rebuilt = crate::ports::engine_view::HistorySnapshot::new();
    for i in 0..history.len() {
        if let Some(shared) = history.get_shared(i) {
            rebuilt.push(shared.clone());
        }
        if i == index {
            rebuilt.push(std::sync::Arc::new(result.clone()));
        }
    }
    engine.set_history(rebuilt);
    true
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
    insert_tool_result_after_use(engine, tool_call_id, content, is_error, metadata);
    engine.with_state_host(|s| {
        if let Some(at) = intent::find_intent(&s.open_intents, tool_call_id) {
            intent::settle_intent(&mut s.open_intents[at], content);
            // `_forget_intent`: the record whose call history now answers.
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

/// `resume_approved_tool(engine, tool_call)` (`query.py:12815`).
pub async fn resume_approved_tool(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _tool_call: &ToolCall,
) -> Result<(), TurnError> {
    Err(TurnError::unbuilt(AREA, "resume_approved_tool"))
}

/// What `restore_queued_items(engine)` handed back: `_restored_queue_text`
/// of the items, and each item's `to_dict()`.
#[derive(Clone, Debug, Default)]
pub struct RestoredQueue {
    pub text: String,
    pub items: Vec<Value>,
}

/// `restore_queued_items(engine)` (`runtime/live_control.py:182`): the
/// steer and follow-up queues drained, each item whole, steers first;
/// `_restored_queue_text(items)` (`query.py:1601`) beside them.
pub fn restore_queued_items(engine: &QueryEngine) -> Result<RestoredQueue, TurnError> {
    let items = engine.with_state_host(|s| s.live_queues.restore());
    let text = items
        .iter()
        .map(|item| item.stripped())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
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

/// `_inject_queue_into_history(engine, kind=..., raw_queue=..., mode=...)`
/// (`query.py:1604-1632`): the front of the queue placed as one user
/// message, the rest left queued.
fn inject_queue_into_history(
    engine: &QueryEngine,
    kind: &'static str,
) -> Result<Option<TurnEvent>, TurnError> {
    let rc = engine.rc();
    let mode = if kind == KIND_STEER {
        rc.steer_default_mode
    } else {
        rc.follow_up_default_mode
    };
    let enabled = rc.steer_follow_up_enabled;
    let placed = engine.with_state_host(
        |s| -> Result<Option<(Vec<QueuedPrompt>, usize)>, TurnError> {
            let queue = if kind == KIND_STEER {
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
                    QueueEntry::Dict(map) => QueuedPrompt::from_dict(map).map_err(|missing| {
                        TurnError::Internal(format!("KeyError: '{}'", missing.0))
                    }),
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
            *queue = remaining;
            Ok(Some((items[..count].to_vec(), left)))
        },
    )?;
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
    inject_queue_into_history(engine, KIND_STEER)
}

/// `_inject_follow_up_into_history(engine)` (`query.py:1644`).
pub fn inject_follow_up_into_history(engine: &QueryEngine) -> Result<Option<TurnEvent>, TurnError> {
    inject_queue_into_history(engine, KIND_FOLLOW_UP)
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
