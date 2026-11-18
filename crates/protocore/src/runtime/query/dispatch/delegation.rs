// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: what a delegation
//! call costs the run tree - the delegation contract of the registered tool
//! (`_delegation_tool`, `_delegation_child_run_count`,
//! `_delegation_is_background`, `:6557-6640`), the tree's cumulative work
//! ledger (`_resolve_run_work_ledger`, `_run_work_delegation_refusal`,
//! `_run_work_refusal_text`, `_run_work_refusal_dispatch`,
//! `_charge_child_run_start`, `:7107-7275`) and this run's own tree permit
//! (`_resolve_subagent_tree_permit`, `:7276`).

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::contracts::run_state::SubagentTreePermitState;
use crate::contracts::types::ToolCall;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::tools::DelegationTool;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::query::turn_event;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::run_work_budget::{
    ChildRunGrant, RcAllowances, SUBAGENT_RUN_BUDGET_SHORT, SharedRunWorkLedger,
};
use crate::runtime::tool_dispatch::{
    DISPATCH_STRUCTURED_ERROR_METADATA_KEY, DispatchErrorKind, DispatchOutcome,
};

use super::AREA;

/// `STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY`.
const STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY: &str = "finalization_recommended";
/// `STRUCTURED_ERROR_REASON_KEY`.
const STRUCTURED_ERROR_REASON_KEY: &str = "reason";

/// `_delegation_tool(engine, tool_call)` (`query.py:6557`): the registered
/// tool behind the call when it answers the delegation contract.
pub fn delegation_tool(
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<Option<Arc<dyn DelegationTool>>, TurnError> {
    let Some(tool) = cx.ports().tools.get(cx, &tool_call.name)? else {
        return Ok(None);
    };
    Ok(tool.as_delegation(cx)?)
}

/// `except (TypeError, ValueError)` of the two contract questions.
fn reads_as_default(error: &PortError) -> bool {
    error.is_instance("builtins.TypeError") || error.is_instance("builtins.ValueError")
}

/// `_delegation_child_run_count(engine, tool_call)` (`query.py:6603`): how
/// many child runs one call starts, `1` unless the tool says more.
pub fn delegation_child_run_count(cx: &CallCx, tool_call: &ToolCall) -> Result<i64, TurnError> {
    let Some(tool) = delegation_tool(cx, tool_call)? else {
        return Ok(1);
    };
    match tool.child_run_count(cx, &tool_call.arguments) {
        Ok(count) => Ok(count.max(1)),
        Err(error) if reads_as_default(&error) => Ok(1),
        Err(error) => Err(error.into()),
    }
}

/// `_delegation_is_background(engine, tool_call)` (`query.py:6626`): a
/// tool that cannot answer is read as waiting.
pub fn delegation_is_background(cx: &CallCx, tool_call: &ToolCall) -> Result<bool, TurnError> {
    let Some(tool) = delegation_tool(cx, tool_call)? else {
        return Ok(false);
    };
    match tool.is_background_call(cx, &tool_call.arguments) {
        Ok(background) => Ok(background),
        Err(error) if reads_as_default(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// `_resolve_run_work_ledger(engine)` (`query.py:7107`): the tree's shared
/// ledger, minted onto the run state when it has none.
pub fn resolve_run_work_ledger(
    engine: &QueryEngine,
) -> Result<Arc<SharedRunWorkLedger>, TurnError> {
    let rc = engine.rc();
    let allowances = RcAllowances::new(
        Some(rc.max_subagent_runs_per_tree),
        Some(rc.max_total_tokens_per_tree),
    );
    let ledger = engine
        .run_state()
        .with(|d| d.ensure_run_work_ledger(&allowances));
    ledger
        .as_any_arc()
        .and_then(|any| any.downcast::<SharedRunWorkLedger>().ok())
        .ok_or_else(|| {
            TurnError::unbuilt(
                AREA,
                "a run-work ledger of the run state that is not the crate's RunWorkLedger",
            )
        })
}

/// `_run_work_refusal_text(engine, tool_call, reason)` (`query.py:7166`).
pub fn run_work_refusal_text(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    reason: &str,
) -> Result<String, TurnError> {
    let ledger = resolve_run_work_ledger(engine)?;
    let requested = delegation_child_run_count(cx, tool_call)?;
    let (summary, remaining) = ledger.with(|l| (l.spent_summary(), l.remaining_child_runs()));
    if reason == SUBAGENT_RUN_BUDGET_SHORT {
        return Ok(format!(
            "Delegation budget too small for this call ({reason}: {summary}). This call asked \
             to start {requested} child runs and the tree can still afford {remaining}. The \
             budget is cumulative over the whole run and does NOT refill. Re-issue this call \
             with at most {remaining} of the most important tasks, or finalize from what you \
             already have."
        ));
    }
    Ok(format!(
        "Delegation budget exhausted ({reason}: {summary}). This budget is cumulative over the \
         whole run and does NOT refill — no further delegation will be accepted, now or on any \
         later turn, and retrying this call will fail identically. Any subagents already \
         running will still return. Finalize your answer now from the results you already \
         have; if something is missing, say what is missing rather than delegating again."
    ))
}

/// `_run_work_delegation_refusal(engine, tool_call)` (`query.py:7140`):
/// `(message, reason)` for a delegation the tree cannot afford.
pub fn run_work_delegation_refusal(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<Option<(String, String)>, TurnError> {
    if !super::serial::tool_is_delegation(engine, cx, tool_call)? {
        return Ok(None);
    }
    let requested = delegation_child_run_count(cx, tool_call)?;
    let reason = resolve_run_work_ledger(engine)?
        .with(|l| l.delegation_refusal_reason(requested))
        .to_owned();
    if reason.is_empty() {
        return Ok(None);
    }
    let message = run_work_refusal_text(engine, cx, tool_call, &reason)?;
    Ok(Some((message, reason)))
}

/// `_run_work_refusal_dispatch(engine, tool_call, message, reason)`
/// (`query.py:7204`): the refused call's `TOOL_RESULT` and its outcome.
pub fn run_work_refusal_dispatch(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    message: &str,
    reason: &str,
) -> (TurnEvent, DispatchOutcome) {
    let Value::Object(payload) = json!({
        "tool_call_id": tool_call.id,
        "success": false,
        "is_error": true,
        "error": {"kind": "execution", "message": message},
        "content_blocks": [{"type": "text", "text": message}],
    }) else {
        unreachable!("a json! object")
    };
    let event = turn_event(engine, EventType::ToolResult, payload);
    let mut outcome = DispatchOutcome::new(tool_call.clone(), false, message, true);
    outcome.error_kind = Some(DispatchErrorKind::Execution);
    let mut structured = Map::new();
    structured.insert(
        STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY.into(),
        Value::Bool(true),
    );
    structured.insert(STRUCTURED_ERROR_REASON_KEY.into(), Value::from(reason));
    let mut metadata = Map::new();
    metadata.insert(
        DISPATCH_STRUCTURED_ERROR_METADATA_KEY.into(),
        Value::Object(structured),
    );
    outcome.metadata = Some(metadata);
    (event, outcome)
}

/// `_charge_run_work_tokens(engine, *, input_tokens, output_tokens)`
/// (`query.py:7124`): one call's usage folded into the tree's ledger, minted
/// if the run state has none.
pub fn charge_run_work_tokens(
    engine: &QueryEngine,
    input_tokens: i64,
    output_tokens: i64,
) -> Result<(), TurnError> {
    use crate::contracts::run_state::RunWorkLedgerState;
    resolve_run_work_ledger(engine)?.charge_tokens(input_tokens, output_tokens);
    Ok(())
}

/// `_charge_child_run_start(engine, tool_call)` (`query.py:7242`): charge
/// the ledger for the child runs a delegation call is about to start,
/// keyed on the call id; `None` for any other tool.
pub fn charge_child_run_start(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<Option<ChildRunGrant>, TurnError> {
    if !super::serial::tool_is_delegation(engine, cx, tool_call)? {
        return Ok(None);
    }
    let requested = delegation_child_run_count(cx, tool_call)?;
    let ledger = resolve_run_work_ledger(engine)?;
    Ok(Some(
        ledger.reserve_child_runs(requested, Some(&tool_call.id)),
    ))
}

/// `_resolve_subagent_tree_permit(engine)` (`query.py:7276`): this run's
/// own tree permit, `None` for a run dispatched under no budget. A permit
/// the host set that the crate cannot drive is not read as no permit: the
/// slot it holds would stay pinned across the join.
pub fn resolve_subagent_tree_permit(
    engine: &QueryEngine,
) -> Result<Option<Arc<dyn SubagentTreePermitState>>, TurnError> {
    let (host, native) = engine.run_state().with(|d| {
        (
            d.subagent_tree_permit.is_some(),
            d.subagent_tree_permit_native.clone(),
        )
    });
    match (host, native) {
        (_, Some(native)) => Ok(Some(native)),
        (false, None) => Ok(None),
        (true, None) => Err(TurnError::unbuilt(
            AREA,
            "a subagent tree permit that is not the crate's SubagentTreePermit",
        )),
    }
}

/// `await permit.reacquire()`: cancellable like the reference's await.
pub async fn reacquire_permit(
    cx: &CallCx,
    permit: &Arc<dyn SubagentTreePermitState>,
) -> Result<(), TurnError> {
    crate::exec::cancel::cancellable(cx.cancel(), permit.reacquire())
        .await
        .map_err(|_| TurnError::Cancelled)
}
