// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/correctness_bind.py @ 5e0f073.
//!
//! Glue so intent, ledger, hooks, and recovery run inside `query()`.
//!
//! The reference takes the engine as `Any` and reads attributes off it. The
//! few it reads are the methods of [`CorrectnessHost`], which the engine
//! implements; each is a plain read or write of one slot (never a port call),
//! so an implementation reaches the engine's state in a closure like every
//! other state access.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::middleware::{LifecycleContext, LifecycleOutcome, LifecycleVerdict};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::HookEvent;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::hooks::LifecycleRegistry;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::telemetry::{Span, mark_recovery, start_span};
use crate::runtime::turn_policies::await_port;
use crate::runtime::usage_ledger::{UsageEntry, UsageRow, append_usage};

/// What the functions of this module read and write on the engine.
pub trait CorrectnessHost {
    /// `engine.config.rc`.
    fn rc(&self) -> Arc<LoopConstants>;
    /// `engine.config.run_id`.
    fn run_id(&self) -> String;
    /// `str(getattr(engine.config, "session_id", "") or "")`.
    fn session_id(&self) -> String;
    /// `str(getattr(engine.config, "tenant_id", "") or "")`.
    fn tenant_id(&self) -> String;
    /// `engine.usage_rows`.
    fn usage_rows(&self) -> Vec<UsageRow>;
    /// Replace the engine's usage rows.
    fn set_usage_rows(&self, rows: Vec<UsageRow>);
    /// `engine.persist_correctness(engine)`; an engine with no such writer
    /// answers `Ok(())`.
    fn persist_correctness(&self) -> Result<(), PortError>;
    /// `getattr(engine, "lifecycle_hooks", None)`.
    fn lifecycle_hooks(&self) -> Option<Arc<dyn LifecycleRegistry>>;
    /// `engine.spans.append(span)`.
    fn push_span(&self, span: Span);
}

/// `persist_correctness(engine)`: call the engine's writer when it has one.
pub fn persist_correctness(engine: &dyn CorrectnessHost) -> Result<(), PortError> {
    engine.persist_correctness()
}

/// The fields of `commit_usage`'s keyword arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitUsage {
    /// What the usage is for (`llm`, `tool`, ...).
    pub kind: String,
    /// Input tokens used.
    pub input_tokens: i64,
    /// Output tokens used.
    pub output_tokens: i64,
    /// Whether the operation succeeded.
    pub success: bool,
    /// The operation the usage belongs to.
    pub operation_id: Option<String>,
}

/// Append a row to the engine's usage ledger and say so on the stream.
pub fn commit_usage(
    engine: &dyn CorrectnessHost,
    usage: CommitUsage,
) -> Result<Option<TurnEvent>, PortError> {
    let rc = engine.rc();
    if !rc.usage_ledger_enabled {
        return Ok(None);
    }
    let rows = append_usage(
        &engine.usage_rows(),
        UsageEntry {
            kind: usage.kind,
            run_id: engine.run_id(),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            success: usage.success,
            operation_id: usage.operation_id,
        },
        &rc,
    );
    engine.set_usage_rows(rows);
    persist_correctness(engine)?;
    let rows = engine.usage_rows();
    let Some(last) = rows.last() else {
        return Ok(None);
    };
    Ok(Some(TurnEvent::new(
        EventType::UsageCommitted,
        engine.run_id(),
        last.to_dict(),
    )))
}

/// The run's lifecycle registry, or `None` when the seam is not live.
///
/// One place decides whether extensions run at all - the registry has to be
/// there and the run has to have the seam switched on. Every caller asks
/// here, so a coordinate dispatched from the loop and a coordinate dispatched
/// from the tool dispatcher can never disagree about whether the seam exists.
pub fn lifecycle_registry(engine: &dyn CorrectnessHost) -> Option<Arc<dyn LifecycleRegistry>> {
    let registry = engine.lifecycle_hooks()?;
    if !engine.rc().typed_hooks_enabled {
        return None;
    }
    Some(registry)
}

fn allowed_outcome(payload: &Map<String, Value>) -> LifecycleOutcome {
    LifecycleOutcome {
        payload: payload.clone(),
        ..LifecycleOutcome::default()
    }
}

/// Dispatch one lifecycle coordinate and report what came back.
///
/// Returns the outcome plus the `HOOK_FIRED` event to yield, or `None` for
/// the event when nothing was registered - a coordinate nobody listens to
/// should not fill the stream with news of its own silence.
pub async fn fire_lifecycle(
    cx: &CallCx,
    engine: &dyn CorrectnessHost,
    point: HookEvent,
    payload: &Map<String, Value>,
) -> Result<(LifecycleOutcome, Option<TurnEvent>), PortError> {
    let Some(registry) = lifecycle_registry(engine) else {
        return Ok((allowed_outcome(payload), None));
    };
    fire_lifecycle_through(
        cx,
        registry.as_ref(),
        &LifecycleIdentity {
            run_id: engine.run_id(),
            session_id: engine.session_id(),
            tenant_id: engine.tenant_id(),
        },
        point,
        payload,
    )
    .await
}

/// The run's identity a lifecycle context carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LifecycleIdentity {
    /// The run.
    pub run_id: String,
    /// Its session.
    pub session_id: String,
    /// Its tenant.
    pub tenant_id: String,
}

/// `fire_lifecycle` once the registry is known to be live for the run: the
/// same dispatch and the same `HOOK_FIRED` event, for a caller that holds the
/// registry and the run's identity rather than a [`CorrectnessHost`].
pub async fn fire_lifecycle_through(
    cx: &CallCx,
    registry: &dyn LifecycleRegistry,
    identity: &LifecycleIdentity,
    point: HookEvent,
    payload: &Map<String, Value>,
) -> Result<(LifecycleOutcome, Option<TurnEvent>), PortError> {
    if registry.registrations(cx, Some(&point))?.is_empty() {
        return Ok((allowed_outcome(payload), None));
    }
    let outcome = await_port(
        cx,
        registry.dispatch(
            cx,
            LifecycleContext {
                point,
                run_id: identity.run_id.clone(),
                session_id: identity.session_id.clone(),
                tenant_id: identity.tenant_id.clone(),
                payload: payload.clone(),
            },
        ),
    )
    .await?;
    let mut event_payload = Map::new();
    event_payload.insert("hook".to_owned(), Value::from(point.as_str()));
    event_payload.insert("decision".to_owned(), Value::from(outcome.verdict.as_str()));
    if outcome.verdict != LifecycleVerdict::Allow {
        event_payload.insert("reason".to_owned(), Value::from(outcome.reason.clone()));
        event_payload.insert(
            "decided_by".to_owned(),
            Value::from(outcome.decided_by.clone()),
        );
    }
    if !outcome.failures.is_empty() {
        event_payload.insert(
            "failures".to_owned(),
            Value::Array(
                outcome
                    .failures
                    .iter()
                    .map(|item| Value::from(item.error.clone()))
                    .collect(),
            ),
        );
    }
    let event = TurnEvent::new(EventType::HookFired, identity.run_id.clone(), event_payload);
    Ok((outcome, Some(event)))
}

/// The two attributes of an intent `mark_intent_recovery` reads
/// (`getattr(intent, "tool_name", "")`, `getattr(intent, "operation_id", "")`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntentView {
    /// The intent's tool.
    pub tool_name: String,
    /// Its operation.
    pub operation_id: String,
}

/// Stamp a recovery span for `intent` and report it, when spans are on.
pub fn mark_intent_recovery(engine: &dyn CorrectnessHost, intent: &IntentView) -> Vec<TurnEvent> {
    let mut events = Vec::new();
    let mut attributes = Map::new();
    attributes.insert("tool".to_owned(), Value::from(intent.tool_name.clone()));
    let span =
        start_span("tool", &engine.rc(), attributes).expect("\"tool\" is one of the span names");
    if let Some(marked) = mark_recovery(span, &intent.operation_id) {
        events.push(TurnEvent::new(
            EventType::RecoveryMarked,
            engine.run_id(),
            marked.to_dict(),
        ));
        engine.push_span(marked);
    }
    events
}
