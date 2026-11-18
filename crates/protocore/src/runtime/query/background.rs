// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the background
//! work a run left running, woken between assistant messages.
//!
//! `_background_wake_events` (`query.py:1548`) runs the wake check
//! (`_maybe_place_background_wakes`, `:1477`) at the top of every message
//! of the loop and after every tool round, and emits what it found.

use serde_json::{Map, Value, json};

use crate::contracts::background::describe_finished_task;
use crate::contracts::types::{
    Message, MessageRole, SYNTHETIC_RECOVERY_BACKGROUND_WAKE, SYNTHETIC_RECOVERY_METADATA_KEY,
};
use crate::ports::drive::CallCx;
use crate::runtime::events::types::EventType;
use crate::runtime::query_engine::{QueryEngine, TurnError};

/// `BACKGROUND_DETACHED_NO_POOL` (`query.py:1447`): commands were running
/// and no pool is bound to answer for them.
pub const BACKGROUND_DETACHED_NO_POOL: &str = "no_pool_bound";
/// `BACKGROUND_DETACHED_SESSION_NOT_REATTACHED` (`:1450`).
pub const BACKGROUND_DETACHED_SESSION_NOT_REATTACHED: &str = "session_not_reattached";
/// `BACKGROUND_DETACHED_TASKS_NOT_READOPTED` (`:1455`).
pub const BACKGROUND_DETACHED_TASKS_NOT_READOPTED: &str = "tasks_not_readopted";

const LOGGER: &str = "protocore.runtime.query";

/// `_background_detach_reported` (`query_engine.py:1599`): the detach is
/// reported once per run. An engine slot: not in `_REARM_PRESERVED_ATTRS`,
/// so a re-arm lowers it.
#[derive(Debug, Default, Clone, Copy)]
#[non_exhaustive]
pub struct BackgroundDetachReported(pub bool);

/// `_BackgroundWakeOutcome` (`query.py:1459`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackgroundWakeOutcome {
    /// The background tasks whose results were placed.
    pub task_ids: Vec<String>,
    /// Why the wake was not placed in this turn, or empty when it was.
    pub detached_reason: &'static str,
}

/// `_maybe_place_background_wakes(engine)` (`query.py:1477-1545`).
pub async fn maybe_place_background_wakes(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<BackgroundWakeOutcome, TurnError> {
    if !engine.rc().background_tasks_enabled {
        return Ok(BackgroundWakeOutcome::default());
    }
    if engine.config().run_depth > 0 {
        return Ok(BackgroundWakeOutcome::default());
    }
    let resumed = engine.with_state(cx, |s| s.resumed_background_task_ids.clone());
    let Some(pool) = cx.ports().background_pool.clone() else {
        if !resumed.is_empty() {
            return Ok(BackgroundWakeOutcome {
                task_ids: Vec::new(),
                detached_reason: BACKGROUND_DETACHED_NO_POOL,
            });
        }
        return Ok(BackgroundWakeOutcome::default());
    };
    let session = engine.config().session_id.clone();
    let mut detached_reason = "";
    if !pool.ensure_session_attached(cx, &session).await? {
        detached_reason = BACKGROUND_DETACHED_SESSION_NOT_REATTACHED;
    } else {
        for task_id in &resumed {
            if pool.get(cx, task_id)?.is_none() {
                detached_reason = BACKGROUND_DETACHED_TASKS_NOT_READOPTED;
                break;
            }
        }
    }
    for task in pool.list(cx, &session)? {
        pool.refresh(cx, task.id()).await?;
    }
    let ids = pool.drain_wakes(cx, &session)?;
    if ids.is_empty() {
        return Ok(BackgroundWakeOutcome {
            task_ids: Vec::new(),
            detached_reason,
        });
    }
    let mut described = Vec::new();
    for task_id in &ids {
        if let Some(item) = pool.get(cx, task_id)? {
            described.push(describe_finished_task(&*item));
        }
    }
    let text = format!("background tasks finished: {}", described.join("; "));
    let mut message = Message::text_message(MessageRole::User, text);
    message.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.into(),
        Value::from(SYNTHETIC_RECOVERY_BACKGROUND_WAKE),
    );
    let mut history = engine.history();
    history.push(std::sync::Arc::new(message));
    engine.set_history(history);
    super::persist_history(engine, cx)?;
    Ok(BackgroundWakeOutcome {
        task_ids: ids,
        detached_reason,
    })
}

/// `async for evt in _background_wake_events(engine): yield evt`
/// (`query.py:1548-1582`): the wake and, once per run, the detach report.
pub async fn background_wake_events(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    let background = maybe_place_background_wakes(engine, cx).await?;
    if !background.task_ids.is_empty() {
        let event = super::turn_event(
            engine,
            EventType::BackgroundWake,
            obj(json!({"task_ids": background.task_ids})),
        );
        super::yield_event(engine, cx, event).await?;
    }
    if background.detached_reason.is_empty() {
        return Ok(());
    }
    let first = engine
        .slots()
        .with(cx, |reported: &mut BackgroundDetachReported| {
            !std::mem::replace(&mut reported.0, true)
        });
    if !first {
        return Ok(());
    }
    let config = engine.config();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.background_pool_detached run={} tenant={} session={} reason={}",
        config.run_id,
        config.tenant_id,
        config.session_id,
        background.detached_reason
    );
    let state = engine.state().as_str();
    let event = super::turn_event(
        engine,
        EventType::StateChanged,
        obj(json!({
            "from": state,
            "to": state,
            "reason": "background_tasks_detached",
            "detached_reason": background.detached_reason,
            "session_id": config.session_id,
        })),
    );
    super::yield_event(engine, cx, event).await
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}
