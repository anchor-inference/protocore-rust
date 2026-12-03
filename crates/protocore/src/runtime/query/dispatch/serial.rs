// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: one call of the
//! tool round, `_dispatch_tool` (`:11618`), and what it leans on - the calls
//! answered without running (over the cap, held for a group's rules, blocked
//! by the wind-down), the durable intent, the dispatcher, the admission of
//! the fresh result, the history and the circuit breaker.
//!
//! The events go to a [`RoundSink`], which parks the first
//! `tool_call_pending` (`dispatch_parking_holds`) and stops the call there.
//! What the native round does not do yet is [`TurnError::Unbuilt`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::contracts::evidence::{RunTreeOrigin, ToolEvidenceContext};
use crate::contracts::runtime_constants::override_text;
use crate::contracts::interrupt::{
    InterruptKind, PendingInterrupt, find_interrupt_for_call, new_interrupt_id, park_interrupt,
};
use crate::contracts::middleware::LifecycleVerdict;
use crate::contracts::tool_outcome::{ToolInvocationRecord, ToolInvocationState};
use crate::contracts::tool_registry::{
    TOOL_GROUP_RULES_GIVEN_METADATA_KEY, TOOL_GROUP_RULES_MARK_METADATA_KEY,
    TOOLS_LOADED_THIS_STEP_METADATA_KEY,
};
use crate::contracts::tool_roles::{ToolArgumentSlot, ToolRole};
use crate::contracts::tools::{MetaMap, MetaValue, ToolContext};
use crate::contracts::types::{
    ContentBlock, ContractModel, HookEvent, Message, MessageRole,
    SYNTHETIC_RECOVERY_CIRCUIT_BREAKER, SYNTHETIC_RECOVERY_METADATA_KEY,
    TERMINAL_TOOL_METADATA_KEY, TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY, TextBlock,
    ToolCall, ToolResultBlock,
};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::tools::Tool;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::intent::{self, IntentRecord};
use crate::runtime::query::stream::{forget_tool_name, tool_name_for};
use crate::runtime::query::terminal::resolved_terminal_tool_name;
use crate::runtime::query::{persist_snapshot, turn_event, yield_event};
use crate::runtime::query_engine::history::this_run_messages;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::tool_deferral::{SurfaceEngine, hold_call_for_rules, tools_loaded_this_step};
use crate::runtime::tool_dispatch::{
    DISPATCH_STRUCTURED_ERROR_METADATA_KEY, DispatchArgs, DispatchOutcome, ErrorCounter,
    HostDispatchCall, HostDispatchStart, HostToolDispatcher, ToolDispatcher,
};
use crate::runtime::tool_permission::ToolPermissionGate;
use crate::runtime::tool_preconditions::record_satisfaction;
use crate::safety::shell::DefaultShellSafetyPolicy;

use super::{LOGGER, delegation};

/// `_TOOL_CALL_ID_METADATA_KEY` of the run-metadata merge.
pub const TOOL_CALL_ID_METADATA_KEY: &str = "tool_call_id";
/// `_RUNTIME_INTERNAL_METADATA_PREFIX`.
pub const RUNTIME_INTERNAL_METADATA_PREFIX: &str = "protocore.";
/// `block.content[:200]`: what a settled intent keeps of its result.
const INTENT_RESULT_PREVIEW_CHARS: usize = 200;
/// `_FINALIZATION_REASON_MAX_LEN`.
pub const FINALIZATION_REASON_MAX_LEN: usize = 64;
/// `STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY`.
const STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY: &str = "finalization_recommended";
/// `STRUCTURED_ERROR_REASON_KEY`.
const STRUCTURED_ERROR_REASON_KEY: &str = "reason";
/// The breaker's fallback when the constant is out of range.
const DEFAULT_MAX_CONSECUTIVE_TOOL_ERRORS: i64 = 3;

/// The body of `_FINALIZATION_REASON_TOKEN_RE`: anchored at both ends, `\A…\Z`
/// in Python's syntax, `\A…\z` in the crate's.
pub const FINALIZATION_REASON_TOKEN: &str = "[A-Za-z0-9][A-Za-z0-9 _.-]*";

static FINALIZATION_REASON_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"\A{FINALIZATION_REASON_TOKEN}\z")).expect("reason token pattern")
});

/// The per-message ids `_stream_one_assistant_message` keeps on the engine
/// for the round (`_unadmitted_tool_calls`, `_rules_first_tool_call_ids`),
/// the count of calls the message in flight was admitted for
/// (`_message_calls_admitted`, `_message_calls_carried`: both in the run's
/// snapshot) and the per-run state the round's breaker and chunked writes keep
/// (`_circuit_breaker_streak`, `_circuit_breaker_notified_tools`,
/// `_mid_chunked_write_paths`, `_truncation_recovery_prompt_counts`). None
/// is in `_REARM_PRESERVED_ATTRS`: an engine slot.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct RoundState {
    /// Calls of the message that were not admitted - past the per-message
    /// limit or past the run's tool-call budget - mapped to why, answered
    /// without running.
    pub unadmitted_tool_calls: IndexMap<String, String>,
    /// How many calls the message in flight has been admitted for, over
    /// every stream of it.
    pub message_calls_admitted: i64,
    /// Whether the message entered next keeps the count above, instead of
    /// starting one of its own.
    pub message_calls_carried: bool,
    /// The first call of each tool that the tool's rules were attached to, by tool.
    pub rules_first_tool_call_ids: BTreeMap<String, String>,
    /// `{"tool_name", "error_class", "count"}`.
    pub circuit_breaker_streak: Option<Map<String, Value>>,
    /// Tools whose circuit breaker the model was told about.
    pub circuit_breaker_notified_tools: BTreeSet<String>,
    /// Paths a chunked write is part-way through.
    pub mid_chunked_write_paths: BTreeSet<String>,
    /// How often each call was asked to recover from truncation.
    pub truncation_recovery_prompt_counts: BTreeMap<String, i64>,
}

impl RoundState {
    /// The snapshot keys of the breaker (`query_engine.py:3289-3294`).
    pub fn snapshot_fields(&self) -> Vec<(&'static str, Value)> {
        vec![
            (
                "message_calls_admitted",
                Value::from(self.message_calls_admitted),
            ),
            (
                "message_calls_carried",
                Value::Bool(self.message_calls_carried),
            ),
            (
                "circuit_breaker_notified_tools",
                Value::from(
                    self.circuit_breaker_notified_tools
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>(),
                ),
            ),
            (
                "circuit_breaker_streak",
                self.circuit_breaker_streak
                    .clone()
                    .map_or(Value::Null, Value::Object),
            ),
        ]
    }
}

pub(super) fn with_round<R>(engine: &QueryEngine, f: impl FnOnce(&mut RoundState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

/// Where the events of a round go: through the public boundary to the
/// consumer, the first `tool_call_pending` of a call parked before it is
/// announced (`dispatch_parking_holds`, `turn_policies/sibling_walk.py`).
#[non_exhaustive]
pub struct RoundSink<'s> {
    /// The interrupts parked in the round, in order.
    pub parked: Vec<PendingInterrupt>,
    /// The current call was parked: nothing more of it is read.
    held: bool,
    call_id: String,
    /// A policy's sink: the events go there as they are, and the policy's
    /// walk parks what a gate held (`dispatch_parking_holds`).
    forward: Option<&'s mut dyn crate::runtime::turn_policies::EventSink>,
    /// Whether a `tool_call_pending` parks the call (`dispatch_parking_holds`).
    parks: bool,
}

impl<'s> RoundSink<'s> {
    /// An empty sink.
    pub fn new() -> Self {
        Self {
            parked: Vec::new(),
            held: false,
            call_id: String::new(),
            forward: None,
            parks: true,
        }
    }

    /// A sink that hands every event to a policy's `out`.
    pub fn forwarding(out: &'s mut dyn crate::runtime::turn_policies::EventSink) -> Self {
        Self {
            parked: Vec::new(),
            held: false,
            call_id: String::new(),
            forward: Some(out),
            parks: true,
        }
    }

    /// `async for evt in _dispatch_tool(...): yield evt` with no parking
    /// walk around it (the resume entries, `query.py:12708`, `:12862`):
    /// every event goes to the consumer as it is, a `tool_call_pending`
    /// included, and nothing is parked.
    pub fn plain() -> Self {
        Self {
            parked: Vec::new(),
            held: false,
            call_id: String::new(),
            forward: None,
            parks: false,
        }
    }

    pub(super) fn begin(&mut self, call_id: &str) {
        self.held = false;
        self.call_id = call_id.to_owned();
    }

    pub(super) async fn emit(
        &mut self,
        engine: &QueryEngine,
        cx: &CallCx,
        event: TurnEvent,
    ) -> Result<(), TurnError> {
        if self.held {
            return Ok(());
        }
        if let Some(out) = self.forward.as_mut() {
            return out.emit(event).await.map_err(|_| TurnError::Closed);
        }
        if self.parks && event.kind == EventType::ToolCallPending {
            let wait = park_pause_interrupt(engine, &self.call_id, Some(&event), "")?;
            self.parked.push(wait);
            persist_snapshot(engine, cx).await?;
            yield_event(engine, cx, event).await?;
            self.held = true;
            return Ok(());
        }
        yield_event(engine, cx, event).await
    }
}

impl Default for RoundSink<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// `engine.mark_pending_approval(tool_call_id, tool_name=, payload=)`
/// (`query_engine.py:2856`): the wait parked, and the call's intent moved
/// off "dispatched".
pub fn mark_pending_approval(
    engine: &QueryEngine,
    tool_call_id: &str,
    tool_name: &str,
    payload: Map<String, Value>,
) -> Result<PendingInterrupt, TurnError> {
    park_wait(
        engine,
        tool_call_id,
        tool_name,
        payload,
        InterruptKind::Approval,
    )
}

/// `engine.mark_awaiting_answer(tool_call_id, tool_name=, payload=)`
/// (`query_engine.py:2891`): a call that ran far enough to ask and waits
/// for the answer, parked as a question. The call's intent is the caller's
/// to move (`mark_paused_ask_user`).
pub fn mark_awaiting_answer(
    engine: &QueryEngine,
    tool_call_id: &str,
    tool_name: &str,
    payload: Map<String, Value>,
) -> Result<PendingInterrupt, TurnError> {
    park_wait(
        engine,
        tool_call_id,
        tool_name,
        payload,
        InterruptKind::Question,
    )
}

/// `engine.mark_awaiting_answer(tool_call_id, tool_name=, payload=,
/// kind=InterruptKind.external_call)`: a call whose executor went away,
/// parked to be handed over again.
pub fn mark_awaiting_external_call(
    engine: &QueryEngine,
    tool_call_id: &str,
    tool_name: &str,
    payload: Map<String, Value>,
) -> Result<PendingInterrupt, TurnError> {
    park_wait(
        engine,
        tool_call_id,
        tool_name,
        payload,
        InterruptKind::ExternalCall,
    )
}

/// `engine.park_interrupt(PendingInterrupt(...))` (`query_engine.py:2833`)
/// stamped on the engine's clock; an approval also moves the call's intent
/// off "dispatched" (`mark_pending_approval`, `:2856`).
fn park_wait(
    engine: &QueryEngine,
    tool_call_id: &str,
    tool_name: &str,
    payload: Map<String, Value>,
    kind: InterruptKind,
) -> Result<PendingInterrupt, TurnError> {
    // `int(time.time() * 1000)` on the engine's clock.
    let created = (engine.clock().time() * 1000.0) as i64;
    let expires_at_ms = interrupt_expiry_ms(created, engine.rc().pending_interrupt_ttl_seconds)?;
    let name = if tool_name.is_empty() {
        tool_name_for(engine, tool_call_id)
    } else {
        tool_name.to_owned()
    };
    let interrupt = PendingInterrupt {
        interrupt_id: new_interrupt_id(),
        kind,
        tool_call_id: tool_call_id.to_owned(),
        tool_name: name,
        payload,
        created_at_ms: created,
        expires_at_ms,
    };
    engine.with_state_host(|s| {
        s.pending_interrupts = park_interrupt(&s.pending_interrupts, interrupt);
        if kind == InterruptKind::Approval
            && let Some(at) = intent::find_intent(&s.open_intents, tool_call_id)
        {
            intent::mark_pending_approval(&mut s.open_intents[at]);
        }
        find_interrupt_for_call(&s.pending_interrupts, tool_call_id)
            .cloned()
            .ok_or_else(|| {
                TurnError::Internal(format!(
                    "parking the wait on {} left nothing recorded against it",
                    crate::prompts::str_repr(tool_call_id)
                ))
            })
    })
}

/// `_interrupt_expiry_ms(created_at_ms)` (`query_engine.py:2862`): when a
/// wait parked at `created_at_ms` expires, `None` without a time to live.
/// The pin's arithmetic is Python's; an expiry past 64 bits, which a parked
/// interrupt cannot hold, is refused rather than wrapped or clamped.
pub fn interrupt_expiry_ms(created_at_ms: i64, ttl_seconds: i64) -> Result<Option<i64>, TurnError> {
    if ttl_seconds <= 0 {
        return Ok(None);
    }
    ttl_seconds
        .checked_mul(1000)
        .and_then(|ttl_ms| created_at_ms.checked_add(ttl_ms))
        .map(Some)
        .ok_or_else(|| {
            TurnError::unbuilt(
                super::AREA,
                format!(
                    "an interrupt parked at {created_at_ms} ms with pending_interrupt_ttl_seconds={ttl_seconds} \
                     expires past 64 bits, which a parked interrupt cannot hold"
                ),
            )
        })
}

/// `_park_pause_interrupt(engine, tool_call_id, event=, tool_name=)`
/// (`query.py:10994`).
pub fn park_pause_interrupt(
    engine: &QueryEngine,
    tool_call_id: &str,
    event: Option<&TurnEvent>,
    tool_name: &str,
) -> Result<PendingInterrupt, TurnError> {
    let payload = event.map(|e| e.payload.clone()).unwrap_or_default();
    let name = if tool_name.is_empty() {
        payload
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    } else {
        tool_name.to_owned()
    };
    let asks = payload.get("ask_user").is_some_and(truthy)
        || payload.get("kind").and_then(Value::as_str) == Some("ask_user");
    if asks {
        return mark_awaiting_answer(engine, tool_call_id, &name, payload);
    }
    if payload.get("kind").and_then(Value::as_str) == Some("external_call") {
        // Handed to an executor that went away: the host hands it over
        // again when that executor is back, so the interrupt carries what
        // the tool said about where the call went, not the whole envelope.
        let said = match payload.get("external_call_payload") {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        return mark_awaiting_external_call(engine, tool_call_id, &name, said);
    }
    mark_pending_approval(engine, tool_call_id, &name, payload)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Why an admission turned a call away: it came after the per-message
/// limit (`NOT_ADMITTED_PER_MESSAGE`).
pub const NOT_ADMITTED_PER_MESSAGE: &str = "per_message";
/// Why an admission turned a call away: it came after what the run's
/// tool-call budget had left (`NOT_ADMITTED_BUDGET`).
pub const NOT_ADMITTED_BUDGET: &str = "budget";

/// `_calls_not_admitted(engine, calls, *, whole_message)` (`query.py:11794`):
/// the calls of one model message that may not run, each with the reason.
///
/// The first `min(calls left under the per-message limit, calls left in the
/// run's budget)` calls, in the order the model asked, are admitted; every
/// other call is answered as not run. The per-message limit is held across
/// every stream of the one message, so a recovery cannot run what the
/// message could not have run without one. The budget is the persisted
/// ledger, advanced only by dispatched calls. Every entry into dispatch asks
/// this one question.
///
/// Two things are not held to the per-message limit. A message that finds
/// the limit spent (`whole_message`: these are all the calls it made, not
/// the siblings of a cut one) and is either one call or has used exactly the
/// limit is asking again for the call a cut left unrun, which never ran, so
/// its first call is admitted: the count it leaves is past the limit, so a
/// repeated fan-out is owed nothing. And while a wind-down is in force the
/// first call on the terminal surface is admitted whatever the message
/// spent, as it is for the budget; any further call on the surface is
/// counted like any other.
pub fn calls_not_admitted(
    engine: &QueryEngine,
    calls: &[ToolCall],
    whole_message: bool,
) -> IndexMap<String, String> {
    let rc = engine.rc();
    let per_message = rc.max_tool_calls_per_turn;
    let budget_left = super::super::policies::tool_calls_left_in_budget(engine);
    let mut countable: Vec<&ToolCall> = calls.iter().collect();
    if crate::runtime::soft_stop::is_enabled(&rc) && crate::runtime::soft_stop::is_armed(engine) {
        let exempt = crate::runtime::soft_stop::terminal_surface(engine);
        // One call of the surface is the run's way out and runs whatever the
        // message spent; the rest of them are calls like any other, so a
        // surface tool that answers "not yet" cannot be repeated without bound.
        if let Some(first_on_surface) = calls.iter().position(|call| exempt.contains(&call.name)) {
            countable.remove(first_on_surface);
        }
    }
    let mut admitted = i64::try_from(countable.len()).unwrap_or(i64::MAX);
    let mut reason = NOT_ADMITTED_PER_MESSAGE;
    let spent = with_round(engine, |r| r.message_calls_admitted);
    if per_message > 0 {
        let mut left_in_message = per_message.saturating_sub(spent).max(0);
        if left_in_message == 0 && whole_message && (calls.len() == 1 || spent == per_message) {
            // The call the cut left unrun comes first in the re-ask, alone or
            // with what the model asks next. It is owed once: the count it
            // leaves is past the limit, so a repeated fan-out gets nothing.
            left_in_message = 1;
        }
        if left_in_message < admitted {
            admitted = left_in_message;
        }
    }
    if let Some(budget_left) = budget_left {
        if budget_left < admitted {
            admitted = budget_left;
            reason = NOT_ADMITTED_BUDGET;
        }
    }
    with_round(engine, |r| {
        r.message_calls_admitted = r.message_calls_admitted.saturating_add(admitted);
    });
    let admitted = usize::try_from(admitted).unwrap_or(0);
    if admitted >= countable.len() {
        return IndexMap::new();
    }
    let refused: IndexMap<String, String> = countable[admitted..]
        .iter()
        .map(|tc| (tc.id.clone(), reason.to_owned()))
        .collect();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.tool_call_cap.exceeded run={} turn={} calls={} per_message_cap={} \
         budget_left={} refused={} reason={}",
        engine.config().run_id,
        engine.turn_id(),
        calls.len(),
        per_message,
        budget_left.map_or_else(|| "none".to_owned(), |left| left.to_string()),
        refused.len(),
        reason
    );
    refused
}

/// `_carry_message_calls(engine)` (`query.py:11857`): let the next message
/// spend what is left of this one's per-message limit.
///
/// The next message is this one asked for again after a call it cut, so it
/// is the same fan-out and starts from the count this one reached. The one
/// call the cut left unrun was never admitted: [`calls_not_admitted`] lets a
/// re-ask of it alone run, which keeps the whole message to its limit however
/// often the model repeats the fan-out.
pub fn carry_message_calls(engine: &QueryEngine) {
    with_round(engine, |r| r.message_calls_carried = true);
}

/// `_hold_message_calls(engine)` (`query.py:11869`): keep what the message in
/// flight has spent until its resume settles.
///
/// A resume after a cut under the length cap re-streams inside the same
/// message, so nothing resets the count there; a run re-driven from a
/// snapshot taken in between enters at the top of the message, where a count
/// not marked like this would be reset to zero.
pub fn hold_message_calls(engine: &QueryEngine) {
    with_round(engine, |r| r.message_calls_carried = true);
}

/// `_release_message_calls(engine)` (`query.py:11880`): nothing asks for the
/// message again, the next one starts fresh.
///
/// Called where a resume settled, a message closed, a steer came in between,
/// a recovery ran out (the run winds down, or ends), a resumed message parks
/// for a decision, and where a recovery's message ends the run, so that no
/// mark outlives its message.
pub fn release_message_calls(engine: &QueryEngine) {
    with_round(engine, |r| r.message_calls_carried = false);
}

/// `_wind_down_refuses_every_call(engine, calls)` (`query.py:11891`): whether
/// the wind-down in force turns away every one of these calls.
///
/// True once the surface is narrowed to the terminal tool and none of the
/// calls names a tool on it. Such a message can run nothing, so asking the
/// model to carry it on would ask for calls that are refused again.
pub fn wind_down_refuses_every_call(engine: &QueryEngine, calls: &[ToolCall]) -> bool {
    if !crate::runtime::soft_stop::tools_withdrawn(engine) {
        return false;
    }
    let surface = crate::runtime::soft_stop::terminal_surface(engine);
    !calls.iter().any(|call| surface.contains(&call.name))
}

/// `_admit_tool_calls(engine, calls, *, whole_message=False)`
/// (`query.py:11903`): decide which calls of a message run, and hold the
/// decision for dispatch.
///
/// The refused calls are recorded on the engine, where [`dispatch_tool_with`]
/// finds them and answers each with its refusal, in the order the model asked
/// - so the main path and both recovery paths refuse through one door. The
/// caller gets a copy: the engine's record shrinks as the refusals are
/// answered.
pub fn admit_tool_calls(
    engine: &QueryEngine,
    calls: &[ToolCall],
    whole_message: bool,
) -> IndexMap<String, String> {
    let refused = calls_not_admitted(engine, calls, whole_message);
    with_round(engine, |r| r.unadmitted_tool_calls = refused.clone());
    refused
}

pub(super) fn push_history(engine: &QueryEngine, message: Message) {
    engine.with_state_host(|s| s.history.push(message));
}

pub(super) fn tool_message(block: ToolResultBlock) -> Message {
    Message::new(MessageRole::Tool, vec![ContentBlock::ToolResult(block)])
}

pub(super) fn error_result_event(
    engine: &QueryEngine,
    call_id: &str,
    kind: &str,
    message: &str,
) -> TurnEvent {
    let Value::Object(payload) = json!({
        "tool_call_id": call_id,
        "success": false,
        "is_error": true,
        "error": {"kind": kind, "message": message},
        "content_blocks": [{"type": "text", "text": message}],
    }) else {
        unreachable!("a json! object")
    };
    turn_event(engine, EventType::ToolResult, payload)
}

/// `_refuse_call_over_cap(engine, tool_call)` (`query.py:11928`): answer one
/// call that was not admitted with an error, without running it.
///
/// Nothing about the call counts as the tool failing: it is not charged to
/// the circuit breaker or the error streaks, because the tool never ran, and
/// a thousand refused copies of one search would otherwise disable that
/// search for the rest of the run. The snapshot is written once, after the
/// last of them, rather than once per refusal.
pub async fn refuse_call_over_cap(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    let reason = with_round(engine, |r| r.unadmitted_tool_calls.shift_remove(&tool_call.id))
        .unwrap_or_else(|| NOT_ADMITTED_PER_MESSAGE.to_owned());
    let rc = engine.rc();
    let message = if reason == NOT_ADMITTED_BUDGET {
        override_text(&rc, "tool_call_budget_refusal_text")
            .replace(
                "{limit}",
                &super::super::policies::tool_call_soft_cap(engine).to_string(),
            )
            .replace("{tool}", &tool_call.name)
    } else {
        override_text(&rc, "tool_call_per_message_refusal_text")
            .replace("{limit}", &rc.max_tool_calls_per_turn.to_string())
            .replace("{tool}", &tool_call.name)
    };
    crate::runtime::query::terminal::count_refused_tool_call(engine, tool_call);
    sink.emit(
        engine,
        cx,
        error_result_event(engine, &tool_call.id, "tool_call_cap", &message),
    )
    .await?;
    let mut block = ToolResultBlock::new(tool_call.id.clone(), message);
    block.is_error = true;
    push_history(engine, tool_message(block));
    forget_tool_name(engine, &tool_call.id);
    if with_round(engine, |r| r.unadmitted_tool_calls.is_empty()) {
        persist_snapshot(engine, cx).await?;
        crate::runtime::query::terminal::report_refused_tool_calls(engine, cx).await?;
    }
    Ok(())
}

/// `_answer_with_group_rules(engine, tool_call)` (`query.py:11580`).
async fn answer_with_group_rules(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    group: &str,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    with_round(engine, |r| {
        r.rules_first_tool_call_ids.remove(&tool_call.id)
    });
    let (content, events) = hold_call_for_rules(engine, cx, tool_call, group)?;
    for evt in events {
        sink.emit(engine, cx, evt).await?;
    }
    let Value::Object(payload) = json!({
        "tool_call_id": tool_call.id,
        "success": true,
        "is_error": false,
        "content_blocks": [{"type": "text", "text": content}],
    }) else {
        unreachable!("a json! object")
    };
    sink.emit(
        engine,
        cx,
        turn_event(engine, EventType::ToolResult, payload),
    )
    .await?;
    push_history(
        engine,
        tool_message(ToolResultBlock::new(tool_call.id.clone(), content)),
    );
    forget_tool_name(engine, &tool_call.id);
    persist_snapshot(engine, cx).await
}

/// `async for evt in _answer_with_group_rules(engine, tool_call)` as the
/// host calls it (`query.py:11580`): the group is
/// `engine._rules_first_tool_call_ids.pop(tool_call.id)`, a `KeyError` for
/// a call that holds none.
pub async fn answer_with_group_rules_held(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    let Some(group) = with_round(engine, |r| {
        r.rules_first_tool_call_ids.get(&tool_call.id).cloned()
    }) else {
        return Err(PortError::exception(
            [
                "builtins.KeyError",
                "builtins.LookupError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            tool_call.id.clone(),
        )
        .into());
    };
    sink.begin(&tool_call.id);
    answer_with_group_rules(engine, cx, tool_call, &group, sink).await
}

/// `_terminal_only_error_message(engine, tool_name)`.
pub(super) fn terminal_only_error_message(engine: &QueryEngine, tool_name: &str) -> String {
    let terminal = resolved_terminal_tool_name(engine)
        .unwrap_or_else(|| "the configured terminal tool".to_owned());
    format!(
        "tool '{tool_name}' execution blocked: [terminal-only mode: deadline reached — call {terminal} \
         now with your best-evidence answer]"
    )
}

/// `_history_tool_result_is_terminal(engine, tool_call_id)` (`:10479`).
pub fn history_tool_result_is_terminal(engine: &QueryEngine, tool_call_id: &str) -> bool {
    let history = engine.history();
    for at in (0..history.len()).rev() {
        let Some(message) = history.get(at) else {
            continue;
        };
        for block in message.content_blocks.iter().rev() {
            let ContentBlock::ToolResult(result) = block else {
                continue;
            };
            if result.tool_call_id != tool_call_id {
                continue;
            }
            if result.is_error
                || result.metadata.get(TERMINAL_TOOL_METADATA_KEY) != Some(&Value::Bool(true))
            {
                return false;
            }
            let config = engine.config();
            let Some(expected) = config.expected_terminal_tool.as_deref() else {
                return true;
            };
            return crate::runtime::result_eviction::tool_name_for_result(
                history.iter(),
                tool_call_id,
            ) == Some(expected);
        }
    }
    false
}

/// `_tool_is_delegation(engine, tool_call)` (`query.py:6581`).
pub fn tool_is_delegation(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<bool, TurnError> {
    let Some(tool) = cx.ports().tools.get(cx, &tool_call.name)? else {
        return Ok(false);
    };
    Ok(tool.as_delegation(cx)?.is_some()
        || engine
            .config()
            .tool_roles
            .has_role(Some(&tool_call.name), ToolRole::DelegatesWork))
}

/// `_pin_keep_flag(engine, tool_call)` (`query.py:1653`): a call that asks
/// to keep its result pins it.
pub fn pin_keep_flag(engine: &QueryEngine, tool_call: &ToolCall) {
    if tool_call.arguments.get("keep") == Some(&Value::Bool(true)) {
        engine.pin_tool_result(&tool_call.id);
    }
}

/// `_safe_finalization_reason_suffix(reason)` (`query.py:7363`).
pub fn safe_finalization_reason_suffix(reason: Option<&Value>) -> String {
    let Some(Value::String(reason)) = reason else {
        return String::new();
    };
    if reason.is_empty()
        || reason.chars().count() > FINALIZATION_REASON_MAX_LEN
        || !FINALIZATION_REASON_TOKEN_RE.is_match(reason)
    {
        return String::new();
    }
    format!(" (reason: {reason})")
}

/// `_tool_result_content_with_finalization_hint(outcome)` (`query.py:7383`).
pub fn tool_result_content_with_finalization_hint(outcome: &DispatchOutcome) -> String {
    let content = &outcome.content;
    let Some(Value::Object(structured)) = outcome
        .metadata
        .as_ref()
        .and_then(|m| m.get(DISPATCH_STRUCTURED_ERROR_METADATA_KEY))
    else {
        return content.clone();
    };
    if structured.get(STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY) != Some(&Value::Bool(true)) {
        return content.clone();
    }
    let hint = format!(
        "[finalization-recommended] This tool gave up: a budget it depends on is exhausted{}. Do \
         NOT keep retrying the same call — finalize your answer now on the best evidence already \
         gathered.",
        safe_finalization_reason_suffix(structured.get(STRUCTURED_ERROR_REASON_KEY))
    );
    if content.is_empty() {
        hint
    } else {
        format!("{content}\n\n{hint}")
    }
}

/// `_result_block_from_outcome(tool_call_id, outcome)` (`query.py:7434`).
pub fn result_block_from_outcome(tool_call_id: &str, outcome: &DispatchOutcome) -> ToolResultBlock {
    let mut block = ToolResultBlock::new(
        tool_call_id.to_owned(),
        tool_result_content_with_finalization_hint(outcome),
    );
    block.is_error = outcome.is_error;
    block.metadata = outcome.metadata.clone().unwrap_or_default();
    block.canonical_content = if outcome.canonical_ref.is_none() {
        outcome.canonical_content.clone()
    } else {
        None
    };
    block.canonical_ref = outcome.canonical_ref.clone();
    block.path = outcome.path.clone();
    block.images = outcome.images.clone();
    block
}

/// `_rewrite_deferred_tool_result_events(events, outcome)` (`:10515`).
pub fn rewrite_tool_result_events(
    events: Vec<TurnEvent>,
    outcome: &DispatchOutcome,
) -> Vec<TurnEvent> {
    events
        .into_iter()
        .map(|mut evt| {
            if evt.kind != EventType::ToolResult
                || evt.payload.get("tool_call_id").and_then(Value::as_str)
                    != Some(outcome.tool_call.id.as_str())
            {
                return evt;
            }
            let payload = &mut evt.payload;
            payload.insert("success".into(), Value::Bool(outcome.success));
            if let Some(Value::Array(blocks)) = payload.get_mut("content_blocks") {
                for block in blocks.iter_mut() {
                    if let Value::Object(b) = block
                        && b.get("type").and_then(Value::as_str) == Some("text")
                    {
                        b.insert("text".into(), Value::from(outcome.content.clone()));
                    }
                }
            }
            if !outcome.success {
                let mut error = match payload.get("error") {
                    Some(Value::Object(e)) => e.clone(),
                    _ => Map::new(),
                };
                if let Some(kind) = outcome.error_kind {
                    error.insert("kind".into(), Value::from(kind.as_str()));
                }
                error.insert("message".into(), Value::from(outcome.content.clone()));
                payload.insert("error".into(), Value::Object(error));
            } else {
                payload.shift_remove("error");
            }
            match outcome.metadata.as_ref().filter(|m| !m.is_empty()) {
                Some(m) => {
                    payload.insert("metadata".into(), Value::Object(m.clone()));
                }
                None => {
                    payload.shift_remove("metadata");
                }
            }
            evt
        })
        .collect()
}

/// `_rehydrate_satisfied_from_history(engine)` (`query.py:10775`).
pub(super) fn rehydrate_satisfied_from_history(engine: &QueryEngine) {
    let state = engine.run_state();
    if state.with(|d| !d.satisfied_preconditions.is_empty()) {
        return;
    }
    let history = engine.history();
    let mut pending: std::collections::HashMap<String, (String, Map<String, Value>)> =
        std::collections::HashMap::new();
    let mut rebuilt: HashSet<String> = HashSet::new();
    for message in this_run_messages(&history) {
        for block in &message.content_blocks {
            match block {
                ContentBlock::ToolUse(u) => {
                    let arguments = match serde_json::from_str::<Value>(&u.arguments_json) {
                        Ok(Value::Object(m)) => m,
                        _ => Map::new(),
                    };
                    pending.insert(u.tool_call_id.clone(), (u.name.clone(), arguments));
                }
                ContentBlock::ToolResult(r) if !r.is_error => {
                    if let Some((name, arguments)) = pending.remove(&r.tool_call_id) {
                        record_satisfaction(&name, &arguments, &mut rebuilt, None);
                    }
                }
                _ => {}
            }
        }
    }
    if !rebuilt.is_empty() {
        state.with(|d| d.satisfied_preconditions = rebuilt.into_iter().collect());
    }
}

/// `_is_runtime_internal_metadata_key(key)` (`query.py:10707`): a key
/// operator-supplied run metadata may not set on `ToolContext.metadata` - the
/// call's id and every `protocore.*` control key.
pub fn is_runtime_internal_metadata_key(key: &str) -> bool {
    key == TOOL_CALL_ID_METADATA_KEY || key.starts_with(RUNTIME_INTERNAL_METADATA_PREFIX)
}

/// `_build_replay_metadata(engine, tool_name)` (`query.py:10732`): the
/// `ToolContext.metadata` a replayed call's context carries - the
/// satisfaction set rehydrated first, then the run's envelope without the
/// runtime-internal names, and the advertised tools.
pub fn replay_metadata(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_name: &str,
) -> Result<MetaMap, TurnError> {
    rehydrate_satisfied_from_history(engine);
    let tool = cx.ports().tools.get(cx, tool_name)?;
    tool_metadata(engine, cx, tool.as_ref(), tool_name)
}

/// `_merge_run_metadata_into(metadata, engine.run_state)` and
/// `_stamp_advertised_tools(metadata, engine, tool_name)`.
pub(super) fn tool_metadata(
    engine: &QueryEngine,
    cx: &CallCx,
    tool: Option<&std::sync::Arc<dyn Tool>>,
    tool_name: &str,
) -> Result<MetaMap, TurnError> {
    let mut metadata = MetaMap::new();
    let run_metadata = engine.run_state().with(|d| d.run_metadata.clone());
    for (key, value) in run_metadata {
        if is_runtime_internal_metadata_key(&key) {
            continue;
        }
        metadata.insert(key, value);
    }
    let stamp = advertised_stamp(engine, cx, tool, tool_name)?;
    if let Some((advertised, loaded)) = stamp.advertised {
        metadata.insert(
            crate::runtime::tool_dispatch::ADVERTISED_TOOLS_METADATA_KEY.into(),
            MetaValue::Json(Value::from(advertised.into_iter().collect::<Vec<_>>())),
        );
        metadata.insert(
            TOOLS_LOADED_THIS_STEP_METADATA_KEY.into(),
            MetaValue::Json(Value::from(loaded.into_iter().collect::<Vec<_>>())),
        );
    }
    metadata.insert(
        TOOL_GROUP_RULES_GIVEN_METADATA_KEY.into(),
        MetaValue::Json(Value::from(
            stamp.rules_given.into_iter().collect::<Vec<_>>(),
        )),
    );
    if let Some(mark) = stamp.rules_mark {
        metadata.insert(
            TOOL_GROUP_RULES_MARK_METADATA_KEY.into(),
            MetaValue::Json(Value::from(mark)),
        );
    }
    Ok(metadata)
}

/// What `_stamp_advertised_tools(metadata, engine, tool_name)`
/// (`query.py:10750`) stamps on a tool's metadata.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct AdvertisedStamp {
    /// The names the request advertised and the tools loaded since, once a
    /// surface has been advertised.
    pub advertised: Option<(
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
    )>,
    /// The groups whose rules were given, stamped always.
    pub rules_given: std::collections::BTreeSet<String>,
    /// The rules mark, for a tool that discovers tools.
    pub rules_mark: Option<String>,
}

/// [`AdvertisedStamp`] of `tool_name` (`tool`, when the registry has it).
pub fn advertised_stamp(
    engine: &QueryEngine,
    cx: &CallCx,
    tool: Option<&std::sync::Arc<dyn Tool>>,
    tool_name: &str,
) -> Result<AdvertisedStamp, TurnError> {
    let (advertised, rules_given, mark) = engine.with_deferral(|state, slots| {
        (
            slots.advertised_tool_names.clone(),
            state.tool_group_rules_given.clone(),
            state.tool_rules_mark.clone(),
        )
    });
    let advertised = match advertised {
        Some(names) => Some((names, tools_loaded_this_step(engine, cx)?)),
        None => None,
    };
    let mut rules_mark = None;
    if let Some(tool) = tool {
        let discovers = engine
            .config()
            .tool_roles
            .has_role(Some(tool_name), ToolRole::DiscoversTools)
            || tool.discovers_tools(cx)?;
        if discovers {
            rules_mark = Some(mark);
        }
    }
    Ok(AdvertisedStamp {
        advertised,
        rules_given,
        rules_mark,
    })
}

/// `IntentPauseMismatch(ValueError)` raised as itself.
fn pause_mismatch(e: intent::IntentPauseMismatch) -> TurnError {
    TurnError::Port(PortError::exception(
        [
            "protocore.runtime.intent.IntentPauseMismatch",
            "builtins.ValueError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        e.0,
    ))
}

/// `_assert_pause_envelope_matches_intent(intent, buffered)`
/// (`query.py:11145`): every `tool_call_pending` the dispatch buffered that
/// names a call must describe the recorded intent, or the run stops.
pub fn assert_pause_envelope_matches_intent(
    record: &intent::IntentRecord,
    buffered: &[TurnEvent],
) -> Result<(), TurnError> {
    for event in buffered {
        if event.kind != EventType::ToolCallPending {
            continue;
        }
        let Some(call_id) = event.payload.get("tool_call_id").and_then(Value::as_str) else {
            continue;
        };
        // `str(payload.get("tool_name", intent.tool_name))`.
        let tool_name = match event.payload.get("tool_name") {
            None => record.tool_name.clone(),
            Some(Value::String(name)) => name.clone(),
            Some(other) => crate::runtime::live_control::py_str(other),
        };
        // `payload.get("tool_input")`: `None` when absent or null.
        let arguments = event.payload.get("tool_input").filter(|v| !v.is_null());
        let fingerprint = arguments.map(|arguments| {
            let tool_name = tool_name.clone();
            move || intent::fingerprint_arguments(&tool_name, arguments)
        });
        intent::assert_pause_matches(
            record,
            call_id,
            &tool_name,
            fingerprint.as_ref().map(|f| f as &dyn Fn() -> String),
            &|s: &str| crate::prompts::str_repr(s),
        )
        .map_err(pause_mismatch)?;
    }
    Ok(())
}

/// The dispatcher `_ensure_tool_dispatcher(engine)` builds (`:13564`).
///
/// With a host's dispatcher on the engine (`Ports::tool_dispatcher`) the
/// dispatches go through that object ([`host_dispatch`]); the native one
/// made here then answers only the consecutive-error cap, with the host
/// object's roles and classifier, as `self._apply_consecutive_error_cap`
/// reads them.
pub(super) fn tool_dispatcher(engine: &QueryEngine, cx: &CallCx) -> ToolDispatcher {
    let config = engine.config();
    let ports = cx.ports();
    let host = ports.tool_dispatcher.clone();
    let roles = match &host {
        Some(host) => host.roles(),
        None => std::sync::Arc::new(config.tool_roles.clone()),
    };
    let classifier = match &host {
        Some(host) => host.classifier(),
        None => config.resilience_classifier.clone(),
    };
    ToolDispatcher {
        registry: ports.tools.clone(),
        gate: std::sync::Arc::new(ToolPermissionGate::for_ports(
            &ports,
            roles.clone(),
            DefaultShellSafetyPolicy::new(),
        )),
        hooks: Some(ports.hooks.clone()),
        tool_error_counter: ErrorCounter::OfRunState,
        roles,
        classifier,
        blob_store: Some(ports.blobs.clone()),
        lifecycle: ports
            .lifecycle_hooks
            .clone()
            .filter(|_| config.rc.typed_hooks_enabled),
        rc: config.rc.clone(),
        timer: engine.timer(),
    }
}

/// `_lifecycle_registry(engine)` (`correctness_bind.py:55`): whether the
/// engine's registry is there and the run has the seam switched on.
pub(super) fn lifecycle_is_live(engine: &QueryEngine, cx: &CallCx) -> bool {
    cx.ports().lifecycle_hooks.is_some() && engine.config().rc.typed_hooks_enabled
}

/// `async for item in dispatcher.dispatch(...)` over the host's
/// `ToolDispatcher` (`_ensure_tool_dispatcher` found one): the events it
/// yielded and the outcome that stopped the loop. What the host's code
/// wrote into the run's state object is read back into the crate's state
/// on every way out.
pub(super) async fn host_dispatch(
    engine: &QueryEngine,
    cx: &CallCx,
    host: &std::sync::Arc<dyn HostToolDispatcher>,
    call: HostDispatchCall,
) -> Result<(Vec<TurnEvent>, DispatchOutcome), TurnError> {
    let dispatched = host.dispatch(cx, call).await;
    engine.run_state().pull_from_host(cx)?;
    let dispatched = dispatched?;
    match dispatched.outcome {
        Some(outcome) => Ok((dispatched.events, outcome)),
        None => Err(TurnError::unbuilt(
            super::AREA,
            "a host ToolDispatcher.dispatch that ends without a DispatchOutcome",
        )),
    }
}

/// `_invocation_record(engine, tool_call, intent, outcome=)` (`:11282`).
pub fn invocation_record(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    intent: &IntentRecord,
    outcome: Option<&DispatchOutcome>,
) -> ToolInvocationRecord {
    let config = engine.config();
    ToolInvocationRecord {
        invocation_id: intent.operation_id.clone(),
        tenant_id: config.tenant_id.clone(),
        run_id: config.run_id.clone(),
        tool_call_id: tool_call.id.clone(),
        tool_name: tool_call.name.clone(),
        arguments_digest: intent::fingerprint_arguments(
            &tool_call.name,
            &Value::Object(tool_call.arguments.clone()),
        ),
        step: engine.turn_count(),
        repeat_safe: intent.repeat_is_safe(),
        state: if outcome.is_some() {
            ToolInvocationState::Finished
        } else {
            ToolInvocationState::Started
        },
        outcome: outcome.and_then(|o| {
            match result_block_from_outcome(&tool_call.id, o).to_json() {
                Value::Object(m) => Some(m),
                _ => None,
            }
        }),
    }
}

/// `_record_outcome_finished(engine, tool_call, intent, outcome)` (`:11330`).
pub async fn record_outcome_finished(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    intent: &IntentRecord,
    outcome: &DispatchOutcome,
) -> Result<(), TurnError> {
    let Some(store) = cx.ports().tool_outcome_store.clone() else {
        return Ok(());
    };
    if outcome.approval_required || outcome.ask_user_required || outcome.external_call_required {
        return Ok(());
    }
    store
        .record_finished(
            cx,
            invocation_record(engine, tool_call, intent, Some(outcome)),
        )
        .await?;
    Ok(())
}

/// The step of `_durable_dispatch_start(engine, intent)` (`:11174`) as the
/// host awaits it with `intent`, which the host marked dispatched itself:
/// the engine's own record of the operation is marked as well, the call is
/// put on record as started (`_record_outcome_started`, `:11313`) and the
/// snapshot written.
pub async fn durable_dispatch_start_with(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    intent: &IntentRecord,
) -> Result<(), TurnError> {
    engine.with_state_host(|s| {
        if let Some(at) = s
            .open_intents
            .iter()
            .position(|i| i.operation_id == intent.operation_id)
        {
            intent::mark_dispatched(&mut s.open_intents[at]);
        }
    });
    if let Some(store) = cx.ports().tool_outcome_store.clone()
        && !intent.repeat_is_safe()
    {
        store
            .record_started(cx, invocation_record(engine, tool_call, intent, None))
            .await?;
    }
    persist_snapshot(engine, cx).await
}

/// `_durable_dispatch_start(engine, intent)` (`:11174`): the intent made
/// durable before the tool runs, for a tool whose repeat is not harmless.
async fn durable_dispatch_start(
    engine: QueryEngine,
    cx: &CallCx,
    tool_call: ToolCall,
    operation_id: String,
) -> Result<(), TurnError> {
    let record = engine.with_state_host(|s| {
        let at = s
            .open_intents
            .iter()
            .position(|i| i.operation_id == operation_id)?;
        intent::mark_dispatched(&mut s.open_intents[at]);
        Some(s.open_intents[at].clone())
    });
    if let Some(record) = record {
        record_outcome_started(&engine, cx, &tool_call, &record).await?;
    }
    persist_snapshot(&engine, cx).await
}

/// `_record_outcome_started(engine, tool_call, intent)` (`query.py:11313`):
/// a call whose repeat is not harmless on record as handed to its tool,
/// when a store is wired.
pub async fn record_outcome_started(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    intent: &IntentRecord,
) -> Result<(), TurnError> {
    let Some(store) = cx.ports().tool_outcome_store.clone() else {
        return Ok(());
    };
    if intent.repeat_is_safe() {
        return Ok(());
    }
    store
        .record_started(cx, invocation_record(engine, tool_call, intent, None))
        .await?;
    Ok(())
}

/// `_admit_fresh_result(engine, outcome)` (`query.py:7014`).
pub(super) async fn admit_fresh_result(
    engine: &QueryEngine,
    cx: &CallCx,
    outcome: DispatchOutcome,
) -> Result<DispatchOutcome, TurnError> {
    Ok(admit_fresh_result_changed(engine, cx, &outcome)
        .await?
        .unwrap_or(outcome))
}

/// `_admit_fresh_result(engine, outcome)` (`query.py:7014`): `None` when
/// neither the cut nor the fence changed the outcome, which the reference
/// then returns as the object it was given.
pub async fn admit_fresh_result_changed(
    engine: &QueryEngine,
    cx: &CallCx,
    outcome: &DispatchOutcome,
) -> Result<Option<DispatchOutcome>, TurnError> {
    use crate::runtime::untrusted_output::{fence_overhead_text, fence_untrusted_result};
    let config = engine.config();
    let render =
        |name: &str, context: &Map<String, Value>| engine.prompt_text(cx, name, context.clone());
    let untrusted = outcome
        .metadata
        .as_ref()
        .and_then(|m| m.get(crate::contracts::tools::TOOL_OUTPUT_UNTRUSTED_METADATA_KEY))
        == Some(&Value::Bool(true));
    let reserve = if untrusted {
        crate::runtime::token_counting::estimate_tokens(
            &fence_overhead_text(&outcome.tool_call.name, Some(&render))?,
            &config.rc,
        )
    } else {
        0
    };
    let blobs = cx.ports().blobs.clone();
    let capped = crate::runtime::tool_result_entry_cap::cap_fresh_result(
        cx,
        outcome,
        &config.rc,
        blobs.as_ref(),
        &config.tenant_id,
        reserve,
    )
    .await?;
    let fenced = fence_untrusted_result(capped.as_ref().unwrap_or(outcome), Some(&render))?;
    Ok(fenced.or(capped))
}

/// `_record_chunk_write_success(engine, tool_call)` (`query.py:10013`).
pub fn record_chunk_write_success(engine: &QueryEngine, tool_call: &ToolCall) {
    let config = engine.config();
    let chunkable =
        crate::contracts::tool_chunking::chunkable_content_mutation_names(&config.tool_roles);
    if !chunkable.contains(&tool_call.name) || !tool_call.arguments.contains_key("content") {
        return;
    }
    let Some(path) = crate::runtime::pending_reads::map_string_argument(
        &tool_call.arguments,
        ToolArgumentSlot::Path,
        &config.tool_roles,
    ) else {
        return;
    };
    let path = path.to_owned();
    with_round(engine, |r| {
        r.truncation_recovery_prompt_counts.remove(&path);
        r.mid_chunked_write_paths.insert(path);
    });
}

/// `_circuit_breaker_track_and_maybe_trip(engine, tool_call, outcome)`
/// (`query.py:10885`): the corrective text when the tool is disabled now.
pub fn circuit_breaker_track_and_maybe_trip(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    outcome: &DispatchOutcome,
) -> Option<String> {
    let tool_name = &tool_call.name;
    if !outcome.is_error {
        with_round(engine, |r| r.circuit_breaker_streak = None);
        return None;
    }
    let cap_eligible = match outcome
        .metadata
        .as_ref()
        .and_then(|m| m.get(TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY))
    {
        Some(Value::Bool(b)) => *b,
        _ => true,
    };
    if !cap_eligible {
        return None;
    }
    if engine.with_state_host(|s| s.circuit_broken_tools.contains(tool_name)) {
        return None;
    }
    let error_class = outcome
        .error_kind
        .map_or("error", |k| k.as_str())
        .to_owned();
    let count = with_round(engine, |r| {
        let (last_tool, last_class, prior) = match &r.circuit_breaker_streak {
            Some(state) => (
                state
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                state
                    .get("error_class")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                state
                    .get("count")
                    .and_then(Value::as_i64)
                    .filter(|c| *c >= 0)
                    .unwrap_or(0),
            ),
            None => (None, None, 0),
        };
        let count = if last_tool.as_deref() == Some(tool_name.as_str())
            && last_class.as_deref() == Some(error_class.as_str())
        {
            prior + 1
        } else {
            1
        };
        let mut streak = Map::new();
        streak.insert("tool_name".into(), Value::from(tool_name.clone()));
        streak.insert("error_class".into(), Value::from(error_class.clone()));
        streak.insert("count".into(), Value::from(count));
        r.circuit_breaker_streak = Some(streak);
        count
    });
    let raw = engine.rc().max_consecutive_tool_errors;
    let cap = if raw >= 2 {
        raw
    } else {
        DEFAULT_MAX_CONSECUTIVE_TOOL_ERRORS
    };
    if count < cap {
        return None;
    }
    engine.with_state_host(|s| s.circuit_broken_tools.insert(tool_name.clone()));
    // The refusal the model reads later quotes this number, so it is recorded
    // here, from the value that decided the trip, rather than read again from
    // constants that may have changed by then.
    engine.with_state_host(|s| s.circuit_breaker_trip_caps.insert(tool_name.clone(), cap));
    let config = engine.config();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.circuit_breaker.tripped run={} tenant={} tool={} error_class={} count={} cap={}",
        config.run_id,
        config.tenant_id,
        tool_name,
        error_class,
        count,
        cap
    );
    let first = with_round(engine, |r| {
        r.circuit_breaker_notified_tools.insert(tool_name.clone())
    });
    first.then(|| circuit_breaker_corrective_text(tool_name))
}

/// `_circuit_breaker_corrective_text(tool_name)` (`query.py:10864`): the
/// bilingual convergence turn for a tool the breaker disabled.
pub fn circuit_breaker_corrective_text(tool_name: &str) -> String {
    format!(
        "The '{tool_name}' tool repeatedly failed with the same error and has been disabled for \
         the rest of this run — do NOT call it again. Answer the user's request now using what \
         you already know from this conversation; if you cannot, say so plainly and finish. | \
         Инструмент '{tool_name}' многократно завершался одной и той же ошибкой и отключён до \
         конца этого запуска — больше не вызывайте его. Ответьте на запрос пользователя сейчас, \
         используя то, что уже известно из этого диалога; если это невозможно, прямо сообщите \
         об этом и завершите работу."
    )
}

/// `_dispatch_tool(engine, tool_call)` (`query.py:11618`) for a call the
/// model made (no synthetic recovery, no preapproval, no kept tail).
pub async fn dispatch_tool(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    dispatch_tool_with(engine, cx, tool_call, sink, DispatchToolOptions::default()).await
}

/// `_dispatch_tool(engine, tool_call, preapproved=True)`: a call whose
/// approval is already given (a resumed approval, a web-mode downgrade);
/// the gate treats approval as satisfied for this call id.
pub async fn dispatch_tool_preapproved(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    dispatch_tool_with(
        engine,
        cx,
        tool_call,
        sink,
        DispatchToolOptions {
            preapproved: true,
            ..DispatchToolOptions::default()
        },
    )
    .await
}

/// The keyword arguments of `_dispatch_tool(engine, tool_call, *,
/// preapproved=False, synthetic_recovery=False,
/// synthetic_recovery_kind=SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL,
/// keep_truncated_tail=False)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DispatchToolOptions {
    /// `preapproved`: the gate treats approval as already given for this
    /// call id.
    pub preapproved: bool,
    /// `synthetic_recovery_kind` when `synthetic_recovery` is set: the
    /// call's context carries it under `SYNTHETIC_RECOVERY_METADATA_KEY`.
    pub synthetic_recovery: Option<String>,
    /// `keep_truncated_tail`: the longfile driver keeps the truncated-tail
    /// flag across this call's result.
    pub keep_truncated_tail: bool,
}

/// `_dispatch_tool(engine, tool_call, **options)`.
pub async fn dispatch_tool_with(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    sink: &mut RoundSink<'_>,
    options: DispatchToolOptions,
) -> Result<(), TurnError> {
    // The run state is read here and written by the dispatch: the host's
    // object of it is read in first and written back after.
    let state = engine.run_state();
    state.pull_from_host(cx)?;
    let result = dispatch_tool_in_step(engine, cx, tool_call, sink, &options).await;
    let pushed = state.push_to_host(cx);
    result?;
    pushed?;
    Ok(())
}

async fn dispatch_tool_in_step(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    sink: &mut RoundSink<'_>,
    options: &DispatchToolOptions,
) -> Result<(), TurnError> {
    sink.begin(&tool_call.id);
    if with_round(engine, |r| r.unadmitted_tool_calls.contains_key(&tool_call.id)) {
        return refuse_call_over_cap(engine, cx, tool_call, sink).await;
    }
    if let Some(group) = with_round(engine, |r| {
        r.rules_first_tool_call_ids.get(&tool_call.id).cloned()
    }) {
        return answer_with_group_rules(engine, cx, tool_call, &group, sink).await;
    }
    pin_keep_flag(engine, tool_call);
    if crate::runtime::query::terminal::terminal_only_blocks(engine, tool_call) {
        let message = terminal_only_error_message(engine, &tool_call.name);
        crate::runtime::query::terminal::count_refused_tool_call(engine, tool_call);
        sink.emit(
            engine,
            cx,
            error_result_event(engine, &tool_call.id, "terminal_only", &message),
        )
        .await?;
        let mut block = ToolResultBlock::new(tool_call.id.clone(), message);
        block.is_error = true;
        push_history(engine, tool_message(block));
        forget_tool_name(engine, &tool_call.id);
        persist_snapshot(engine, cx).await?;
        crate::runtime::query::terminal::report_refused_tool_calls(engine, cx).await?;
        return Ok(());
    }
    // The cumulative total-work guard, the serial twin of the deferred
    // path's: a delegation the tree cannot afford is refused before anything
    // is spent on it.
    if let Some((message, reason)) = delegation::run_work_delegation_refusal(engine, cx, tool_call)?
    {
        return refuse_delegation(engine, cx, tool_call, &message, &reason, None, sink).await;
    }
    // The prose gate, the candidate re-veto of a repair turn and the
    // pre-dispatch verify of a terminal call (`query.py:11751-12035`).
    if let Some(veto) = crate::runtime::query::terminal::terminal_call_gate(engine, cx, tool_call)?
    {
        sink.emit(
            engine,
            cx,
            error_result_event(engine, &tool_call.id, veto.error_kind, &veto.veto_error),
        )
        .await?;
        let mut block = ToolResultBlock::new(tool_call.id.clone(), veto.veto_error.clone());
        block.is_error = true;
        push_history(engine, tool_message(block));
        let mut turn = Message::new(
            MessageRole::User,
            vec![ContentBlock::Text(crate::contracts::types::TextBlock::new(
                veto.turn.clone(),
            ))],
        );
        turn.metadata.insert(
            crate::contracts::types::SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
            Value::from(veto.recovery),
        );
        push_history(engine, turn);
        forget_tool_name(engine, &tool_call.id);
        persist_snapshot(engine, cx).await?;
        crate::runtime::query::terminal::log_terminal_veto(engine, tool_call, &veto);
        return Ok(());
    }
    let config = engine.config();
    let rc = config.rc.clone();

    let dispatcher = tool_dispatcher(engine, cx);
    rehydrate_satisfied_from_history(engine);
    let tool = cx.ports().tools.get(cx, &tool_call.name)?;
    let mut metadata = tool_metadata(engine, cx, tool.as_ref(), &tool_call.name)?;
    // Set last, so a forged run metadata value cannot shadow it.
    if let Some(kind) = &options.synthetic_recovery {
        metadata.insert(
            crate::contracts::types::SYNTHETIC_RECOVERY_METADATA_KEY.into(),
            MetaValue::Json(Value::String(kind.clone())),
        );
    }
    let ctx = ToolContext {
        tenant_id: config.tenant_id.clone(),
        run_id: config.run_id.clone(),
        session_id: config.session_id.clone(),
        work_scope: config.work_session_id.clone(),
        evidence: Some(ToolEvidenceContext {
            origin: Some(RunTreeOrigin {
                run_id: config.run_id.clone(),
                root_run_id: config.root_run_id.clone(),
                depth: config.run_depth,
                parent_run_id: config.parent_run_id.clone(),
                subagent_id: config.subagent_id.clone(),
            }),
            producer_binding: None,
            admission_deferred: false,
        }),
        run_state: Some((*engine.run_state()).clone()),
        metadata,
    };

    // The slot of this run's tree permit is given back around a join on a
    // child it waits for (a foreground delegation), and taken again after.
    let tree_permit = if tool_is_delegation(engine, cx, tool_call)?
        && !delegation::delegation_is_background(cx, tool_call)?
    {
        delegation::resolve_subagent_tree_permit(engine)?
    } else {
        None
    };
    if let Some(permit) = &tree_permit {
        permit.release_while_waiting();
    }

    // The durable intent.
    let found = engine.with_state_host(|s| {
        intent::find_intent(&s.open_intents, &tool_call.id).map(|at| s.open_intents[at].clone())
    });
    let intent_record = match found {
        Some(existing) if existing.state == intent::SETTLED => {
            let content = existing
                .result
                .clone()
                .unwrap_or_else(|| intent::unknown_outcome_text(&existing, &rc).to_owned());
            let Value::Object(payload) = json!({
                "tool_call_id": tool_call.id,
                "content": content,
                "is_error": false,
            }) else {
                unreachable!("a json! object")
            };
            return sink
                .emit(
                    engine,
                    cx,
                    turn_event(engine, EventType::ToolResult, payload),
                )
                .await;
        }
        Some(existing) => {
            let fingerprint = || {
                intent::fingerprint_arguments(
                    &tool_call.name,
                    &Value::Object(tool_call.arguments.clone()),
                )
            };
            intent::assert_pause_matches(
                &existing,
                &tool_call.id,
                &tool_call.name,
                Some(&fingerprint),
                &|s: &str| crate::prompts::str_repr(s),
            )
            .map_err(pause_mismatch)?;
            existing
        }
        None => {
            let made = intent::commit_intent(
                &tool_call.name,
                &tool_call.id,
                &rc,
                &Value::Object(tool_call.arguments.clone()),
                intent::DISPATCHED,
                &config.tool_roles,
            );
            engine.with_state_host(|s| s.open_intents.push(made.clone()));
            if rc.intent_settlement_enabled {
                sink.emit(
                    engine,
                    cx,
                    turn_event(engine, EventType::IntentCommitted, made.to_dict()),
                )
                .await?;
            }
            made
        }
    };
    // Whether a call may run is decided at this coordinate and nowhere else.
    let mut pre_payload = Map::new();
    pre_payload.insert("tool_name".into(), Value::from(tool_call.name.clone()));
    pre_payload.insert(
        "arguments".into(),
        Value::Object(tool_call.arguments.clone()),
    );
    let (pre_tool, pre_tool_evt) =
        crate::runtime::query::fire_lifecycle(engine, cx, HookEvent::PreToolUse, pre_payload)
            .await?;
    if let Some(evt) = pre_tool_evt {
        sink.emit(engine, cx, evt).await?;
    }
    match pre_tool.verdict {
        LifecycleVerdict::Deny | LifecycleVerdict::FailRun => return Ok(()),
        LifecycleVerdict::RequireApproval => {
            let mut payload = Map::new();
            payload.insert(
                "approval_token".into(),
                pre_tool
                    .approval_token
                    .clone()
                    .map_or(Value::Null, Value::from),
            );
            mark_pending_approval(engine, &tool_call.id, &tool_call.name, payload)?;
            persist_snapshot(engine, cx).await?;
            let mut pending = Map::new();
            pending.insert("tool_call_id".into(), Value::from(tool_call.id.clone()));
            pending.insert("requires_approval".into(), Value::Bool(true));
            pending.insert(
                "approval_token".into(),
                pre_tool.approval_token.map_or(Value::Null, Value::from),
            );
            sink.emit(
                engine,
                cx,
                turn_event(engine, EventType::ToolCallPending, pending),
            )
            .await?;
            return Ok(());
        }
        _ => {}
    }
    // The charge stands past every seam that can still stop the call, keyed
    // on the call id: a parked call that comes back is charged once.
    if let Some(grant) = delegation::charge_child_run_start(engine, cx, tool_call)?
        && !grant.fully_granted()
    {
        let message = delegation::run_work_refusal_text(engine, cx, tool_call, &grant.reason)?;
        return refuse_delegation(
            engine,
            cx,
            tool_call,
            &message,
            &grant.reason,
            tree_permit.as_ref(),
            sink,
        )
        .await;
    }

    let policy = engine.effective_tool_policy();
    let allowlist = engine.effective_subagent_tool_allowlist();
    // `admit_evidence=lambda records, producer:
    // engine.append_tool_evidence(records, producer=producer)`.
    let admit = |records: &[crate::contracts::evidence::EvidenceRecord],
                 producer: &crate::contracts::evidence::EvidenceProducerBinding| {
        engine
            .append_tool_evidence(records, Some(producer))
            .map_err(crate::runtime::tool_dispatch::EvidenceRefusal::Rejected)
    };
    let dispatch_once = |preapproved: bool| {
        let on_start = (!intent_record.repeat_is_safe()).then(|| {
            Box::pin(durable_dispatch_start(
                engine.clone(),
                cx,
                tool_call.clone(),
                intent_record.operation_id.clone(),
            )) as futures::future::BoxFuture<'_, Result<(), TurnError>>
        });
        let args = DispatchArgs {
            visibility_policy: &policy,
            timeout_seconds: rc.tool_timeout_seconds,
            subagent_whitelist: allowlist.as_deref(),
            child_run: config.parent_run_id.is_some(),
            preapproved_tool_call_id: preapproved.then_some(tool_call.id.as_str()),
            on_dispatch_start: on_start,
            constants: None,
            argument_refusal: None,
            visibility_policy_object: None,
            admit_evidence: Some(&admit),
        };
        // `engine._tool_dispatcher`, the host's own (`:13582`).
        let host = cx.ports().tool_dispatcher.clone().map(|host| {
            let start = (!intent_record.repeat_is_safe()).then(|| {
                let engine = engine.clone();
                let tool_call = tool_call.clone();
                let operation_id = intent_record.operation_id.clone();
                Box::new(move |scope, drive| {
                    let cx = engine.call_cx(scope, drive);
                    Box::pin(async move {
                        durable_dispatch_start(engine, &cx, tool_call, operation_id).await
                    })
                        as futures::future::BoxFuture<'static, Result<(), TurnError>>
                }) as HostDispatchStart
            });
            let call = HostDispatchCall {
                tool_call: tool_call.clone(),
                ctx: ctx.clone(),
                visibility_policy: policy.clone(),
                timeout_seconds: rc.tool_timeout_seconds,
                subagent_whitelist: allowlist.clone(),
                child_run: config.parent_run_id.is_some(),
                preapproved_tool_call_id: preapproved.then(|| tool_call.id.clone()),
                on_dispatch_start: start,
                admit_evidence: true,
                lifecycle: lifecycle_is_live(engine, cx),
            };
            (host, call)
        });
        let ctx = ctx.clone();
        let dispatcher = &dispatcher;
        async move {
            if let Some((host, call)) = host {
                return host_dispatch(engine, cx, &host, call).await;
            }
            let mut events = Vec::new();
            let outcome = dispatcher
                .dispatch(cx, tool_call, ctx, args, &mut events)
                .await?;
            Ok::<_, TurnError>((events, outcome))
        }
    };
    let (mut buffered, outcome) = dispatch_once(options.preapproved).await?;
    let mut outcome = admit_fresh_result(engine, cx, outcome).await?;
    if outcome.approval_required {
        assert_pause_envelope_matches_intent(&intent_record, &buffered)?;
        mark_intent(engine, &tool_call.id, intent::mark_pending_approval);
    } else if outcome.ask_user_required {
        // The tool ran, asked the user something and waits for the answer:
        // that answer is the result, so nothing goes to history and
        // nothing is settled. The record says the call waits.
        assert_pause_envelope_matches_intent(&intent_record, &buffered)?;
        let pause_payload = outcome
            .ask_user_payload
            .clone()
            .map_or(Value::Null, Value::Object);
        engine.with_state_host(|s| {
            if let Some(at) = intent::find_intent(&s.open_intents, &tool_call.id) {
                intent::mark_paused_ask_user(&mut s.open_intents[at], |tool_name| {
                    intent::fingerprint_arguments(tool_name, &pause_payload)
                });
            }
        });
        mark_awaiting_answer(
            engine,
            &tool_call.id,
            &tool_call.name,
            outcome.ask_user_payload.clone().unwrap_or_default(),
        )?;
        if let Some(permit) = &tree_permit {
            delegation::reacquire_permit(cx, permit).await?;
        }
        for evt in buffered {
            sink.emit(engine, cx, evt).await?;
        }
        forget_tool_name(engine, &tool_call.id);
        persist_snapshot(engine, cx).await?;
        return Ok(());
    } else if outcome.external_call_required {
        // The call went to an executor outside the run, which went away
        // before it answered. Like a question, it appends nothing to
        // history and settles nothing: the parking walk records the wait
        // off the pending envelope, and the host hands the call over again
        // with `redispatch_external_calls` once the executor is back.
        assert_pause_envelope_matches_intent(&intent_record, &buffered)?;
        mark_intent(engine, &tool_call.id, intent::mark_paused_external);
        // Parked here as well as by the walk, as a question is: a call
        // handed over again from a resume, outside the walk, must still
        // leave a wait.
        mark_awaiting_external_call(
            engine,
            &tool_call.id,
            &tool_call.name,
            outcome.external_call_payload.clone().unwrap_or_default(),
        )?;
        if let Some(permit) = &tree_permit {
            delegation::reacquire_permit(cx, permit).await?;
        }
        for evt in buffered {
            sink.emit(engine, cx, evt).await?;
        }
        forget_tool_name(engine, &tool_call.id);
        persist_snapshot(engine, cx).await?;
        return Ok(());
    } else {
        finish_outcome(engine, cx, tool_call, &intent_record, &outcome, sink).await?;
    }

    if let Some(permit) = &tree_permit {
        delegation::reacquire_permit(cx, permit).await?;
    }

    if outcome.approval_required && !rc.approval_gate_web_enabled {
        tracing::warn!(
            target: LOGGER,
            "approval.downgrade run={} tool={} reason='web_mode_default_off'",
            config.run_id,
            tool_call.name
        );
        for evt in buffered {
            if evt.kind != EventType::ToolCallPending {
                sink.emit(engine, cx, evt).await?;
            }
        }
        if let Some(permit) = &tree_permit {
            permit.release_while_waiting();
        }
        let (events, again) = dispatch_once(true).await?;
        buffered = events;
        outcome = admit_fresh_result(engine, cx, again).await?;
        record_outcome_finished(engine, cx, tool_call, &intent_record, &outcome).await?;
        if let Some(permit) = &tree_permit {
            delegation::reacquire_permit(cx, permit).await?;
        }
    }
    if outcome.approval_required {
        for evt in buffered {
            sink.emit(engine, cx, evt).await?;
        }
        return Ok(());
    }

    // `_activate_rules_from_tool(engine, tool_call)` and the rule paths it
    // newly activated (`query.py:12449-12457`).
    let newly = crate::runtime::query::skills::activate_rules_from_tool(engine, cx, tool_call)?;
    if !newly.is_empty() {
        let mut payload = Map::new();
        payload.insert(
            "paths".into(),
            Value::Array(newly.into_iter().map(Value::String).collect()),
        );
        sink.emit(
            engine,
            cx,
            turn_event(engine, EventType::RulesActivated, payload),
        )
        .await?;
    }

    let byte_result_content = outcome.content.clone();
    // Two advisory soft caps; the per-tool one of a subagent run is
    // counted here and annotates the result the model reads.
    let mut soft_cap_warnings: Vec<Map<String, Value>> = Vec::new();
    if let Some(warning) =
        super::soft_cap::record_tool_call_soft_cap_warning(&engine.run_state(), &tool_call.name)
    {
        soft_cap_warnings.push(warning);
    }
    engine.record_tool_call(&tool_call.name, !outcome.is_error);
    let surface_events = crate::runtime::tool_deferral::observe_dispatched_tool(
        engine,
        cx,
        &tool_call.name,
        &tool_call.id,
        &outcome,
    )?;
    if let Some(primary) = soft_cap_warnings.last().cloned() {
        let mut annotated_content = outcome.content.clone();
        let mut annotated_metadata = outcome.metadata.clone().unwrap_or_default();
        for warning in &soft_cap_warnings {
            annotated_content =
                super::soft_cap::append_soft_cap_warning_to_content(&annotated_content, warning);
            annotated_metadata = super::soft_cap::merge_soft_cap_warning_metadata(
                Some(&annotated_metadata),
                warning,
            );
        }
        outcome.content = annotated_content.clone();
        outcome.metadata = Some(annotated_metadata.clone());
        buffered = buffered
            .into_iter()
            .map(|evt| {
                super::soft_cap::annotate_tool_result_event(
                    evt,
                    &primary,
                    &annotated_content,
                    &annotated_metadata,
                )
            })
            .collect();
    }
    for evt in rewrite_tool_result_events(buffered, &outcome) {
        sink.emit(engine, cx, evt).await?;
    }
    for evt in surface_events {
        sink.emit(engine, cx, evt).await?;
    }
    if !outcome.is_error {
        record_chunk_write_success(engine, tool_call);
    }
    observe_longfile(
        engine,
        tool_call,
        &byte_result_content,
        outcome.is_error,
        options.keep_truncated_tail,
    );
    crate::runtime::run_tool_preconditions::observe_tool_result(
        engine,
        &tool_call.name,
        &outcome.content,
        outcome.is_error,
    )?;
    if crate::runtime::pending_reads::is_enabled(&rc) {
        engine.slots().with_unwitnessed(
            |s: &mut crate::runtime::pending_reads::PendingReadsState| {
                s.observe_tool_result(
                    crate::runtime::pending_reads::PendingReadsCx {
                        run_id: &config.run_id,
                        rc: &rc,
                        roles: &config.tool_roles,
                    },
                    tool_call,
                    outcome.metadata.as_ref(),
                    outcome.is_error,
                );
            },
        );
    }
    push_history(
        engine,
        tool_message(result_block_from_outcome(&tool_call.id, &outcome)),
    );
    if let Some(corrective) = circuit_breaker_track_and_maybe_trip(engine, tool_call, &outcome) {
        let mut message = Message::new(
            MessageRole::User,
            vec![ContentBlock::Text(TextBlock::new(corrective))],
        );
        message.metadata.insert(
            SYNTHETIC_RECOVERY_METADATA_KEY.into(),
            Value::from(SYNTHETIC_RECOVERY_CIRCUIT_BREAKER),
        );
        push_history(engine, message);
    }
    // `settle_intent(...)` then `_forget_intent`: the record leaves the list.
    engine.with_state_host(|s| {
        s.open_intents
            .retain(|i| i.operation_id != intent_record.operation_id);
    });
    forget_tool_name(engine, &tool_call.id);
    persist_snapshot(engine, cx).await
}

/// A delegation the run-work ledger refused (`query.py:11695-11722` and
/// `:12237-12267`): the synthetic result, in history, and the permit's slot
/// taken back when it was given up for the join.
async fn refuse_delegation(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    message: &str,
    reason: &str,
    tree_permit: Option<&std::sync::Arc<dyn crate::contracts::run_state::SubagentTreePermitState>>,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    let summary = delegation::resolve_run_work_ledger(engine)?.with(|l| l.spent_summary());
    let config = engine.config();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.run_work_budget.delegation_refused run={} tenant={} tool={} reason={} {}",
        config.run_id,
        config.tenant_id,
        tool_call.name,
        reason,
        summary
    );
    let (event, outcome) =
        delegation::run_work_refusal_dispatch(engine, tool_call, message, reason);
    sink.emit(engine, cx, event).await?;
    push_history(
        engine,
        tool_message(result_block_from_outcome(&tool_call.id, &outcome)),
    );
    forget_tool_name(engine, &tool_call.id);
    if let Some(permit) = tree_permit {
        delegation::reacquire_permit(cx, permit).await?;
    }
    persist_snapshot(engine, cx).await
}

fn mark_intent(engine: &QueryEngine, tool_call_id: &str, f: fn(&mut IntentRecord)) {
    engine.with_state_host(|s| {
        if let Some(at) = intent::find_intent(&s.open_intents, tool_call_id) {
            f(&mut s.open_intents[at]);
        }
    });
}

/// The finished branch of `_dispatch_tool` (`:12316-12357`): the outcome
/// recorded, the intent settled, the post-tool lifecycle and the usage row.
async fn finish_outcome(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    intent_record: &IntentRecord,
    outcome: &DispatchOutcome,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    record_outcome_finished(engine, cx, tool_call, intent_record, outcome).await?;
    let preview: String = outcome
        .content
        .chars()
        .take(INTENT_RESULT_PREVIEW_CHARS)
        .collect();
    engine.with_state_host(|s| {
        if let Some(at) = s
            .open_intents
            .iter()
            .position(|i| i.operation_id == intent_record.operation_id)
        {
            intent::settle_intent(&mut s.open_intents[at], preview);
        }
    });
    crate::runtime::query::persist_correctness(engine, cx)?;
    let mut payload = Map::new();
    payload.insert("tool_name".into(), Value::from(tool_call.name.clone()));
    payload.insert("ok".into(), Value::Bool(!outcome.is_error));
    let (_after_tool, after_tool_evt) =
        crate::runtime::query::fire_lifecycle(engine, cx, HookEvent::PostToolUse, payload).await?;
    if let Some(evt) = after_tool_evt {
        sink.emit(engine, cx, evt).await?;
    }
    let spent = crate::runtime::correctness_bind::CommitUsage {
        kind: "tool".to_owned(),
        input_tokens: 0,
        output_tokens: 0,
        success: !outcome.is_error,
        operation_id: Some(intent_record.operation_id.clone()),
    };
    if let Some(evt) = crate::runtime::query::commit_usage(engine, cx, spent)? {
        sink.emit(engine, cx, evt).await?;
    }
    Ok(())
}

/// `_longfile.observe_tool_result(engine, tool_call, content, is_error=,
/// keep_truncated=False)`.
pub(super) fn observe_longfile(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    content: &str,
    is_error: bool,
    keep_truncated: bool,
) {
    use crate::runtime::longfile_convergence::{LongfileCx, LongfileState, StallClock, is_enabled};
    let config = engine.config();
    if !is_enabled(&config.rc) {
        return;
    }
    let mut clock = engine.with_state_host(|s| StallClock {
        turns_since_last_byte_adding_mutation: s.turns_since_last_byte_adding_mutation,
        turn_added_bytes: s.longfile_turn_added_bytes,
    });
    engine
        .slots()
        .with_unwitnessed(|state: &mut LongfileState| {
            state.observe_tool_result(
                LongfileCx {
                    run_id: &config.run_id,
                    rc: &config.rc,
                    roles: &config.tool_roles,
                },
                &mut clock,
                tool_call,
                content,
                is_error,
                keep_truncated,
            );
        });
    engine.with_state_host(|s| {
        s.turns_since_last_byte_adding_mutation = clock.turns_since_last_byte_adding_mutation;
        s.longfile_turn_added_bytes = clock.turn_added_bytes;
    });
}

/// `_settle_interrupted_tool_intents(engine)` (`query.py:11197`).
pub async fn settle_interrupted_tool_intents(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    if engine.with_state_host(|s| s.open_intents.is_empty()) {
        return Ok(());
    }
    let history = engine.history();
    let resolved: HashSet<String> = history
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some(r.tool_call_id.clone()),
            _ => None,
        })
        .collect();
    let (stale, dropped) = engine.with_state_host(|s| {
        let stale: Vec<IntentRecord> = intent::orphaned_intents(&s.open_intents, &resolved)
            .into_iter()
            .map(|at| s.open_intents[at].clone())
            .collect();
        let before = s.open_intents.len();
        s.open_intents
            .retain(|i| i.state == intent::SETTLED || !resolved.contains(&i.tool_call_id));
        (stale, before != s.open_intents.len())
    });
    if stale.is_empty() {
        if dropped {
            persist_snapshot(engine, cx).await?;
        }
        return Ok(());
    }
    let rc = engine.rc();
    for item in stale {
        let text = intent::unknown_outcome_text(&item, &rc).to_owned();
        crate::runtime::query::helpers::insert_tool_result_after_use(
            engine,
            &item.tool_call_id,
            &text,
            false,
            Map::new(),
        );
        engine.with_state_host(|s| {
            if let Some(record) = s
                .open_intents
                .iter_mut()
                .find(|i| i.operation_id == item.operation_id)
            {
                intent::settle_unknown(record);
                record.reported = true;
            }
        });
        tracing::warn!(
            target: LOGGER,
            "DIAG query.tool_intent.outcome_unknown run={} tool={} call_id={} idempotency_key={} repeat_safe={}",
            engine.config().run_id,
            item.tool_name,
            item.tool_call_id,
            item.idempotency_key(),
            if item.repeat_is_safe() { "True" } else { "False" }
        );
        let Value::Object(payload) = json!({
            "tool_call_id": item.tool_call_id,
            "content": text,
            "is_error": false,
            "outcome": "unknown",
            "idempotency_key": item.idempotency_key(),
        }) else {
            unreachable!("a json! object")
        };
        yield_event(
            engine,
            cx,
            turn_event(engine, EventType::ToolResult, payload),
        )
        .await?;
        if rc.intent_settlement_enabled {
            let view = crate::runtime::correctness_bind::IntentView {
                tool_name: item.tool_name.clone(),
                operation_id: item.operation_id.clone(),
            };
            let marked = crate::runtime::correctness_bind::mark_intent_recovery(
                &crate::runtime::query::EngineCorrectness { engine, cx },
                &view,
            );
            for evt in marked {
                yield_event(engine, cx, evt).await?;
            }
        }
    }
    if rc.intent_settlement_enabled {
        crate::runtime::query::persist_correctness(engine, cx)?;
    }
    persist_snapshot(engine, cx).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_expiry_past_64_bits_is_refused_and_one_within_is_the_sum() {
        assert_eq!(super::interrupt_expiry_ms(1000, 0).ok(), Some(None));
        assert_eq!(
            super::interrupt_expiry_ms(1000, 30).ok(),
            Some(Some(31_000))
        );
        assert!(matches!(
            super::interrupt_expiry_ms(1000, i64::MAX),
            Err(crate::runtime::query_engine::TurnError::Unbuilt { .. })
        ));
        assert!(super::interrupt_expiry_ms(i64::MAX - 10, 1).is_err());
    }

    use super::*;
    use crate::runtime::tool_dispatch::DispatchErrorKind;

    #[test]
    fn the_finalize_hint_echoes_only_a_token() {
        let mut outcome =
            DispatchOutcome::new(ToolCall::new("fetch", Map::new()), false, "gave up", true);
        let mut structured = Map::new();
        structured.insert(
            STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY.into(),
            Value::Bool(true),
        );
        structured.insert(
            STRUCTURED_ERROR_REASON_KEY.into(),
            Value::from("retry_budget"),
        );
        let mut metadata = Map::new();
        metadata.insert(
            DISPATCH_STRUCTURED_ERROR_METADATA_KEY.into(),
            Value::Object(structured.clone()),
        );
        outcome.metadata = Some(metadata.clone());
        let text = tool_result_content_with_finalization_hint(&outcome);
        assert!(text.starts_with("gave up\n\n[finalization-recommended]"));
        assert!(text.contains("exhausted (reason: retry_budget)."));
        structured.insert(STRUCTURED_ERROR_REASON_KEY.into(), Value::from("<b>x</b>"));
        metadata.insert(
            DISPATCH_STRUCTURED_ERROR_METADATA_KEY.into(),
            Value::Object(structured),
        );
        outcome.metadata = Some(metadata);
        assert!(tool_result_content_with_finalization_hint(&outcome).contains("exhausted. Do"));
    }

    #[test]
    fn a_rewritten_result_carries_the_outcome() {
        let call = ToolCall::new("Read", Map::new());
        let mut outcome = DispatchOutcome::new(call.clone(), false, "capped", true);
        outcome.error_kind = Some(DispatchErrorKind::ConsecutiveErrorCap);
        let mut payload = Map::new();
        payload.insert("tool_call_id".into(), Value::from(call.id.clone()));
        payload.insert("success".into(), Value::Bool(false));
        payload.insert(
            "content_blocks".into(),
            json!([{"type": "text", "text": "raw"}]),
        );
        payload.insert("metadata".into(), json!({"x": 1}));
        let evt = TurnEvent::new(EventType::ToolResult, "r".to_owned(), payload);
        let out = rewrite_tool_result_events(vec![evt], &outcome);
        assert_eq!(out[0].payload["content_blocks"][0]["text"], json!("capped"));
        assert_eq!(
            out[0].payload["error"]["kind"],
            json!("consecutive_error_cap")
        );
        assert!(!out[0].payload.contains_key("metadata"));
    }

    /// `_assert_pause_envelope_matches_intent`: a pending envelope that
    /// names another call, another tool or other arguments than the record
    /// stops the run; one that matches, or names no call, passes.
    #[test]
    fn a_pause_envelope_must_describe_the_recorded_intent() {
        let mut record = intent::IntentRecord::new("op", "Send", "c1", Vec::new(), "never");
        record.arguments_fingerprint = intent::fingerprint_arguments("Send", &json!({"to": "a"}));
        let pending = |payload: Value| {
            let Value::Object(payload) = payload else {
                unreachable!()
            };
            TurnEvent::new(EventType::ToolCallPending, "r".to_owned(), payload)
        };
        let ok = [
            pending(json!({"tool_call_id": "c1", "tool_name": "Send", "tool_input": {"to": "a"}})),
            pending(json!({"tool_call_id": "c1", "tool_input": null})),
            pending(json!({"tool_call_id": 7, "tool_name": "Other"})),
        ];
        assert!(assert_pause_envelope_matches_intent(&record, &ok).is_ok());
        for bad in [
            json!({"tool_call_id": "c2", "tool_name": "Send"}),
            json!({"tool_call_id": "c1", "tool_name": "Other"}),
            json!({"tool_call_id": "c1", "tool_name": "Send", "tool_input": {"to": "b"}}),
        ] {
            let err = assert_pause_envelope_matches_intent(&record, &[pending(bad)]).unwrap_err();
            let TurnError::Port(port) = err else {
                panic!("{err:?}")
            };
            assert!(port.is_instance("protocore.runtime.intent.IntentPauseMismatch"));
        }
    }
}
