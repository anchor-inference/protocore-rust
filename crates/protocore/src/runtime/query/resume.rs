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

use crate::contracts::interrupt::InterruptResolution;
use crate::contracts::types::{Message, ToolCall};
use crate::ports::drive::CallCx;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::live_control::{
    KIND_FOLLOW_UP, KIND_STEER, QueueEntry, QueuedPrompt, placed_as_user_message, placed_count,
};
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

/// `answer_pending(engine, tool_call_id, content, *, is_error,
/// operator_words)` (`query.py:12761`).
pub async fn answer_pending(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _tool_call_id: &str,
    _content: &str,
    _is_error: bool,
    _operator_words: bool,
) -> Result<(), TurnError> {
    Err(TurnError::unbuilt(AREA, "answer_pending"))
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
pub async fn reload_live_control(engine: &QueryEngine, _cx: &mut CallCx) -> Result<(), TurnError> {
    if engine
        .host()
        .is_some_and(|host| host.has_attr("reload_live_control"))
    {
        return Err(TurnError::unbuilt(
            AREA,
            "reload_live_control before an assistant message",
        ));
    }
    Ok(())
}

/// `_persist_live_control(engine)` (`query.py:1593`): the host's
/// `persist_live_control`, when it has one.
pub async fn persist_live_control(engine: &QueryEngine, _cx: &mut CallCx) -> Result<(), TurnError> {
    if engine
        .host()
        .is_some_and(|host| host.has_attr("persist_live_control"))
    {
        return Err(TurnError::unbuilt(
            AREA,
            "persist_live_control after the queues changed",
        ));
    }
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
    if engine.with_state(cx, |s| s.restored_model_change.is_none()) {
        return Ok(None);
    }
    Err(TurnError::unbuilt(
        AREA,
        "_model_changed_event after a restore",
    ))
}
