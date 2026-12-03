// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the fanned-out
//! batches of the tool round - two or more adjacent concurrent-safe reads
//! (`query.py:4343-4507`) and two or more adjacent delegation calls under a
//! bounded group width and the tree budget (`:4509-4660`) - and what they
//! lean on: `_record_batch_tool_intents` (`:6775`),
//! `_drain_dispatch_tool_deferred` (`:6815`),
//! `_dispatch_subagent_under_semaphore` (`:7287`),
//! `_synthesize_delegation_error_result` (`:7041`),
//! `_apply_deferred_tool_history` (`:7461`), `_dispatch_outcome_is_terminal`
//! (`:7594`), `_replay_dispatch_state` (`:10579`) and `park_deferred_hold`
//! (`turn_policies/sibling_walk.py:90`).
//!
//! The branches of a batch are polled together inside the turn's task
//! (`exec::join::gather_fail_fast` for the reads, `exec::join::gather` for
//! the delegations), each on a call context of its own; the history,
//! the snapshot and the transcript-order state are written afterwards, in
//! the order the model asked.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::evidence::{RunTreeOrigin, ToolEvidenceContext};
use crate::contracts::tools::{
    MetaValue, SUBAGENT_DISPATCH_GROUP_METADATA_KEY, SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    SUBAGENT_TREE_PERMIT_METADATA_KEY, ToolContext,
};
use crate::contracts::turn_policy::TurnFlagsCell;
use crate::contracts::types::{
    ContentBlock, Message, MessageRole, SYNTHETIC_RECOVERY_CIRCUIT_BREAKER,
    SYNTHETIC_RECOVERY_METADATA_KEY, TERMINAL_TOOL_METADATA_KEY, TextBlock, ToolCall,
};
use crate::exec::cancel::Native;
use crate::ports::drive::CallCx;
use crate::ports::{HostValue, PortError};
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::intent;
use crate::runtime::query::stream::forget_tool_name;
use crate::runtime::query::{persist_snapshot, yield_event};
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::run_work_budget::RcAllowances;
use crate::runtime::subagent_budget::{SharedSubagentTreePermit, SubagentTreeBudget};
use crate::runtime::tool_dispatch::{
    DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY, DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY,
    DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY, DispatchArgs, DispatchErrorKind, DispatchOutcome,
    HostDispatchCall, HostDispatchStart,
};
use crate::runtime::tool_preconditions::record_satisfaction;

use super::serial::{self, RoundSink};
use super::{AREA, LOGGER, delegation};

/// What one branch of a batch hands back: its events, held, and its outcome.
pub type Drained = (Vec<TurnEvent>, DispatchOutcome);

/// `_record_batch_tool_intents(engine, tool_calls)` (`query.py:6775`): the
/// whole batch made durable in one snapshot before any of it runs,
/// recorded and not yet marked in flight.
pub async fn record_batch_tool_intents(
    engine: &QueryEngine,
    cx: &CallCx,
    batch: &[ToolCall],
) -> Result<(), TurnError> {
    let config = engine.config();
    let recorded = engine.with_state_host(|s| {
        let mut recorded = false;
        for tool_call in batch {
            if intent::find_intent(&s.open_intents, &tool_call.id).is_some() {
                continue;
            }
            let record = intent::commit_intent(
                &tool_call.name,
                &tool_call.id,
                &config.rc,
                &Value::Object(tool_call.arguments.clone()),
                intent::RESERVED,
                &config.tool_roles,
            );
            if record.repeat_is_safe() {
                continue;
            }
            s.open_intents.push(record);
            recorded = true;
        }
        recorded
    });
    if recorded {
        persist_snapshot(engine, cx).await?;
    }
    Ok(())
}

/// `_mark_in_flight(call)` of `_drain_dispatch_tool_deferred`
/// (`query.py:6948-6969`): the call's record past every gate, in memory
/// only; the outcome store is told this call's own record.
async fn mark_in_flight(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    started: &intent::IntentRecord,
) -> Result<(), TurnError> {
    engine.with_state_host(|s| {
        if let Some(at) = s
            .open_intents
            .iter()
            .position(|i| i.operation_id == started.operation_id)
        {
            intent::mark_dispatched(&mut s.open_intents[at]);
        }
    });
    if let Some(store) = cx.ports().tool_outcome_store.clone()
        && !started.repeat_is_safe()
    {
        store
            .record_started(
                cx,
                serial::invocation_record(engine, tool_call, started, None),
            )
            .await?;
    }
    Ok(())
}

/// The synthetic answer of a call the wind-down blocks
/// (`_drain_dispatch_tool_deferred`, `:6837-6862`).
fn terminal_only_answer(engine: &QueryEngine, tool_call: &ToolCall) -> Drained {
    let message = serial::terminal_only_error_message(engine, &tool_call.name);
    crate::runtime::query::terminal::count_refused_tool_call(engine, tool_call);
    let event = serial::error_result_event(engine, &tool_call.id, "terminal_only", &message);
    let mut outcome = DispatchOutcome::new(tool_call.clone(), false, message, true);
    outcome.error_kind = Some(DispatchErrorKind::Execution);
    outcome.metadata = Some(Map::new());
    (vec![event], outcome)
}

/// `_drain_dispatch_tool_deferred(engine, tool_call, dispatch_order=,
/// dispatch_group=, tree_permit=)` (`query.py:6815`): one call of a batch,
/// its history append and its snapshot left to the caller.
pub async fn drain_deferred(
    engine: QueryEngine,
    cx: CallCx,
    tool_call: ToolCall,
    dispatch_order: Option<usize>,
    dispatch_group: Option<String>,
    tree_permit: Option<Arc<SharedSubagentTreePermit>>,
) -> Result<Drained, TurnError> {
    let engine = &engine;
    let cx = &cx;
    let tool_call = &tool_call;
    if crate::runtime::query::terminal::terminal_only_blocks(engine, tool_call) {
        return Ok(terminal_only_answer(engine, tool_call));
    }
    if let Some(grant) = delegation::charge_child_run_start(engine, cx, tool_call)?
        && !grant.fully_granted()
    {
        let summary = delegation::resolve_run_work_ledger(engine)?.with(|l| l.spent_summary());
        let config = engine.config();
        tracing::warn!(
            target: LOGGER,
            "DIAG query.run_work_budget.delegation_refused run={} tenant={} tool={} reason={} {}",
            config.run_id,
            config.tenant_id,
            tool_call.name,
            grant.reason,
            summary
        );
        let message = delegation::run_work_refusal_text(engine, cx, tool_call, &grant.reason)?;
        let (event, outcome) =
            delegation::run_work_refusal_dispatch(engine, tool_call, &message, &grant.reason);
        return Ok((vec![event], outcome));
    }
    serial::rehydrate_satisfied_from_history(engine);
    let config = engine.config();
    let rc = config.rc.clone();
    let tool = cx.ports().tools.get(cx, &tool_call.name)?;
    let mut metadata = serial::tool_metadata(engine, cx, tool.as_ref(), &tool_call.name)?;
    if let Some(order) = dispatch_order {
        metadata.insert(
            SUBAGENT_DISPATCH_ORDER_METADATA_KEY.into(),
            MetaValue::Json(Value::from(order)),
        );
    }
    if let Some(group) = dispatch_group {
        metadata.insert(
            SUBAGENT_DISPATCH_GROUP_METADATA_KEY.into(),
            MetaValue::Json(Value::from(group)),
        );
    }
    if let Some(permit) = tree_permit {
        metadata.insert(
            SUBAGENT_TREE_PERMIT_METADATA_KEY.into(),
            MetaValue::Host(HostValue::new(permit)),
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
            admission_deferred: true,
        }),
        run_state: Some((*engine.run_state()).clone()),
        metadata,
    };

    let record = engine.with_state_host(|s| {
        if let Some(at) = intent::find_intent(&s.open_intents, &tool_call.id) {
            return s.open_intents[at].clone();
        }
        let made = intent::commit_intent(
            &tool_call.name,
            &tool_call.id,
            &rc,
            &Value::Object(tool_call.arguments.clone()),
            intent::RESERVED,
            &config.tool_roles,
        );
        s.open_intents.push(made.clone());
        made
    });
    let policy = engine.effective_tool_policy();
    let allowlist = engine.effective_subagent_tool_allowlist();
    let host = cx.ports().tool_dispatcher.clone();
    let (events, outcome) = match host {
        // `engine._tool_dispatcher`, the host's own (`:13582`).
        Some(host) => {
            let start: HostDispatchStart = {
                let engine = engine.clone();
                let tool_call = tool_call.clone();
                let record = record.clone();
                Box::new(move |scope, drive| {
                    let cx = engine.call_cx(scope, drive);
                    Box::pin(async move { mark_in_flight(&engine, &cx, &tool_call, &record).await })
                })
            };
            let call = HostDispatchCall {
                tool_call: tool_call.clone(),
                ctx,
                visibility_policy: policy,
                timeout_seconds: rc.tool_timeout_seconds,
                subagent_whitelist: allowlist,
                child_run: config.parent_run_id.is_some(),
                preapproved_tool_call_id: None,
                on_dispatch_start: Some(start),
                admit_evidence: true,
                lifecycle: serial::lifecycle_is_live(engine, cx),
            };
            serial::host_dispatch(engine, cx, &host, call).await?
        }
        None => {
            let args = DispatchArgs {
                visibility_policy: &policy,
                timeout_seconds: rc.tool_timeout_seconds,
                subagent_whitelist: allowlist.as_deref(),
                child_run: config.parent_run_id.is_some(),
                preapproved_tool_call_id: None,
                on_dispatch_start: Some(Box::pin(mark_in_flight(engine, cx, tool_call, &record))),
                constants: None,
                disabled_texts: None,
                argument_refusal: None,
                visibility_policy_object: None,
                // A gathered call defers its admission to the replay.
                admit_evidence: None,
            };
            let mut events = Vec::new();
            let outcome = serial::tool_dispatcher(engine, cx)
                .dispatch(cx, tool_call, ctx, args, &mut events)
                .await?;
            (events, outcome)
        }
    };
    let outcome = serial::admit_fresh_result(engine, cx, outcome).await?;
    if outcome.ask_user_required {
        return Err(TurnError::unbuilt(
            AREA,
            "an ask-user pause of a call in a fanned-out batch",
        ));
    }
    if outcome.external_call_required {
        // Its executor went away: the call is parked, not finished, and the
        // record says so, so a restart hands it over again rather than
        // calling its outcome unknown.
        engine.with_state_host(|s| {
            if let Some(at) = intent::find_intent(&s.open_intents, &tool_call.id) {
                intent::mark_paused_external(&mut s.open_intents[at]);
            }
        });
    } else if !outcome.approval_required {
        serial::record_outcome_finished(engine, cx, tool_call, &record, &outcome).await?;
        // `settle_intent(...)` then `_forget_intent`: the record leaves the list.
        engine.with_state_host(|s| {
            s.open_intents
                .retain(|i| i.operation_id != record.operation_id);
        });
    }
    Ok((events, outcome))
}

/// `_dispatch_outcome_is_terminal(outcome, engine=, tool_name=)` (`:7594`).
pub fn dispatch_outcome_is_terminal(
    engine: &QueryEngine,
    tool_name: &str,
    outcome: &DispatchOutcome,
) -> bool {
    if !outcome.success || outcome.is_error {
        return false;
    }
    if outcome
        .metadata
        .as_ref()
        .and_then(|m| m.get(TERMINAL_TOOL_METADATA_KEY))
        != Some(&Value::Bool(true))
    {
        return false;
    }
    match engine.config().expected_terminal_tool.as_deref() {
        None => true,
        Some(expected) => tool_name == expected,
    }
}

/// `_replay_dispatch_state(engine, tool_call, outcome)` (`:10579`): the
/// transcript-order state transitions of one call, after the batch's state
/// was put back the way it was before the gather.
pub fn replay_dispatch_state(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    outcome: DispatchOutcome,
) -> Result<DispatchOutcome, TurnError> {
    if outcome.approval_required || outcome.external_call_required {
        return Ok(outcome);
    }
    // Gathered calls defer their evidence so the ledger follows the order
    // the model asked in: an admission failure becomes a dispatch failure
    // before any other state of the replay sees a success.
    let outcome = ingest_tool_evidence(engine, outcome);
    engine.record_tool_call(&tool_call.name, outcome.success);
    let state = engine.run_state();
    let rc = engine.rc();
    if outcome.success {
        // `ToolDispatcher._reset_consecutive_error_streak(ctx)`.
        state.with(|d| {
            d.consecutive_error = None;
            d.transport_down = None;
            d.transport_down_injection_pending = false;
            d.string_type = None;
        });
        // `ToolDispatcher._record_precondition_satisfaction(...)`.
        if rc.tool_preconditions_enabled
            && let Some(tool) = cx.ports().tools.get(cx, &tool_call.name)?
        {
            let path_fields = tool.definition(cx).ok().and_then(|d| d.path_fields);
            state.with(|d| {
                let mut satisfied: HashSet<String> =
                    d.satisfied_preconditions.iter().cloned().collect();
                record_satisfaction(
                    &tool_call.name,
                    &tool_call.arguments,
                    &mut satisfied,
                    path_fields.as_deref(),
                );
                d.satisfied_preconditions = satisfied.into_iter().collect();
            });
        }
        return Ok(outcome);
    }
    let metadata = outcome.metadata.clone().unwrap_or_default();
    let kind = metadata
        .get(DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY)
        .and_then(Value::as_str)
        .and_then(DispatchErrorKind::parse)
        .or(outcome.error_kind)
        .unwrap_or(DispatchErrorKind::Execution);
    let message = match (
        &outcome.replay_message,
        metadata.get(DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY),
    ) {
        (Some(replay), _) => replay.clone(),
        (None, Some(Value::String(raw))) => raw.clone(),
        (None, _) => outcome.content.clone(),
    };
    // `_ensure_tool_dispatcher(engine)._apply_consecutive_error_cap`: the
    // host's dispatcher is looked at again for this application.
    if let Some(host) = cx.ports().tool_dispatcher.clone() {
        host.settle(cx)?;
    }
    let dispatcher = serial::tool_dispatcher(engine, cx);
    let (final_kind, final_message) = dispatcher.apply_consecutive_error_cap(
        cx,
        &crate::runtime::tool_dispatch::DispatchConstants::of(&dispatcher.rc),
        Some(&*state),
        &engine.config().run_id,
        &tool_call.name,
        kind,
        &message,
    )?;
    if metadata
        .get(DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY)
        .is_some_and(crate::contracts::types::is_truthy)
    {
        return Ok(outcome);
    }
    if Some(final_kind) == outcome.error_kind && final_message == outcome.content {
        return Ok(outcome);
    }
    let mut replaced = outcome;
    replaced.content = final_message;
    replaced.is_error = true;
    replaced.error_kind = Some(final_kind);
    Ok(replaced)
}

/// `_ingest_tool_evidence(engine, outcome)` (`query.py:7538`): append a
/// successful outcome's typed evidence, or fail that outcome closed.
pub fn ingest_tool_evidence(engine: &QueryEngine, outcome: DispatchOutcome) -> DispatchOutcome {
    if outcome.evidence_records.is_empty() {
        return outcome;
    }
    let fail = |mut outcome: DispatchOutcome, content: String| {
        outcome.success = false;
        outcome.is_error = true;
        outcome.error_kind = Some(DispatchErrorKind::Execution);
        outcome.content = content;
        outcome.evidence_records = Vec::new();
        outcome
    };
    if outcome.is_error || !outcome.success {
        return fail(
            outcome,
            "tool evidence is invalid on an unsuccessful dispatch".to_owned(),
        );
    }
    let Some(producer) = outcome.evidence_producer.clone() else {
        return fail(
            outcome,
            "tool evidence has no registered producer binding".to_owned(),
        );
    };
    match engine.append_tool_evidence(&outcome.evidence_records, Some(&producer)) {
        Ok(()) => outcome,
        Err(message) => {
            tracing::warn!(
                target: LOGGER,
                "tool evidence rejected run={} call_id={} error={}",
                engine.config().run_id,
                outcome.tool_call.id,
                "ValueError"
            );
            fail(outcome, format!("tool evidence rejected: {message}"))
        }
    }
}

/// `_apply_deferred_tool_history(engine, tool_call, outcome,
/// track_circuit_breaker=)` (`:7461`).
pub fn apply_deferred_tool_history(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    outcome: &DispatchOutcome,
    track_circuit_breaker: bool,
) -> Result<(), crate::runtime::run_tool_preconditions::IndexOutOfRange> {
    if !outcome.is_error {
        serial::record_chunk_write_success(engine, tool_call);
    }
    serial::observe_longfile(engine, tool_call, &outcome.content, outcome.is_error, false);
    crate::runtime::run_tool_preconditions::observe_tool_result(
        engine,
        &tool_call.name,
        &outcome.content,
        outcome.is_error,
    )?;
    let config = engine.config();
    if crate::runtime::pending_reads::is_enabled(&config.rc) {
        engine.slots().with_unwitnessed(
            |s: &mut crate::runtime::pending_reads::PendingReadsState| {
                s.observe_tool_result(
                    crate::runtime::pending_reads::PendingReadsCx {
                        run_id: &config.run_id,
                        rc: &config.rc,
                        roles: &config.tool_roles,
                    },
                    tool_call,
                    outcome.metadata.as_ref(),
                    outcome.is_error,
                );
            },
        );
    }
    serial::push_history(
        engine,
        serial::tool_message(serial::result_block_from_outcome(&tool_call.id, outcome)),
    );
    if track_circuit_breaker
        && let Some(corrective) =
            serial::circuit_breaker_track_and_maybe_trip(engine, tool_call, outcome)
    {
        let mut message = Message::new(
            MessageRole::User,
            vec![ContentBlock::Text(TextBlock::new(corrective))],
        );
        message.metadata.insert(
            SYNTHETIC_RECOVERY_METADATA_KEY.into(),
            Value::from(SYNTHETIC_RECOVERY_CIRCUIT_BREAKER),
        );
        serial::push_history(engine, message);
    }
    forget_tool_name(engine, &tool_call.id);
    Ok(())
}

/// The batch kind of the parallel fan-out, in its DIAG lines.
const PARALLEL_BATCH: &str = "parallel_batch";

/// `park_deferred_hold(engine, call_id, events, park=, parked=)`
/// (`sibling_walk.py:90`): the wait recorded against the first pending
/// envelope, durable before it is announced; parked on the call id alone
/// when the gate said nothing.
async fn park_deferred_hold(
    engine: &QueryEngine,
    cx: &CallCx,
    call_id: &str,
    events: Vec<TurnEvent>,
    sink: &mut RoundSink<'_>,
) -> Result<(), TurnError> {
    let mut pending_seen = false;
    for event in events {
        if event.kind == EventType::ToolCallPending && !pending_seen {
            let wait = serial::park_pause_interrupt(engine, call_id, Some(&event), "")?;
            sink.parked.push(wait);
            persist_snapshot(engine, cx).await?;
            pending_seen = true;
        }
        yield_event(engine, cx, event).await?;
    }
    if !pending_seen {
        let wait = serial::park_pause_interrupt(engine, call_id, None, "")?;
        sink.parked.push(wait);
        persist_snapshot(engine, cx).await?;
    }
    Ok(())
}

/// How a batch left the walk.
pub(super) struct BatchEnd {
    /// `self_verify_injected`.
    pub self_verify_injected: bool,
}

/// The walk over a gathered batch's results, in the order the model asked
/// (`:4374-4502`, `:4573-4656`): a held call parked, a call the wind-down
/// blocked answered as it is, every other one replayed, announced and put
/// in history; nothing after a call that ended the turn.
async fn place_results(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
    results: Vec<(&ToolCall, Drained)>,
    sink: &mut RoundSink<'_>,
    max_messages: &mut i64,
    batch_kind: &str,
) -> Result<BatchEnd, TurnError> {
    let config = engine.config();
    let mut end = BatchEnd {
        self_verify_injected: false,
    };
    let mut batch_drained = false;
    for (tool_call, (events, outcome)) in results {
        if batch_drained {
            forget_tool_name(engine, &tool_call.id);
            continue;
        }
        if outcome.external_call_required {
            // A call handed to an executor that went away: parked like a
            // held call, so its siblings keep their results and the host
            // hands this one over again later.
            flags.with(|f| f.approval_pending = true);
            park_deferred_hold(engine, cx, &tool_call.id, events, sink).await?;
            continue;
        }
        if outcome.approval_required {
            tracing::warn!(
                target: LOGGER,
                "DIAG query.{batch_kind}.approval_parked run={} tenant={} turn={} tool={} call_id={}",
                config.run_id,
                config.tenant_id,
                engine.turn_id(),
                tool_call.name,
                tool_call.id
            );
            flags.with(|f| f.approval_pending = true);
            park_deferred_hold(engine, cx, &tool_call.id, events, sink).await?;
            continue;
        }
        if crate::runtime::query::terminal::terminal_only_blocks(engine, tool_call) {
            for event in events {
                yield_event(engine, cx, event).await?;
            }
            apply_deferred_tool_history(engine, tool_call, &outcome, false)?;
            continue;
        }
        // Only the parallel batch says it replays a helper (`:4462`); the
        // delegation batch's walk (`:4625-4656`) replays without a line.
        if batch_kind == PARALLEL_BATCH {
            tracing::warn!(
                target: LOGGER,
                "DIAG query.parallel_batch.helper_replay run={} tenant={} turn={} tool={} call_id={} success={}",
                config.run_id,
                config.tenant_id,
                engine.turn_id(),
                tool_call.name,
                tool_call.id,
                if outcome.success { "True" } else { "False" }
            );
        }
        let adjusted = replay_dispatch_state(engine, cx, tool_call, outcome)?;
        for event in serial::rewrite_tool_result_events(events, &adjusted) {
            yield_event(engine, cx, event).await?;
        }
        let surface = crate::runtime::tool_deferral::observe_dispatched_tool(
            engine,
            cx,
            &tool_call.name,
            &tool_call.id,
            &adjusted,
        )?;
        for event in surface {
            yield_event(engine, cx, event).await?;
        }
        apply_deferred_tool_history(engine, tool_call, &adjusted, true)?;
        if !flags.snapshot().approval_pending
            && dispatch_outcome_is_terminal(engine, &tool_call.name, &adjusted)
        {
            if super::super::terminal::finalise_or_verify_first(engine, cx, flags).await? {
                *max_messages = (*max_messages).max(flags.snapshot().assistant_message_idx + 1);
                end.self_verify_injected = true;
            }
            batch_drained = true;
        }
    }
    persist_snapshot(engine, cx).await?;
    super::super::terminal::report_refused_tool_calls(engine, cx).await?;
    Ok(end)
}

/// The outcome of a branch as `gather` hands it back.
fn settled<T>(outcome: crate::exec::cancel::Settled<Result<T, TurnError>>) -> Result<T, TurnError> {
    match outcome {
        crate::exec::cancel::Settled::Done(result) => result,
        crate::exec::cancel::Settled::Cancelled => Err(TurnError::Cancelled),
    }
}

/// Two or more adjacent concurrent-safe calls (`query.py:4343-4507`).
pub(super) async fn dispatch_read_batch(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
    batch: &[ToolCall],
    sink: &mut RoundSink<'_>,
    max_messages: &mut i64,
) -> Result<BatchEnd, TurnError> {
    let state = engine.run_state();
    state.pull_from_host(cx)?;
    let result = read_batch_in_step(engine, cx, flags, batch, sink, max_messages).await;
    let pushed = state.push_to_host(cx);
    let result = result?;
    pushed?;
    Ok(result)
}

async fn read_batch_in_step(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
    batch: &[ToolCall],
    sink: &mut RoundSink<'_>,
    max_messages: &mut i64,
) -> Result<BatchEnd, TurnError> {
    let saved = engine.run_state().with(|d| d.transcript_state());
    record_batch_tool_intents(engine, cx, batch).await?;
    let branches: Vec<_> = batch
        .iter()
        .map(|tc| {
            Native::new(drain_deferred(
                engine.clone(),
                cx.fork(),
                tc.clone(),
                None,
                None,
                None,
            ))
        })
        .collect();
    // `return_exceptions=False`: the first branch to fail in time is the
    // batch's failure at once; the others are neither cancelled nor waited
    // for, they run on to their end.
    // They are the drive's to keep: tasks of the loop in the reference,
    // which go on beside the turn and after it.
    let left_running = cx.keeper();
    let gathered =
        match crate::exec::join::gather_fail_fast(cx.cancel(), &left_running, branches).await {
            Ok(gathered) => gathered,
            Err(crate::exec::join::GatherError::Cancelled) => return Err(TurnError::Cancelled),
            Err(crate::exec::join::GatherError::Failed { output, .. }) => {
                settled(output)?;
                unreachable!("a failed branch has an error for its output")
            }
        };
    let mut results = Vec::with_capacity(gathered.len());
    for (tool_call, outcome) in batch.iter().zip(gathered) {
        results.push((tool_call, settled(outcome)?));
    }
    engine
        .run_state()
        .with(|d| d.restore_transcript_state(&saved));
    let config = engine.config();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.parallel_batch.entered run={} tenant={} turn={} batch_size={} tools={}",
        config.run_id,
        config.tenant_id,
        engine.turn_id(),
        batch.len(),
        batch.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(",")
    );
    place_results(
        engine,
        cx,
        flags,
        results,
        sink,
        max_messages,
        PARALLEL_BATCH,
    )
    .await
}

/// `_resolve_subagent_tree_budget(engine)` (`query.py:7085`).
pub fn resolve_subagent_tree_budget(
    engine: &QueryEngine,
) -> Result<Arc<SubagentTreeBudget>, TurnError> {
    let rc = engine.rc();
    let allowances = RcAllowances::new(
        Some(rc.max_subagent_runs_per_tree),
        Some(rc.max_total_tokens_per_tree),
    );
    let budget = engine
        .run_state()
        .with(|d| d.ensure_subagent_tree_budget(rc.max_concurrent_subagents_per_tree, &allowances));
    budget
        .as_any_arc()
        .and_then(|any| any.downcast::<SubagentTreeBudget>().ok())
        .ok_or_else(|| {
            TurnError::unbuilt(
                AREA,
                "a subagent tree budget of the run state that is not the crate's SubagentTreeBudget",
            )
        })
}

/// `_synthesize_delegation_error_result(engine, tool_call, exc)` (`:7041`).
pub fn synthesize_delegation_error_result(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    class_name: &str,
    detail: &str,
) -> Drained {
    let detail = detail.trim();
    let mut message = format!("subagent dispatch failed: {class_name}");
    if !detail.is_empty() {
        let cut: String = detail.chars().take(500).collect();
        message = format!("{message}: {cut}");
    }
    let event = serial::error_result_event(engine, &tool_call.id, "execution", &message);
    let mut outcome = DispatchOutcome::new(tool_call.clone(), false, message, true);
    outcome.error_kind = Some(DispatchErrorKind::Execution);
    outcome.metadata = Some(Map::new());
    (vec![event], outcome)
}

/// Whether a child's error is an `Exception` of the host
/// (`isinstance(raw, Exception)`, `query.py:4623`), a part not built yet
/// left out: that one stays loud.
fn child_raised_exception(error: &TurnError) -> bool {
    match error {
        TurnError::Unbuilt { .. } => false,
        TurnError::Port(port) if port.is_unbuilt() => false,
        other => other.is_exception(),
    }
}

/// `_dispatch_subagent_under_semaphore(engine, tool_call, semaphore, budget,
/// dispatch_order=, dispatch_group=)` (`:7287`): the group's width first,
/// then one slot of the tree, released once the child returned.
async fn dispatch_subagent_under_semaphore(
    engine: QueryEngine,
    cx: CallCx,
    tool_call: ToolCall,
    group_width: Arc<SubagentTreeBudget>,
    budget: Arc<SubagentTreeBudget>,
    dispatch_order: usize,
    dispatch_group: String,
) -> Result<Drained, TurnError> {
    struct Width(Arc<SubagentTreeBudget>);
    impl Drop for Width {
        fn drop(&mut self) {
            self.0.release_slot();
        }
    }
    struct Slot(Arc<SharedSubagentTreePermit>);
    impl Drop for Slot {
        fn drop(&mut self) {
            self.0.release();
        }
    }
    group_width.acquire_slot().await;
    let _width = Width(group_width);
    budget.acquire_slot().await;
    let permit = SharedSubagentTreePermit::shared(budget.clone(), true);
    let _slot = Slot(permit.clone());
    let config = engine.config();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.subagent_tree_budget.charged run={} tenant={} group={} order={} capacity={} charged={} unlimited={}",
        config.run_id,
        config.tenant_id,
        dispatch_group,
        dispatch_order,
        budget.capacity(),
        budget.in_use(),
        if budget.unlimited() { "True" } else { "False" }
    );
    drain_deferred(
        engine,
        cx,
        tool_call,
        Some(dispatch_order),
        Some(dispatch_group),
        Some(permit),
    )
    .await
}

/// Two or more adjacent delegation calls (`query.py:4509-4660`).
pub(super) async fn dispatch_delegation_batch(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
    batch: &[ToolCall],
    concurrency_cap: i64,
    sink: &mut RoundSink<'_>,
    max_messages: &mut i64,
) -> Result<BatchEnd, TurnError> {
    let state = engine.run_state();
    state.pull_from_host(cx)?;
    let result = delegation_batch_in_step(
        engine,
        cx,
        flags,
        batch,
        concurrency_cap,
        sink,
        max_messages,
    )
    .await;
    let pushed = state.push_to_host(cx);
    let result = result?;
    pushed?;
    Ok(result)
}

async fn delegation_batch_in_step(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
    batch: &[ToolCall],
    concurrency_cap: i64,
    sink: &mut RoundSink<'_>,
    max_messages: &mut i64,
) -> Result<BatchEnd, TurnError> {
    let group_width = SubagentTreeBudget::shared(concurrency_cap, 0);
    let budget = resolve_subagent_tree_budget(engine)?;
    let tree_permit = delegation::resolve_subagent_tree_permit(engine)?;
    let saved = engine.run_state().with(|d| d.transcript_state());
    let dispatch_group = batch[0].id.clone();
    if let Some(permit) = &tree_permit {
        permit.release_while_waiting();
    }
    // Outside the `try` whose `finally` reacquires: a failed write of the
    // intents leaves the slot released, as the reference does.
    record_batch_tool_intents(engine, cx, batch).await?;
    let gathered = async {
        let branches: Vec<_> = batch
            .iter()
            .enumerate()
            .map(|(order, tc)| {
                Native::new(dispatch_subagent_under_semaphore(
                    engine.clone(),
                    cx.fork(),
                    tc.clone(),
                    group_width.clone(),
                    budget.clone(),
                    order,
                    dispatch_group.clone(),
                ))
            })
            .collect();
        crate::exec::join::gather(cx.cancel(), branches)
            .await
            .map_err(|_| TurnError::Cancelled)
    }
    .await;
    // `finally: await tree_permit.reacquire()`.
    if let Some(permit) = &tree_permit {
        delegation::reacquire_permit(cx, permit).await?;
    }
    let gathered = gathered?;
    engine
        .run_state()
        .with(|d| d.restore_transcript_state(&saved));
    let config = engine.config();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.parallel_subagents.entered run={} tenant={} turn={} batch_size={} cap={} tools={}",
        config.run_id,
        config.tenant_id,
        engine.turn_id(),
        batch.len(),
        concurrency_cap,
        batch.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(",")
    );
    // `return_exceptions=True`: a child that raised an `Exception` (any
    // error of the turn the host reads as one) answers with its own error;
    // anything else ends the batch, and so does a part not built yet.
    let mut results = Vec::with_capacity(gathered.len());
    for (tool_call, outcome) in batch.iter().zip(gathered) {
        match settled(outcome) {
            Ok(drained) => results.push((tool_call, drained)),
            Err(error) if child_raised_exception(&error) => {
                let raised = PortError::from(error).raised().clone();
                let class = raised
                    .classes()
                    .first()
                    .map(|c| c.rsplit('.').next().unwrap_or(c).to_owned())
                    .unwrap_or_else(|| "Exception".to_owned());
                tracing::warn!(
                    target: LOGGER,
                    "DIAG query.parallel_subagents.child_raised run={} tenant={} turn={} tool={} call_id={} error={}",
                    config.run_id,
                    config.tenant_id,
                    engine.turn_id(),
                    tool_call.name,
                    tool_call.id,
                    class
                );
                results.push((
                    tool_call,
                    synthesize_delegation_error_result(engine, tool_call, &class, raised.message()),
                ));
            }
            Err(other) => return Err(other),
        }
    }
    place_results(
        engine,
        cx,
        flags,
        results,
        sink,
        max_messages,
        "parallel_subagents",
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `isinstance(raw, Exception)` over the errors a child's drive ends
    /// with: a native error the host raises as `RuntimeError` or
    /// `ValueError` is one; a cancellation, a close, another
    /// `BaseException` and a part not built yet are not.
    #[test]
    fn a_child_error_the_host_reads_as_an_exception_answers_for_itself() {
        let exception = PortError::exception(["builtins.KeyError", "builtins.Exception"], "k");
        let base = PortError::Base(crate::ports::Raised::new(
            ["builtins.KeyboardInterrupt", "builtins.BaseException"],
            "",
        ));
        let unbuilt: PortError = TurnError::unbuilt(AREA, "a part").into();
        for (error, expected) in [
            (TurnError::Internal("ledger".into()), true),
            (TurnError::Port(exception), true),
            (TurnError::unbuilt(AREA, "a part"), false),
            (TurnError::Port(unbuilt), false),
            (TurnError::Port(base), false),
            (TurnError::Cancelled, false),
            (TurnError::Closed, false),
        ] {
            assert_eq!(child_raised_exception(&error), expected, "{error:?}");
        }
        let raised = PortError::from(TurnError::Internal("ledger".into()));
        assert_eq!(
            raised.raised().classes()[0].as_ref(),
            "builtins.RuntimeError"
        );
    }
}
