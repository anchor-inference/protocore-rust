// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ ea08fcd: the tool round.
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
use crate::contracts::types::{
    ContentBlock, ContractModel, Message, MessageRole, ToolResultBlock, ToolUseBlock,
};
use crate::contracts::types::{HookEvent, ToolCall};
use crate::json_utils::loads_lenient;
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::runtime::events::EventType;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::intent;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::tool_outcomes::{result_position, unanswered_tool_uses};
use crate::runtime::turn_policies::TurnPolicyRegistry;

pub mod delegation;
mod fanout;

pub use fanout::{
    Drained, apply_deferred_tool_history, dispatch_outcome_is_terminal,
    drain_deferred as drain_dispatch_tool_deferred, ingest_tool_evidence,
    record_batch_tool_intents, replay_dispatch_state, resolve_subagent_tree_budget,
    synthesize_delegation_error_result,
};
pub mod public_delivery;
mod serial;
pub mod soft_cap;

pub use serial::{
    DispatchToolOptions, FINALIZATION_REASON_MAX_LEN, FINALIZATION_REASON_TOKEN,
    RUNTIME_INTERNAL_METADATA_PREFIX, RoundSink, RoundState, TOOL_CALL_ID_METADATA_KEY,
    admit_fresh_result_changed, answer_with_group_rules_held, assert_pause_envelope_matches_intent,
    circuit_breaker_corrective_text, circuit_breaker_track_and_maybe_trip,
    dispatch_tool_preapproved, dispatch_tool_with, durable_dispatch_start_with,
    history_tool_result_is_terminal, interrupt_expiry_ms, invocation_record,
    is_runtime_internal_metadata_key, mark_awaiting_external_call, mark_pending_approval,
    park_pause_interrupt, pin_keep_flag, record_chunk_write_success, record_outcome_finished,
    record_outcome_started, replay_metadata, result_block_from_outcome, rewrite_tool_result_events,
    safe_finalization_reason_suffix, tool_is_delegation,
    tool_result_content_with_finalization_hint,
};

pub use serial::{
    AdvertisedStamp, NOT_ADMITTED_BUDGET, NOT_ADMITTED_PER_MESSAGE, admit_tool_calls,
    advertised_stamp, calls_not_admitted, carry_message_calls, hold_message_calls,
    refuse_call_over_cap, release_message_calls, wind_down_refuses_every_call,
};

const AREA: &str = "dispatch";

/// `block.content[:200]`: what a replayed result settles its intent with.
const INTENT_RESULT_PREVIEW_CHARS: usize = 200;

/// What one tool round left for the loop.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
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
/// its cancel checkpoint, the parallel partition, and the serial walk over
/// `pending_tool_calls`. Every result lands in the history; `max_messages`
/// grows by the corrective turns it grants. A fanned-out batch (two or more
/// adjacent concurrent-safe calls) is not built natively.
pub async fn dispatch_tool_calls(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
    policies: &TurnPolicyRegistry,
    pending_tool_calls: &[ToolCall],
    max_messages: &mut i64,
) -> Result<DispatchRound, TurnError> {
    // A call whose arguments were cut short, other than by the output cap,
    // is the truncated-call policy's at `tool_calls_ready`
    // (`TruncatedToolCallRecoveryPolicy`, one of the core's policies): it is
    // answered there and never dispatched.
    if pending_tool_calls
        .iter()
        .any(|tc| tc.args_partial_truncated && !tc.truncated_by_output_cap)
        && !policies
            .at(crate::contracts::turn_policy::TurnCoordinate::ToolCallsReady)
            .iter()
            .any(|p| p.name() == "truncated_tool_call_recovery")
    {
        return Err(TurnError::unbuilt(
            AREA,
            "TruncatedToolCallRecoveryPolicy over a call whose arguments were cut short",
        ));
    }
    flags.with(|f| {
        f.approval_pending = false;
        f.terminal_tool_completed = false;
    });
    // Calls past the per-message limit or the run's remaining tool-call
    // budget are not run. Each is still answered through the ordinary serial
    // path so it lands in the order the model asked.
    let unadmitted = serial::admit_tool_calls(engine, pending_tool_calls, true);
    let admitted: Vec<ToolCall> = pending_tool_calls
        .iter()
        .filter(|tc| !unadmitted.contains_key(&tc.id))
        .cloned()
        .collect();
    let held = crate::runtime::tool_deferral::calls_held_for_rules(engine, cx, &admitted)?;
    serial::with_round(engine, |r| {
        r.rules_first_tool_call_ids = held.clone();
    });
    let mut round = DispatchRound::default();
    let mut sink = serial::RoundSink::new();

    let hook_predicate = pre_tool_use_match_predicate(engine, cx).await?;

    super::cancel_checkpoint(engine, cx, flags, policies).await?;
    if flags.snapshot().terminal_yielded {
        return Ok(round);
    }

    let rc = engine.rc();
    let mut parallel_eligible = vec![false; pending_tool_calls.len()];
    if rc.parallel_read_tools_enabled {
        for (i, tc) in pending_tool_calls.iter().enumerate() {
            // Asked of every call, then masked for those answered without
            // being run (`not_run`), as the reference does.
            parallel_eligible[i] = is_parallel_safe_tool(cx, tc, hook_predicate.as_ref())?
                && !unadmitted.contains_key(&tc.id)
                && !held.contains_key(&tc.id);
        }
    }

    // `max(1, rc.max_concurrent_subagents)`: a cap below two keeps every
    // delegation call on the serial path.
    let subagent_concurrency_cap = rc.max_concurrent_subagents.max(1);
    let mut delegation_eligible = vec![false; pending_tool_calls.len()];
    if subagent_concurrency_cap >= 2 {
        for (i, tc) in pending_tool_calls.iter().enumerate() {
            delegation_eligible[i] =
                is_delegation_parallel_safe(engine, cx, tc, hook_predicate.as_ref())?
                    && !unadmitted.contains_key(&tc.id)
                    && !held.contains_key(&tc.id);
        }
    }

    if !engine.with_state_host(|s| s.run_delegated) {
        let mut delegates = false;
        for tc in pending_tool_calls {
            if serial::tool_is_delegation(engine, cx, tc)? {
                delegates = true;
                break;
            }
        }
        if delegates {
            engine.with_state_host(|s| s.run_delegated = true);
        }
    }

    let n = pending_tool_calls.len();
    let configured_fanout = rc.parallel_read_tools_max_fanout;
    let max_fanout = if configured_fanout > 0 {
        usize::try_from(configured_fanout).unwrap_or(usize::MAX)
    } else {
        n
    };
    let mut idx = 0;
    while idx < n {
        if engine.stop_requested() && !sink.parked.is_empty() {
            for wait in std::mem::take(&mut sink.parked) {
                engine.with_state_host(|s| {
                    s.pending_interrupts = crate::contracts::interrupt::release_interrupt(
                        &s.pending_interrupts,
                        Some(&wait.interrupt_id),
                        None,
                    );
                });
            }
            flags.with(|f| f.approval_pending = false);
        }
        super::cancel_checkpoint(engine, cx, flags, policies).await?;
        if flags.snapshot().terminal_yielded {
            round.parked_calls = sink.parked;
            return Ok(round);
        }
        let single_batch = if parallel_eligible[idx] {
            let start = idx;
            while idx < n && parallel_eligible[idx] && (idx - start) < max_fanout {
                idx += 1;
            }
            if idx - start > 1 {
                let end = fanout::dispatch_read_batch(
                    engine,
                    cx,
                    flags,
                    &pending_tool_calls[start..idx],
                    &mut sink,
                    max_messages,
                )
                .await?;
                if end.self_verify_injected {
                    round.self_verify_injected = true;
                }
                let f = flags.snapshot();
                if f.approval_pending || f.terminal_tool_completed || end.self_verify_injected {
                    break;
                }
                continue;
            }
            true
        } else if delegation_eligible[idx] && idx + 1 < n && delegation_eligible[idx + 1] {
            let start = idx;
            while idx < n && delegation_eligible[idx] {
                idx += 1;
            }
            let end = fanout::dispatch_delegation_batch(
                engine,
                cx,
                flags,
                &pending_tool_calls[start..idx],
                subagent_concurrency_cap,
                &mut sink,
                max_messages,
            )
            .await?;
            if end.self_verify_injected {
                round.self_verify_injected = true;
            }
            let f = flags.snapshot();
            if f.approval_pending || f.terminal_tool_completed || end.self_verify_injected {
                break;
            }
            continue;
        } else {
            idx += 1;
            false
        };
        let tool_call = &pending_tool_calls[idx - 1];
        let held_count = sink.parked.len();
        serial::dispatch_tool(engine, cx, tool_call, &mut sink).await?;
        if sink.parked.len() > held_count {
            flags.with(|f| f.approval_pending = true);
            continue;
        }
        if flags.snapshot().approval_pending {
            continue;
        }
        if !single_batch && prose_gate_just_injected(engine) {
            *max_messages = (*max_messages).max(flags.snapshot().assistant_message_idx + 1);
            round.self_verify_injected = true;
            break;
        }
        if serial::history_tool_result_is_terminal(engine, &tool_call.id) {
            if super::terminal::finalise_or_verify_first(engine, cx, flags).await? {
                *max_messages = (*max_messages).max(flags.snapshot().assistant_message_idx + 1);
                round.self_verify_injected = true;
            }
            break;
        }
    }
    round.parked_calls = sink.parked;
    Ok(round)
}

/// What `_synthesize_missing_tool_results(history, error_content=)`
/// (`query.py:13199`) inserts: for every assistant tool call with no result
/// anywhere in `messages` (nor one inserted before it), the position of its
/// assistant message and the call id, in history order. Empty when the
/// history is pairing-valid.
pub fn missing_tool_results(messages: &[Arc<Message>]) -> Vec<(usize, String)> {
    let mut resolved: std::collections::HashSet<&str> = messages
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some(r.tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    for (at, message) in messages.iter().enumerate() {
        if message.role != MessageRole::Assistant {
            continue;
        }
        for block in &message.content_blocks {
            if let ContentBlock::ToolUse(u) = block
                && resolved.insert(u.tool_call_id.as_str())
            {
                out.push((at, u.tool_call_id.clone()));
            }
        }
    }
    out
}

/// `_prose_gate_just_injected(engine)` (`query.py:8802`).
fn prose_gate_just_injected(engine: &QueryEngine) -> bool {
    use crate::contracts::types::{
        SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    };
    let history = engine.history();
    history.last().is_some_and(|last| {
        last.role == MessageRole::User
            && last.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
                == Some(&Value::from(SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR))
    })
}

/// `_is_delegation_parallel_safe(engine, tool_call, hook_match_predicate)`
/// (`query.py:6517`).
pub fn is_delegation_parallel_safe(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    hook_predicate: Option<&HookMatch>,
) -> Result<bool, TurnError> {
    if !engine.rc().parallel_subagents_enabled {
        return Ok(false);
    }
    if !serial::tool_is_delegation(engine, cx, tool_call)? {
        return Ok(false);
    }
    Ok(!hook_predicate.is_some_and(|p| p.could_match(&tool_call.name)))
}

/// A predicate over tool names: "could an enabled `pre_tool_use` hook match
/// this name?".
#[non_exhaustive]
pub enum HookMatch {
    /// The hooks could not be listed: every tool could match.
    Everything,
    /// The matchers of the enabled hooks.
    Matchers(Vec<Map<String, Value>>),
}

impl HookMatch {
    /// Whether an enabled `pre_tool_use` hook could match `tool_name`.
    pub fn could_match(&self, tool_name: &str) -> bool {
        match self {
            HookMatch::Everything => true,
            HookMatch::Matchers(all) => all
                .iter()
                .any(|m| hook_matchers_could_match_tool(m, tool_name)),
        }
    }
}

/// `_pre_tool_use_match_predicate(engine)` (`query.py:6716`).
pub async fn pre_tool_use_match_predicate(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<Option<HookMatch>, TurnError> {
    let hooks = cx.ports().hooks.clone();
    let config = engine.config();
    match hooks
        .list(cx, &config.tenant_id, Some(HookEvent::PreToolUse))
        .await
    {
        Ok(specs) => Ok(Some(HookMatch::Matchers(
            specs
                .into_iter()
                .filter(|s| s.enabled)
                .map(|s| s.matchers)
                .collect(),
        ))),
        Err(crate::ports::PortError::Exception(raised))
            if !raised.is_instance("protocore._rs.UnbuiltError") =>
        {
            tracing::warn!(
                target: LOGGER,
                "DIAG query.pre_tool_use_predicate.list_failed tenant={} — falling back to serial dispatch for the turn",
                config.tenant_id
            );
            Ok(Some(HookMatch::Everything))
        }
        Err(other) => Err(other.into()),
    }
}

/// `_hook_matchers_could_match_tool(matchers, tool_name)` (`query.py:6649`).
pub fn hook_matchers_could_match_tool(matchers: &Map<String, Value>, tool_name: &str) -> bool {
    for (key, spec) in matchers {
        if key != "tool_name" {
            return true;
        }
        match spec {
            Value::Object(ops) => {
                for (op, expected) in ops {
                    match op.as_str() {
                        "$eq" => {
                            if expected.as_str() != Some(tool_name) {
                                return false;
                            }
                        }
                        "$ne" => {
                            if expected.as_str() == Some(tool_name) {
                                return false;
                            }
                        }
                        "$in" => match expected {
                            Value::Array(items)
                                if items.iter().any(|v| v.as_str() == Some(tool_name)) => {}
                            _ => return false,
                        },
                        "$nin" => {
                            if let Value::Array(items) = expected
                                && items.iter().any(|v| v.as_str() == Some(tool_name))
                            {
                                return false;
                            }
                        }
                        "$exists" => {
                            if !serial_truthy(expected) {
                                return false;
                            }
                        }
                        "$regex" => {
                            let Some(pattern) = expected.as_str() else {
                                return false;
                            };
                            match hook_regex(pattern) {
                                HookRegex::Read(re) => match re.try_is_match(tool_name) {
                                    Ok(true) => {}
                                    Ok(false) => return false,
                                    // The engine gave up where `re` would
                                    // have answered: taken as a match (the
                                    // serial way), and said.
                                    Err(error) => {
                                        tracing::warn!(
                                            target: LOGGER,
                                            "DIAG query.hook_matcher.regex_gave_up {error} - the \
                                             native turn treats the $regex matcher as one that \
                                             could match (serial dispatch)"
                                        );
                                        return true;
                                    }
                                },
                                // `except re.error: return False`.
                                HookRegex::Refused => return false,
                                HookRegex::Unread => return true,
                            }
                        }
                        _ => return true,
                    }
                }
            }
            other => {
                if other.as_str() != Some(tool_name) {
                    return false;
                }
            }
        }
    }
    true
}

/// A hook's `$regex`, as `re.compile(f"^(?:{expected})$")` reads it.
#[derive(Clone)]
enum HookRegex {
    Read(Arc<crate::runtime::text_analysis::pyre::Regex>),
    /// `re.compile` refuses it too (`re.error`).
    Refused,
    /// `re` reads it and the native reader does not: it is taken as one that
    /// could match.
    Unread,
}

/// How many `$regex` patterns [`hook_regex`] keeps compiled.
const HOOK_REGEX_CACHE: usize = 256;

/// The compiled `$regex` of a hook, from a cache by pattern: the matchers
/// are asked for every tool call of every round. A pattern the native
/// reader does not read (`pyre`: `\N{...}`) is taken as one that could
/// match - the call goes the serial way - and said so once, with a WARNING,
/// while it is cached: the reference would have matched it.
fn hook_regex(pattern: &str) -> HookRegex {
    use std::collections::HashMap;
    use std::sync::OnceLock;

    use crate::exec::lock::{Level, LevelLock};

    static CACHE: OnceLock<LevelLock<HashMap<String, HookRegex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| LevelLock::with_default(Level::Cell));
    if let Some(found) = cache.with(|c| c.get(pattern).cloned()) {
        return found;
    }
    let compiled = match crate::runtime::text_analysis::pyre::compile(
        &format!("^(?:{pattern})$"),
        false,
    ) {
        Ok(re) => HookRegex::Read(Arc::new(re)),
        Err(error) if error.refused_by_re() => HookRegex::Refused,
        Err(error) => {
            tracing::warn!(
                target: LOGGER,
                "DIAG query.hook_matcher.regex_unread pattern={pattern:?} error={} - the native \
                 turn cannot read this $regex matcher and treats it as one that could match \
                 (serial dispatch); the reference reads it with Python's re",
                error.to_string().replace('\n', " ")
            );
            HookRegex::Unread
        }
    };
    cache.with(|c| {
        if c.len() >= HOOK_REGEX_CACHE {
            c.clear();
        }
        c.insert(pattern.to_string(), compiled.clone());
    });
    compiled
}

fn serial_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `_is_parallel_safe_tool(engine, tool_call, hook_match_predicate)`
/// (`query.py:6455`).
pub fn is_parallel_safe_tool(
    cx: &CallCx,
    tool_call: &ToolCall,
    hooks: Option<&HookMatch>,
) -> Result<bool, TurnError> {
    let Some(tool) = cx.ports().tools.get(cx, &tool_call.name)? else {
        return Ok(false);
    };
    if !tool.is_concurrent_safe(cx)? || tool.is_destructive(cx)? {
        return Ok(false);
    }
    Ok(!hooks.is_some_and(|h| h.could_match(&tool_call.name)))
}

/// `_interrupt_parked_event(engine, parked_calls[0])` (`query.py:11018`):
/// the one announcement of a message whose calls a gate held.
pub fn interrupt_parked_event(
    engine: &QueryEngine,
    parked: &PendingInterrupt,
) -> Result<TurnEvent, TurnError> {
    let mut payload = Map::new();
    payload.insert("turn_id".into(), Value::from(engine.turn_id()));
    payload.insert("interrupt".into(), Value::Object(parked.to_dict()));
    payload.insert(
        "pending_interrupts".into(),
        Value::Array(
            engine
                .pending_interrupts()
                .iter()
                .map(|i| Value::Object(i.to_dict()))
                .collect(),
        ),
    );
    Ok(super::turn_event(
        engine,
        EventType::InterruptParked,
        payload,
    ))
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
/// _settle_interrupted_tool_intents(engine)` (`query.py:2454`, `:11197`).
pub async fn settle_interrupted_tool_intents(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    serial::settle_interrupted_tool_intents(engine, cx).await
}

/// The round's own primitives a recovery policy dispatches the finished
/// siblings of a cut message with: `_dispatch_tool`, `_park_pause_interrupt`,
/// `_interrupt_parked_event`, `_history_tool_result_is_terminal` and
/// `_policy_pair_orphan_tool_calls` (`query.py:13813-13895`, the same
/// callables `OutputCapRecoveryPolicy` and `TruncatedToolCallRecoveryPolicy`
/// are built with).
#[non_exhaustive]
pub struct SiblingPrimitives {
    /// Dispatches one tool call.
    pub dispatch: crate::runtime::turn_policies::sibling_walk::ToolDispatcher,
    /// Parks a call that waits for a person.
    pub park: crate::runtime::turn_policies::sibling_walk::CallParker,
    /// Announces a parked call to the consumer.
    pub parked_event: crate::runtime::turn_policies::truncated_tool_call::ParkedAnnouncer,
    /// Whether a call's result is terminal.
    pub result_is_terminal: crate::runtime::turn_policies::truncated_tool_call::ResultIsTerminal,
    /// Pairs orphan calls with results before the history is appended to.
    pub pair_orphans: crate::runtime::turn_policies::HistoryAppender,
}

/// [`SiblingPrimitives`] over `engine`.
pub fn sibling_primitives(engine: &QueryEngine) -> SiblingPrimitives {
    use crate::runtime::turn_policies::sibling_walk::tool_dispatcher;
    let e = || engine.clone();
    let (d, p, pe, rt, po) = (e(), e(), e(), e(), e());
    SiblingPrimitives {
        dispatch: tool_dispatcher(move |cx, _, call, out| {
            let engine = d.clone();
            Box::pin(async move {
                let mut sink = serial::RoundSink::forwarding(out);
                serial::dispatch_tool(&engine, cx, call, &mut sink)
                    .await
                    .map_err(crate::runtime::turn_policies::PolicyStop::from)
            })
        }),
        park: Arc::new(move |_, _, call_id, event| {
            park_pause_interrupt(&p, call_id, event, "").map_err(crate::ports::PortError::from)
        }),
        parked_event: Arc::new(move |_, _, parked| {
            interrupt_parked_event(&pe, parked).map_err(crate::ports::PortError::from)
        }),
        result_is_terminal: Arc::new(move |_, _, call_id| {
            Ok(serial::history_tool_result_is_terminal(&rt, call_id))
        }),
        // `_policy_pair_orphan_tool_calls` (`query.py:911`).
        pair_orphans: Arc::new(move |_, _| {
            super::helpers::synthesize_missing_tool_results(&po)
                .map_err(crate::ports::PortError::from)
        }),
    }
}

/// `TruncatedToolCallRecoveryPolicy(...)` of `_CORE_TURN_POLICIES`
/// (`query.py:13880`): a call whose arguments were cut short is answered
/// with the chunking lesson instead of being dispatched, and the finished
/// siblings of its message run through the round's own `_dispatch_tool`.
pub fn truncated_tool_call_policy(
    engine: &QueryEngine,
) -> crate::runtime::turn_policies::truncated_tool_call::TruncatedToolCallRecoveryPolicy {
    use crate::runtime::turn_policies::truncated_tool_call::{
        TruncatedToolCallArgs, TruncatedToolCallRecoveryPolicy,
    };
    let e = || engine.clone();
    let (t, re) = (e(), e());
    let (ad, cm, rm) = (e(), e(), e());
    let siblings = sibling_primitives(engine);
    TruncatedToolCallRecoveryPolicy::new(TruncatedToolCallArgs {
        // `_truncation_recoveries_spent` / `_charge_truncation_recovery` /
        // `_reset_truncation_recoveries` (`query.py:753-763`).
        recoveries: super::recovery::RunCount::TruncationRecoveries.counter(engine),
        llm_terminal: Arc::new(move |_, _, exc, kind, out| {
            let engine = t.clone();
            Box::pin(async move { super::emit_llm_terminal(&engine, exc, kind, out).await })
        }),
        dispatch: siblings.dispatch,
        park: siblings.park,
        parked_event: siblings.parked_event,
        result_is_terminal: siblings.result_is_terminal,
        // `_admit_tool_calls` (`query.py:11903`), `_carry_message_calls`
        // (`:11857`) and `_release_message_calls` (`:11880`).
        admit: Arc::new(move |_, _, calls| Ok(serial::admit_tool_calls(&ad, calls, false))),
        carry_message_calls: Arc::new(move |_, _| {
            serial::carry_message_calls(&cm);
            Ok(())
        }),
        release_message_calls: Arc::new(move |_, _| {
            serial::release_message_calls(&rm);
            Ok(())
        }),
        pair_orphans: siblings.pair_orphans,
        // `_policy_truncation_result_event` (`query.py:766`).
        recovery_result_event: Arc::new(move |_, _, call_id, message| {
            Ok(super::policy_truncation_result_event(&re, call_id, message))
        }),
    })
}
