// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: how a turn ends.
//!
//! The turn's loop (`super::stream_one_assistant_message`) asks here
//! whether the request is a forced terminal one (`_forced_terminal.
//! request_mode`, `query.py:3800`, `:3841`), what such a request admits
//! (`_drop_calls_a_forced_turn_does_not_admit`, `:9738`), and whether a
//! terminal tool result closes the run or earns one corrective turn first
//! (`_finalise_or_verify_first`, `:1078`). The primitives of the core's turn
//! policies that are the end of a run - the wind-down (`_enter_soft_stop`,
//! `_soft_stop_turn_budget`), the finish on a preserved answer - are made
//! here, one factory each.
//!
//! The host's `pre_terminal_self_verify_trigger` takes the engine object, so
//! the binding makes the call (`QueryEngineConfig::pre_terminal_self_verify_call`);
//! a trigger without that call is a loud `Unbuilt` at the terminal result
//! instead of a silent finish.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::contracts::turn_policy::TurnFlagsCell;
use crate::contracts::types::{
    ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
    SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY, SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    TERMINAL_TOOL_METADATA_KEY, ToolCall,
};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::forced_terminal;
use crate::runtime::loop_state::LoopState;
use crate::runtime::query_engine::history::this_run_messages;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::result_eviction::tool_names_by_call_id;
use crate::runtime::soft_stop;
use crate::runtime::stale_result_trim::py_strip;
use crate::runtime::turn_policies::provider_failure::PreservedAnswerFinish;
use crate::runtime::turn_policies::run_ceilings::{WindDownBudget, WindDownEntry};
use crate::runtime::turn_policies::{PolicyStop, RunPredicate};

const AREA: &str = "terminal";

/// Logger of the reference's module (`protocore.runtime.query`).
pub const LOGGER: &str = "protocore.runtime.query";

/// The legacy namespace prefix a tool name may carry (`_strip_tool_name_prefix`).
pub const TOOL_NAME_PREFIX: &str = "tool:";

/// `_strip_tool_name_prefix(name)` (`query.py:8339`).
pub fn strip_tool_name_prefix(name: &str) -> &str {
    name.strip_prefix(TOOL_NAME_PREFIX).unwrap_or(name)
}

/// `_is_terminal_tool_name(name, terminal_tool)` (`query.py:8351`): exact
/// after the prefix is stripped.
pub fn is_terminal_tool_name(name: &str, terminal_tool: &str) -> bool {
    strip_tool_name_prefix(name) == terminal_tool
}

/// `_resolved_terminal_tool_name(engine)` (`query.py:7733`).
pub fn resolved_terminal_tool_name(engine: &QueryEngine) -> Option<String> {
    engine
        .config()
        .expected_terminal_tool
        .clone()
        .filter(|t| !t.is_empty())
}

/// `_forced_terminal.request_mode(engine) is not None` (`query.py:3800`,
/// `:3841`): whether the request about to be (or just) streamed is a forced
/// terminal one.
pub fn forcing_this_request(engine: &QueryEngine) -> Result<bool, TurnError> {
    Ok(forced_terminal::request_mode(engine).is_some())
}

/// `_forced_terminal_admits(engine, tool_name)` (`query.py:9724`).
pub fn forced_terminal_admits(engine: &QueryEngine, tool_name: &str) -> bool {
    match forced_terminal::request_mode(engine).as_deref() {
        None | Some(forced_terminal::MODE_ANY_TOOL) => true,
        Some(_) => is_terminal_tool_name(
            tool_name,
            &resolved_terminal_tool_name(engine).unwrap_or_default(),
        ),
    }
}

/// `_drop_calls_a_forced_turn_does_not_admit(engine, tool_calls)`
/// (`query.py:9738`): what a forced turn returns beyond its mode is dropped
/// before it is recorded or run.
pub fn drop_calls_a_forced_turn_does_not_admit(
    engine: &QueryEngine,
    tool_calls: Vec<ToolCall>,
) -> Result<Vec<ToolCall>, TurnError> {
    let total = tool_calls.len();
    let (kept, dropped): (Vec<ToolCall>, Vec<ToolCall>) = tool_calls
        .into_iter()
        .partition(|call| forced_terminal_admits(engine, &call.name));
    if kept.len() != total {
        let mode = forced_terminal::request_mode(engine);
        let names: Vec<&str> = dropped.iter().map(|c| c.name.as_str()).collect();
        tracing::warn!(
            target: LOGGER,
            "DIAG forced_terminal.dropped_calls run={} mode={} dropped={}",
            engine.config().run_id,
            mode.as_deref().unwrap_or("None"),
            names.join(","),
        );
    }
    Ok(kept)
}

/// `config.pre_terminal_self_verify_trigger(engine)` (`query.py:8073`) as
/// the crate calls it: a synchronous call of the host's callable with the
/// engine, `Ok(None)` when it returned `None` (or nothing a `str` can be
/// made of), `Ok(Some(text))` otherwise - an empty `text` declines, as the
/// pin's `if not corrective`. An exception of the trigger is the `Err`.
pub type SelfVerifyTrigger =
    Arc<dyn Fn(&CallCx) -> Result<Option<String>, PortError> + Send + Sync>;

/// The self-verify latch and counter the reference keeps on the engine
/// (`_pre_terminal_self_verify_used`, `_self_verify_extra_turns_used`,
/// `query_engine.py:1477-1478`), the engine's slot of this module. The
/// counter is shared with the pre-dispatch terminal verify, which debits it
/// too.
///
/// The pre-dispatch verify's own latch and the preserved terminal candidate
/// live here too (`_pre_dispatch_terminal_verify_used`,
/// `_terminal_candidate`, `_terminal_candidate_reveto_used`,
/// `query_engine.py:1488-1499`): none of them is in
/// `_REARM_PRESERVED_ATTRS`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelfVerifyState {
    /// Whether the one self-verify turn was used.
    pub used: bool,
    /// How many extra turns self-verification used.
    pub extra_turns_used: i64,
    /// `_pre_dispatch_terminal_verify_used`.
    pub pre_dispatch_used: bool,
    /// `_terminal_candidate`: the first substantive draft a veto withheld.
    pub candidate: Option<Map<String, Value>>,
    /// `_terminal_candidate_reveto_used`.
    pub candidate_reveto_used: bool,
}

pub use crate::runtime::query_engine::config::PreDispatchVerifyTrigger;

/// `_maybe_inject_pre_terminal_self_verify(engine)` (`query.py:8038`):
/// `true` when the one corrective turn went in (and the snapshot was
/// persisted).
pub async fn maybe_inject_pre_terminal_self_verify(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<bool, TurnError> {
    let config = engine.config();
    let rc = &config.rc;
    if !rc.pre_terminal_self_verify_enabled {
        return Ok(false);
    }
    let state = engine
        .slots()
        .with_unwitnessed(|s: &mut SelfVerifyState| s.clone());
    if state.used || state.extra_turns_used >= rc.pre_terminal_self_verify_max_extra_turns {
        return Ok(false);
    }
    if config.pre_terminal_self_verify_trigger.is_none() {
        return Ok(false);
    }
    let Some(trigger) = config.pre_terminal_self_verify_call.clone() else {
        return Err(TurnError::unbuilt(
            AREA,
            "pre_terminal_self_verify_trigger of a host whose binding made no call of it",
        ));
    };
    let corrective = match trigger(cx) {
        Ok(corrective) => corrective,
        Err(error) => {
            // A cancellation (a `BaseException`) is not the trigger failing,
            // nor is an `UnbuiltError`: a part not built.
            let error = error.swallow_unless_unbuilt()?;
            // `query.py:8075-8081`: never break finalise.
            tracing::warn!(
                target: LOGGER,
                "DIAG query.pre_terminal_self_verify.trigger_failed run={} error={}",
                config.run_id,
                error.raised().message(),
            );
            return Ok(false);
        }
    };
    let Some(corrective) = corrective.filter(|text| !text.is_empty()) else {
        return Ok(false);
    };
    engine.slots().with_unwitnessed(|s: &mut SelfVerifyState| {
        s.used = true;
        s.extra_turns_used += 1;
    });
    let mut message = Message::text_message(MessageRole::User, corrective);
    message.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
        Value::from(SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY),
    );
    engine.set_history(engine.history().pushed(message));
    super::persist_snapshot(engine, cx).await?;
    tracing::warn!(
        target: LOGGER,
        "DIAG query.pre_terminal_self_verify.injected run={} tenant={} turn={}",
        config.run_id,
        config.tenant_id,
        engine.turn_id(),
    );
    Ok(true)
}

/// `_finalise_or_verify_first(engine, flags)` (`query.py:1078`): `true`
/// when a bounded corrective turn went in before the terminal result closes
/// the run; otherwise `flags.terminal_tool_completed` is set.
pub async fn finalise_or_verify_first(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
) -> Result<bool, TurnError> {
    if maybe_inject_pre_terminal_self_verify(engine, cx).await? {
        return Ok(true);
    }
    flags.with(|f| f.terminal_tool_completed = true);
    Ok(false)
}

/// `if self.is_terminal: soft_stop.leave(self)` of `driving_turn`'s
/// `finally` (`query_engine.py:2140-2151`).
pub fn soft_stop_leave(engine: &QueryEngine) -> Result<(), TurnError> {
    soft_stop::leave(engine);
    Ok(())
}

/// `_soft_stop.finalize(engine)` of `_emit_voluntary_completion`
/// (`query.py:1047`): the `soft_stop_finalized` state change of a run that
/// finished during a wind-down.
pub fn soft_stop_finalize(engine: &QueryEngine) -> Result<Option<TurnEvent>, PortError> {
    Ok(soft_stop::finalize(engine))
}

/// `_enter_soft_stop(engine, *, cause, detail, failure)` (`query.py:346`):
/// the wind-down's one entry. No events when it is disabled or already
/// running (the caller then takes its own terminal path).
pub fn enter_soft_stop(engine: &QueryEngine) -> WindDownEntry {
    let engine = engine.clone();
    Arc::new(move |_, _, cause, detail, failure| {
        if !soft_stop::is_enabled(&engine.rc()) || soft_stop::is_armed(&engine) {
            return Ok(Vec::new());
        }
        let events = soft_stop::enter(&engine, cause, detail.unwrap_or(""), failure.cloned())
            .map_err(|e| {
                PortError::exception(["builtins.ValueError", "builtins.Exception"], e.to_string())
            })?;
        if !events.is_empty() {
            // `engine._terminal_only_active = True` (`query.py:379`).
            engine.with_state_host(|s| s.terminal_only_active = true);
        }
        Ok(events)
    })
}

/// `_soft_stop_turn_budget(engine, assistant_message_idx)` (`query.py:383`).
pub fn soft_stop_turn_budget(engine: &QueryEngine) -> WindDownBudget {
    let engine = engine.clone();
    Arc::new(move |_, _, assistant_message_idx| {
        Ok(wind_down_turn_budget(&engine, assistant_message_idx))
    })
}

/// The turns the wind-down gets, counted from `assistant_message_idx`
/// (`_soft_stop_turn_budget`, `query.py:383`).
pub fn wind_down_turn_budget(engine: &QueryEngine, assistant_message_idx: i64) -> i64 {
    assistant_message_idx + engine.rc().soft_stop_max_turns
}

fn state_change(run_id: &str, from: LoopState, to: LoopState, reason: &str) -> TurnEvent {
    let mut payload = Map::new();
    payload.insert("from".into(), Value::from(from.as_str()));
    payload.insert("to".into(), Value::from(to.as_str()));
    payload.insert("reason".into(), Value::from(reason));
    TurnEvent::new(EventType::StateChanged, run_id, payload)
}

/// `_complete_run_on_preserved_answer(engine, *, reason)` (`query.py:8522`):
/// a `state_changed` naming the reason, an `end_turn` `message_stop`, then
/// `COMPLETED`.
pub fn complete_run_on_preserved_answer(engine: &QueryEngine) -> PreservedAnswerFinish {
    let engine = engine.clone();
    Arc::new(move |cx, turn, reason, out| {
        let run_id = engine.config().run_id.clone();
        let reason = reason.to_string();
        Box::pin(async move {
            let from = turn.state(cx).map_err(PolicyStop::Port)?;
            out.emit(state_change(&run_id, from, from, &reason))
                .await
                .map_err(PolicyStop::from)?;
            let usage = turn.total_usage(cx).map_err(PolicyStop::Port)?;
            let mut payload = Map::new();
            payload.insert(
                "turn_id".into(),
                Value::from(turn.turn_id(cx).map_err(PolicyStop::Port)?),
            );
            payload.insert("stop_reason".into(), Value::from("end_turn"));
            payload.insert("tokens_used".into(), super::tokens_used_payload(&usage));
            payload.insert(
                "cache_hit_rate".into(),
                json!(usage.this_turn_cache_hit_rate()),
            );
            out.emit(TurnEvent::new(EventType::MessageStop, run_id, payload))
                .await
                .map_err(PolicyStop::from)?;
            turn.transition_to(cx, LoopState::Completed)
                .map_err(PolicyStop::Port)?;
            Ok(())
        })
    })
}

/// `_forced_terminal.request_mode(engine) is not None` as the policies'
/// `forcing_terminal_call` predicate.
pub fn forcing_terminal_call(engine: &QueryEngine) -> RunPredicate {
    let engine = engine.clone();
    Arc::new(move |_, _| forcing_this_request(&engine).map_err(PortError::from))
}

/// `_ANSWER_REFUSAL_KINDS` (`query.py:8405`).
pub const ANSWER_REFUSAL_KINDS: [&str; 2] = [
    SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
];

/// `_refuses_answer(message)` (`query.py:8413`).
pub fn refuses_answer(message: &Message) -> bool {
    message.role == MessageRole::User
        && message
            .metadata
            .get(SYNTHETIC_RECOVERY_METADATA_KEY)
            .and_then(Value::as_str)
            .is_some_and(|kind| ANSWER_REFUSAL_KINDS.contains(&kind))
}

/// `_is_non_terminal_tool_activity(block, terminal_tool, call_names)`
/// (`query.py:8363`).
pub fn is_non_terminal_tool_activity(
    block: &ContentBlock,
    terminal_tool: &str,
    call_names: &std::collections::HashMap<&str, &str>,
) -> bool {
    match block {
        ContentBlock::ToolUse(call) => !is_terminal_tool_name(&call.name, terminal_tool),
        ContentBlock::ToolResult(result) => {
            let named = result
                .metadata
                .get("tool_name")
                .and_then(Value::as_str)
                .or_else(|| call_names.get(result.tool_call_id.as_str()).copied());
            match named {
                Some(name) => !is_terminal_tool_name(name, terminal_tool),
                None => result.metadata.get(TERMINAL_TOOL_METADATA_KEY) != Some(&Value::Bool(true)),
            }
        }
        _ => false,
    }
}

/// `_has_visible_assistant_prose_after_work(engine, terminal_tool,
/// min_chars)` (`query.py:8422`) with the arguments its caller passes
/// (`:8515`): the resolved terminal tool and `finalize_prose_gate_min_chars`.
pub fn has_visible_assistant_prose_after_work(engine: &QueryEngine) -> Result<bool, PortError> {
    let terminal_tool = resolved_terminal_tool_name(engine).unwrap_or_default();
    let min_chars = engine.rc().finalize_prose_gate_min_chars;
    Ok(prose_after_work(
        &engine.history(),
        &terminal_tool,
        min_chars,
    ))
}

/// The body of `_has_visible_assistant_prose_after_work` over a history,
/// read from the run's activity kept with the history ([`RunActivity`]).
pub fn prose_after_work(
    history: &crate::ports::history::HistorySnapshot,
    terminal_tool: &str,
    min_chars: i64,
) -> bool {
    history.fact(|run: &RunActivity| run.prose_after_work(terminal_tool, min_chars))
}

/// [`prose_after_work`] by a pass over the whole history, as the reference
/// makes it: what the kept activity is checked against.
#[doc(hidden)]
pub fn prose_after_work_by_pass(
    history: &crate::ports::history::HistorySnapshot,
    terminal_tool: &str,
    min_chars: i64,
) -> bool {
    let floor = usize::try_from(min_chars.max(1)).unwrap_or(usize::MAX);
    let run_messages: Vec<&Message> = this_run_messages(history).collect();
    let call_names = tool_names_by_call_id(run_messages.iter().copied());
    let mut last_work_pos: i64 = -1;
    let mut latest_prose_pos: i64 = -1;
    let mut pos: i64 = 0;
    for message in &run_messages {
        if refuses_answer(message) {
            last_work_pos = pos;
        }
        let partial = message.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
            == Some(&Value::Bool(true));
        for block in &message.content_blocks {
            if is_non_terminal_tool_activity(block, terminal_tool, &call_names) {
                last_work_pos = pos;
            }
            if message.role == MessageRole::Assistant
                && !partial
                && let ContentBlock::Text(text) = block
                && py_strip(&text.text).chars().count() >= floor
            {
                latest_prose_pos = pos;
            }
            pos += 1;
        }
    }
    latest_prose_pos > last_work_pos
}

// ------------------------------------------------------- the forced-tool slot

/// What the forced-tool slot of one request came to (`query.py:5057-5205`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ForcedToolSlot {
    /// `forced_tool_choice`: the one tool the request names.
    pub forced_tool_choice: Option<String>,
    /// `tool_choice_required`: any tool call, none named.
    pub tool_choice_required: bool,
    /// `forced_terminal_mode`: the forced terminal mode the slot was read in
    /// (`None` when a precondition holds the slot or nothing is forced).
    pub forced_terminal_mode: Option<String>,
}

/// `_terminal_only_enforced(engine)` (`query.py:10404`): armed by the
/// wind-down's withdrawal and by nothing else.
pub fn terminal_only_enforced(engine: &QueryEngine) -> bool {
    soft_stop::tools_withdrawn(engine)
}

/// `_terminal_only_blocks(engine, tool_call)` (`query.py:10556`): a call is
/// refused while the wind-down has withdrawn the tool surface, the run has
/// not answered through its terminal tool and the tool is not on the surface
/// the wind-down kept (`soft_stop.terminal_surface`). It reads the wind-down
/// itself and not the per-turn latch, which every `run()` entry clears: a run
/// continued after its wind-down began is refused the same way. A run with no
/// terminal tool keeps no tool at all, so every call is refused.
pub fn terminal_only_blocks(engine: &QueryEngine, tool_call: &ToolCall) -> bool {
    if !terminal_only_enforced(engine) {
        return false;
    }
    let config = engine.config();
    if history_has_terminal_tool_result(&engine.history(), config.expected_terminal_tool.as_deref())
    {
        return false;
    }
    !soft_stop::terminal_surface(engine).contains(&tool_call.name)
}

/// `_count_refused_tool_call(engine, tool_call)` (`query.py:10587`): note a
/// call the wind-down refused, to be reported once its snapshot is out. The
/// refusal runs without the dispatcher, which is where a failed call is
/// counted as a tool error - and this is not one: the tool was withdrawn, it
/// did not fail. So the call goes into its own tally, never into the tool
/// error count, the repeated-error breaker or the error streak.
pub fn count_refused_tool_call(engine: &QueryEngine, tool_call: &ToolCall) {
    soft_stop::record_refusal(engine, &tool_call.id);
}

/// `await _report_refused_tool_calls(engine)` (`query.py:10602`): hand the
/// calls refused since the last report to the host's counter.
pub async fn report_refused_tool_calls(engine: &QueryEngine, cx: &CallCx) -> Result<(), PortError> {
    soft_stop::report_refusals(engine, cx).await
}

/// `_terminal_only_error_message(engine, blocked_tool_name)`
/// (`query.py:10606`): the refusal the model reads. With a terminal tool it
/// names the blocked tool and that tool; without one it says the run is
/// finishing and the answer is to be written now. The reason is the bound the
/// run actually reached, read off the wind-down's own cause, and every text
/// is a run constant.
pub fn terminal_only_error_message(engine: &QueryEngine, blocked_tool_name: &str) -> String {
    soft_stop::refusal_message(
        engine,
        blocked_tool_name,
        resolved_terminal_tool_name(engine).as_deref(),
    )
}

/// The forced-tool slot of a request (`query.py:5057-5205`): a run-level
/// tool precondition, then a delivered answer's owed terminal call, then
/// the convergence driver's hint, then the read-back gate; each may only
/// name a tool `advertised` (this request's surface) carries. The
/// `pending_reads_released` state change of an exhausted read-back goes to
/// the turn's stream here, where the reference yields it.
pub async fn choose_forced_tool_slot(
    engine: &QueryEngine,
    cx: &CallCx,
    advertised: &[String],
) -> Result<ForcedToolSlot, TurnError> {
    use crate::runtime::{longfile_convergence, pending_reads, run_tool_preconditions};
    let offers = |name: &str| advertised.iter().any(|t| t == name);
    let mut slot = ForcedToolSlot::default();
    // `query.py:5086`.
    let precondition_tool = run_tool_preconditions::outstanding_tool(engine)?;
    // `query.py:5091-5093`.
    slot.forced_terminal_mode = if precondition_tool.is_none() {
        forced_terminal::request_mode(engine)
    } else {
        None
    };
    if let Some(mode) = slot.forced_terminal_mode.clone() {
        // `query.py:5095-5124`.
        let terminal_tool = resolved_terminal_tool_name(engine).unwrap_or_default();
        let advertised_terminal = advertised
            .iter()
            .find(|name| is_terminal_tool_name(name, &terminal_tool));
        if let Some(name) = advertised_terminal {
            if mode == forced_terminal::MODE_TERMINAL {
                slot.forced_tool_choice = Some(name.clone());
            } else {
                slot.tool_choice_required = true;
            }
        } else {
            forced_terminal::spend_all(engine);
            forced_terminal::set_request_mode(engine, Some(forced_terminal::MODE_TERMINAL))
                .map_err(|e| TurnError::Internal(e.to_string()))?;
            tracing::warn!(
                target: LOGGER,
                "DIAG forced_terminal.not_advertised run={} tool={}",
                engine.config().run_id,
                terminal_tool,
            );
        }
    } else if let Some(tool) = precondition_tool {
        // `query.py:5125-5140`: an unforceable precondition is charged as a
        // spent attempt.
        if offers(&tool) {
            slot.forced_tool_choice = Some(tool);
            run_tool_preconditions::charge_attempt(engine, None)?;
        } else {
            let error = format!(
                "{tool} was not advertised on this turn's tool surface, so it could not be forced"
            );
            run_tool_preconditions::charge_attempt(engine, Some(&error))?;
        }
    } else {
        // `query.py:5141-5163`: the convergence hint, peeked and taken only
        // when the surface offers the tool.
        let hint = longfile_convergence::with_state(engine, |state, _, _| {
            state.peek_force_next_tool().map(str::to_string)
        });
        if let Some(tool) = hint.filter(|tool| offers(tool)) {
            longfile_convergence::with_state(engine, |state, _, _| {
                state.take_force_next_tool();
            });
            slot.forced_tool_choice = Some(tool);
        } else {
            // `query.py:5164-5205`: the read-back gate.
            let released =
                pending_reads::with_state(engine, |state, pcx| state.release_exhausted(pcx));
            if !released.is_empty() {
                let state = engine.state();
                super::yield_event(
                    engine,
                    cx,
                    state_change(
                        &engine.config().run_id,
                        state,
                        state,
                        "pending_reads_released",
                    ),
                )
                .await?;
            }
            let readback =
                pending_reads::with_state(engine, |state, pcx| state.peek_forced_tool(pcx));
            if let Some(tool) = readback {
                if terminal_only_enforced(engine) {
                    pending_reads::with_state(engine, |state, pcx| {
                        state.note_not_forced(pcx, "terminal_only_enforced")
                    });
                } else if !offers(&tool) {
                    pending_reads::with_state(engine, |state, pcx| {
                        state.note_not_forced(pcx, "tool_not_on_surface")
                    });
                } else {
                    pending_reads::with_state(engine, |state, pcx| {
                        state.charge_forced_attempt(pcx)
                    });
                    slot.forced_tool_choice = Some(tool);
                }
            }
        }
    }
    Ok(slot)
}

/// `thinking_enabled=` of the request (`query.py:5242-5247`): a forced
/// terminal request does not think unless the rc says it may.
pub fn request_thinking_enabled(engine: &QueryEngine, slot: &ForcedToolSlot) -> bool {
    if slot.forced_terminal_mode.is_some() && !engine.rc().terminal_tool_forced_thinking_enabled {
        return false;
    }
    engine.effective_thinking_enabled()
}

/// `_apply_terminal_synthesis_output_reserve(engine, max_output_tokens,
/// output_cap)` (`query.py:7879`): on the forced-final turn (the
/// terminal-only latch, or the deadline reached) the output budget is at
/// least the rc's reserve, never above the global cap.
pub fn apply_terminal_synthesis_output_reserve(
    engine: &QueryEngine,
    max_output_tokens: i64,
    output_cap: i64,
) -> i64 {
    let reserve = engine.rc().terminal_synthesis_output_reserve_tokens;
    if reserve <= 0 {
        return max_output_tokens;
    }
    if !(engine.with_state_host(|s| s.terminal_only_active)
        || super::recovery::terminal_deadline_reached(engine))
    {
        return max_output_tokens;
    }
    max_output_tokens.max(reserve.min(output_cap))
}

// ------------------------------------------- the gates of a terminal dispatch

/// `_TERMINAL_ANSWER_REFS_KEY` / `_TERMINAL_ANSWER_REFS_LEGACY_ALIAS`
/// (`query.py:1671-1672`).
pub const TERMINAL_ANSWER_REFS_KEYS: [&str; 2] = ["refs", "sources"];

/// `_TERMINAL_CANDIDATE_REVETO_FALLBACK` (`query.py:8125`).
pub const TERMINAL_CANDIDATE_REVETO_FALLBACK: &str = "Your previous answer was withheld and this \
replacement is empty or much shorter than the answer you had already drafted. Do not shorten or \
drop your answer — re-send your full answer.";

fn self_verify_state(engine: &QueryEngine) -> SelfVerifyState {
    engine
        .slots()
        .with_unwitnessed(|s: &mut SelfVerifyState| s.clone())
}

fn update_self_verify<R>(engine: &QueryEngine, f: impl FnOnce(&mut SelfVerifyState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

/// The prose gate's latches as the engine state holds them.
pub fn prose_gate_latches(engine: &QueryEngine) -> ProseGateLatches {
    engine.with_state_host(|s| ProseGateLatches {
        used: s.finalize_prose_gate_used,
        pointer_attempts: s.pointer_answer_repair_attempts,
    })
}

/// `_finalize_prose_gate_applies(engine, tool_call)` (`query.py:8861`).
pub fn finalize_prose_gate_applies(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<bool, TurnError> {
    let config = engine.config();
    let rc = &config.rc;
    if !rc.finalize_prose_gate_enabled {
        return Ok(false);
    }
    let Some(terminal_tool) = resolved_terminal_tool_name(engine) else {
        return Ok(false);
    };
    if tool_call.name != terminal_tool {
        return Ok(false);
    }
    if terminal_tool_carries_answer_field(engine, cx, &terminal_tool)? {
        return Ok(false);
    }
    let history = engine.history();
    let latches = prose_gate_latches(engine);
    if prose_after_work(&history, &terminal_tool, rc.finalize_prose_gate_min_chars) {
        if pointer_answer_repair_budget_spent(rc, latches) {
            return Ok(false);
        }
        return Ok(pointer_answer_evidence(&history, &config).is_some());
    }
    Ok(!latches.used)
}

/// `_release_pointer_answer_repair(engine)` (`query.py:9374`): say, once,
/// that the run finishes on an answer the pointer refusal rejected.
pub fn release_pointer_answer_repair(engine: &QueryEngine) {
    let latches = prose_gate_latches(engine);
    let config = engine.config();
    if latches.pointer_attempts == 0
        || engine.with_state_host(|s| s.pointer_answer_repair_released)
        || !pointer_answer_repair_budget_spent(&config.rc, latches)
    {
        return;
    }
    let Some((path, answer_chars, written_chars)) =
        pointer_answer_evidence(&engine.history(), &config)
    else {
        return;
    };
    engine.with_state_host(|s| s.pointer_answer_repair_released = true);
    tracing::warn!(
        target: LOGGER,
        "DIAG query.finalize_prose_gate.pointer_answer_budget_spent run={} tenant={} turn={} \
         attempts={}/{} answer_chars={} written_chars={} path={}",
        config.run_id,
        config.tenant_id,
        engine.turn_id(),
        latches.pointer_attempts,
        config.rc.finalize_prose_gate_pointer_max_repair_attempts,
        answer_chars,
        written_chars,
        path
    );
}

/// `_terminal_candidate_message(tool_call)` (`query.py:8130`).
pub fn terminal_candidate_message(tool_call: &ToolCall) -> String {
    match tool_call.arguments.get("message") {
        Some(Value::String(message)) => py_strip(message).to_string(),
        _ => String::new(),
    }
}

/// `_terminal_candidate_snapshot_args(tool_call)` (`query.py:8148`).
pub fn terminal_candidate_snapshot_args(tool_call: &ToolCall) -> Map<String, Value> {
    tool_call.arguments.clone()
}

/// `_terminal_candidate_hash(message)` (`query.py:8163`).
pub fn terminal_candidate_hash(message: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(message.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn candidate_is_substantive(candidate: Option<&Map<String, Value>>) -> bool {
    candidate
        .and_then(|c| c.get("substantive"))
        .is_some_and(json_truthy)
}

/// `_resolve_terminal_candidate_corrective(engine, tool_call, corrective)`
/// (`query.py:8168`): keep the first substantive draft a veto withheld, and
/// re-veto once a repair that regresses from it.
pub fn resolve_terminal_candidate_corrective(
    engine: &QueryEngine,
    tool_call: &ToolCall,
    corrective: Option<String>,
) -> Option<String> {
    let config = engine.config();
    let rc = &config.rc;
    if !rc.terminal_candidate_preserve_enabled {
        return corrective;
    }
    let message = terminal_candidate_message(tool_call);
    let chars = message.chars().count();
    let min_chars = rc.terminal_answer_min_message_chars.max(0);
    let substantive_floor = min_chars.max(1);
    let is_substantive = i64::try_from(chars).unwrap_or(i64::MAX) >= substantive_floor;
    let state = self_verify_state(engine);
    let vetoes = corrective.as_deref().is_some_and(|text| !text.is_empty());
    if candidate_is_substantive(state.candidate.as_ref()) {
        let saved_chars = state
            .candidate
            .as_ref()
            .and_then(|c| c.get("message_chars"))
            .map_or_else(|| "None".to_string(), py_value_str);
        let regressed = message.is_empty()
            || (min_chars > 0 && i64::try_from(chars).unwrap_or(i64::MAX) < min_chars);
        if !regressed {
            return corrective;
        }
        if !state.candidate_reveto_used {
            update_self_verify(engine, |s| s.candidate_reveto_used = true);
            tracing::warn!(
                target: LOGGER,
                "DIAG terminal_candidate.regressed run={} tenant={} action=reveto saved_chars={} \
                 new_chars={}",
                config.run_id,
                config.tenant_id,
                saved_chars,
                chars,
            );
            return Some(
                corrective
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| TERMINAL_CANDIDATE_REVETO_FALLBACK.to_string()),
            );
        }
        tracing::warn!(
            target: LOGGER,
            "DIAG terminal_candidate.regressed run={} tenant={} action=allow saved_chars={} \
             new_chars={}",
            config.run_id,
            config.tenant_id,
            saved_chars,
            chars,
        );
        return None;
    }
    if vetoes && is_substantive {
        let hash = terminal_candidate_hash(&message);
        let mut candidate = Map::new();
        candidate.insert("tool".into(), Value::from(tool_call.name.clone()));
        candidate.insert(
            "args".into(),
            Value::Object(terminal_candidate_snapshot_args(tool_call)),
        );
        candidate.insert(
            "veto_reason".into(),
            Value::from("pre_dispatch_terminal_verify"),
        );
        candidate.insert("candidate_hash".into(), Value::from(hash.clone()));
        candidate.insert("message_chars".into(), Value::from(chars));
        candidate.insert("substantive".into(), Value::Bool(true));
        update_self_verify(engine, |s| s.candidate = Some(candidate));
        tracing::warn!(
            target: LOGGER,
            "DIAG terminal_candidate.preserved run={} tenant={} chars={} hash={}",
            config.run_id,
            config.tenant_id,
            chars,
            hash,
        );
    }
    corrective
}

/// `str(value)` of a JSON value, for a log line.
fn py_value_str(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        other => crate::json_utils::marker::text(other),
    }
}

/// `_terminal_candidate_repair_applies(engine, tool_call)` (`query.py:8282`).
pub fn terminal_candidate_repair_applies(engine: &QueryEngine, tool_call: &ToolCall) -> bool {
    let config = engine.config();
    if !config.rc.terminal_candidate_preserve_enabled {
        return false;
    }
    if config.expected_terminal_tool.as_deref() != Some(tool_call.name.as_str()) {
        return false;
    }
    candidate_is_substantive(self_verify_state(engine).candidate.as_ref())
}

/// `_count_terminal_answer_cited_refs(tool_call)` (`query.py:9452`).
pub fn count_terminal_answer_cited_refs(tool_call: &ToolCall) -> usize {
    for key in TERMINAL_ANSWER_REFS_KEYS {
        if let Some(Value::Array(items)) = tool_call.arguments.get(key) {
            let count = items
                .iter()
                .filter(|item| item.as_str().is_some_and(|s| !py_strip(s).is_empty()))
                .count();
            if count > 0 {
                return count;
            }
        }
    }
    0
}

/// `_pre_dispatch_terminal_verify_applies(engine, tool_call)` (`query.py:9476`).
pub fn pre_dispatch_terminal_verify_applies(engine: &QueryEngine, tool_call: &ToolCall) -> bool {
    let config = engine.config();
    let rc = &config.rc;
    if !rc.pre_dispatch_terminal_verify_enabled {
        return false;
    }
    if config.expected_terminal_tool.as_deref() != Some(tool_call.name.as_str()) {
        return false;
    }
    let state = self_verify_state(engine);
    if state.pre_dispatch_used {
        return false;
    }
    if state.extra_turns_used >= rc.pre_terminal_self_verify_max_extra_turns {
        return false;
    }
    config.pre_dispatch_terminal_verify_trigger.is_some()
}

/// `_resolve_pre_dispatch_terminal_veto(engine, tool_call)` (`query.py:9518`):
/// the host's corrective message when it vetoes, `None` otherwise. A trigger
/// that raises is no veto (`except Exception`), a part not built is loud.
pub fn resolve_pre_dispatch_terminal_veto(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<Option<String>, TurnError> {
    let config = engine.config();
    if config.pre_dispatch_terminal_verify_trigger.is_none() {
        return Ok(None);
    }
    let Some(trigger) = config.pre_dispatch_terminal_verify_call.clone() else {
        return Err(TurnError::unbuilt(
            AREA,
            "pre_dispatch_terminal_verify_trigger of a host whose binding made no call of it",
        ));
    };
    match trigger(cx, tool_call) {
        Ok(corrective) => Ok(corrective.filter(|text| !text.is_empty())),
        Err(error) => {
            let error = error.swallow_unless_unbuilt()?;
            tracing::warn!(
                target: LOGGER,
                "DIAG query.pre_dispatch_terminal_verify.trigger_failed run={} error={}",
                config.run_id,
                error.raised().message(),
            );
            Ok(None)
        }
    }
}

/// Which gate withheld a terminal call, and what its log line carries.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum TerminalVetoKind {
    /// The prose gate over a payload-only terminal.
    ProseGate,
    /// The prose gate over an answer that only points at a file:
    /// `(attempt, path, answer chars, written chars)`.
    PointerAnswer(i64, String, usize, usize),
    /// The candidate re-veto of a regressed repair.
    CandidateReveto,
    /// The host's pre-dispatch verify.
    PreDispatch,
}

/// A terminal call withheld before it was dispatched: the error result it
/// is answered with and the corrective user turn after it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct TerminalVeto {
    /// Which gate withheld the call.
    pub kind: TerminalVetoKind,
    /// `error.kind` of the `tool_result` event.
    pub error_kind: &'static str,
    /// The error text of the result.
    pub veto_error: String,
    /// The corrective user turn.
    pub turn: String,
    /// Its `SYNTHETIC_RECOVERY_METADATA_KEY`.
    pub recovery: &'static str,
}

fn submission_withheld(tool_name: &str) -> String {
    format!(
        "tool '{tool_name}' submission withheld: pre-submission verification found a problem \
         with this answer. It was NOT submitted. Review the correction below, fix your answer, \
         then call {tool_name} again."
    )
}

/// The gates `_dispatch_tool` runs on a call before dispatching it
/// (`query.py:11751-12035`): the prose gate, the candidate re-veto of a
/// repair turn, the pre-dispatch verify. The latches and counters a veto
/// spends are spent here; the caller answers the call with the veto's error
/// result and corrective turn, persists, then logs with
/// [`log_terminal_veto`]. `None`: dispatch the call.
pub fn terminal_call_gate(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<Option<TerminalVeto>, TurnError> {
    use crate::contracts::types::SYNTHETIC_RECOVERY_TERMINAL_REPAIR;
    if finalize_prose_gate_applies(engine, cx, tool_call)? {
        let repair_text = engine.prompt_text(cx, "finalize_prose_gate_repair", Map::new())?;
        if !repair_text.is_empty() {
            let config = engine.config();
            let pointer = pointer_answer_evidence(&engine.history(), &config);
            let kind = match pointer {
                None => {
                    engine.with_state_host(|s| s.finalize_prose_gate_used = true);
                    TerminalVetoKind::ProseGate
                }
                Some((path, answer_chars, written_chars)) => {
                    let attempt = engine.with_state_host(|s| {
                        s.pointer_answer_repair_attempts += 1;
                        s.pointer_answer_repair_attempts
                    });
                    TerminalVetoKind::PointerAnswer(attempt, path, answer_chars, written_chars)
                }
            };
            let name = &tool_call.name;
            return Ok(Some(TerminalVeto {
                kind,
                error_kind: "finalize_prose_gate",
                veto_error: format!(
                    "tool '{name}' submission withheld: write your final answer to the user as \
                     a normal assistant message FIRST, then call {name} to end the run. It was \
                     NOT submitted."
                ),
                turn: repair_text,
                recovery: SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
            }));
        }
    }
    release_pointer_answer_repair(engine);
    if terminal_candidate_repair_applies(engine, tool_call)
        && let Some(corrective) = resolve_terminal_candidate_corrective(engine, tool_call, None)
            .filter(|text| !text.is_empty())
    {
        return Ok(Some(TerminalVeto {
            kind: TerminalVetoKind::CandidateReveto,
            error_kind: "terminal_candidate_repair_reveto",
            veto_error: submission_withheld(&tool_call.name),
            turn: corrective,
            recovery: SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
        }));
    }
    if pre_dispatch_terminal_verify_applies(engine, tool_call) {
        let corrective = resolve_pre_dispatch_terminal_veto(engine, cx, tool_call)?;
        let corrective = resolve_terminal_candidate_corrective(engine, tool_call, corrective)
            .filter(|text| !text.is_empty());
        tracing::warn!(
            target: LOGGER,
            "DIAG query.pre_dispatch_terminal_verify.applied run={} verdict={} cited={}",
            engine.config().run_id,
            if corrective.is_some() { "veto" } else { "no_veto" },
            count_terminal_answer_cited_refs(tool_call),
        );
        if let Some(corrective) = corrective {
            update_self_verify(engine, |s| {
                s.pre_dispatch_used = true;
                s.extra_turns_used += 1;
            });
            return Ok(Some(TerminalVeto {
                kind: TerminalVetoKind::PreDispatch,
                error_kind: "pre_dispatch_terminal_verify",
                veto_error: submission_withheld(&tool_call.name),
                turn: corrective,
                recovery: SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
            }));
        }
    }
    Ok(None)
}

/// The log line of a veto, written after its snapshot was persisted
/// (`query.py:11818-11850`, `:11920`, `:12028`).
pub fn log_terminal_veto(engine: &QueryEngine, tool_call: &ToolCall, veto: &TerminalVeto) {
    let config = engine.config();
    let (run, tenant, turn, tool) = (
        &config.run_id,
        &config.tenant_id,
        engine.turn_id(),
        &tool_call.name,
    );
    match &veto.kind {
        TerminalVetoKind::ProseGate => tracing::warn!(
            target: LOGGER,
            "DIAG query.finalize_prose_gate.vetoed run={run} tenant={tenant} turn={turn} tool={tool}",
        ),
        TerminalVetoKind::PointerAnswer(attempt, path, answer_chars, written_chars) => {
            tracing::warn!(
                target: LOGGER,
                "DIAG query.finalize_prose_gate.pointer_answer_vetoed run={run} tenant={tenant} \
                 turn={turn} tool={tool} attempt={attempt}/{} answer_chars={answer_chars} \
                 written_chars={written_chars} max_fraction={:.3} path={path}",
                config.rc.finalize_prose_gate_pointer_max_repair_attempts,
                config.rc.finalize_prose_gate_pointer_max_answer_fraction,
            )
        }
        TerminalVetoKind::CandidateReveto => tracing::warn!(
            target: LOGGER,
            "DIAG query.terminal_candidate_repair.revetoed run={run} tenant={tenant} turn={turn} \
             tool={tool}",
        ),
        TerminalVetoKind::PreDispatch => tracing::warn!(
            target: LOGGER,
            "DIAG query.pre_dispatch_terminal_verify.vetoed run={run} tenant={tenant} turn={turn} \
             tool={tool}",
        ),
    }
}

// ------------------------------------------------------ the terminal nudge

/// `_history_has_file_write_result(engine)` (`query.py:7939`): this run
/// landed a successful result of one of the rc's file-write tools.
pub fn history_has_file_write_result(engine: &QueryEngine) -> bool {
    let rc = engine.rc();
    let write_names = &rc.terminal_tool_nudge_file_write_tool_names;
    if write_names.is_empty() {
        return false;
    }
    let history = engine.history();
    for message in this_run_messages(&history) {
        for block in &message.content_blocks {
            let ContentBlock::ToolResult(result) = block else {
                continue;
            };
            if result.is_error {
                continue;
            }
            let name = crate::runtime::result_eviction::tool_name_for_result(
                history.iter(),
                &result.tool_call_id,
            );
            if name.is_some_and(|name| write_names.iter().any(|w| w == name)) {
                return true;
            }
        }
    }
    false
}

/// `_resolved_terminal_tool_nudge_text(engine)` (`query.py:7971`).
pub fn resolved_terminal_tool_nudge_text(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<String, PortError> {
    let tool_name = resolved_terminal_tool_name(engine)
        .unwrap_or_else(|| "the configured terminal tool".to_string());
    let mut context = Map::new();
    context.insert("terminal_tool".into(), Value::from(tool_name));
    let body = engine.prompt_text(cx, "terminal_tool_nudge", context)?;
    if engine.rc().terminal_tool_nudge_write_first_enabled && !history_has_file_write_result(engine)
    {
        let prefix = engine.prompt_text(cx, "terminal_tool_nudge_write_first", Map::new())?;
        return Ok(format!("{prefix}\n\n{body}"));
    }
    Ok(body)
}

/// `_append_terminal_tool_nudge(engine)` (`query.py:9779`): the
/// contract-repair message, and the terminal-only latch with it.
pub fn append_terminal_tool_nudge(engine: &QueryEngine, cx: &CallCx) -> Result<(), PortError> {
    let text = resolved_terminal_tool_nudge_text(engine, cx)?;
    let mut message = Message::text_message(MessageRole::User, text);
    message.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
        Value::from(crate::contracts::types::SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE),
    );
    engine.set_history(engine.history().pushed(message));
    engine.with_state_host(|s| s.terminal_only_active = true);
    Ok(())
}

/// `_terminal_answer_delivered(engine)` (`query.py:9555`).
pub fn terminal_answer_delivered(engine: &QueryEngine) -> bool {
    let Some(terminal_tool) = resolved_terminal_tool_name(engine) else {
        return false;
    };
    prose_after_work(
        &engine.history(),
        &terminal_tool,
        engine.rc().finalize_prose_gate_min_chars,
    )
}

/// `_terminal_tool_registered(engine)` (`query.py:9570`): registered, and
/// not taken off the surface by the circuit breaker.
pub fn terminal_tool_registered(engine: &QueryEngine, cx: &CallCx) -> Result<bool, PortError> {
    let Some(terminal_tool) = resolved_terminal_tool_name(engine) else {
        return Ok(false);
    };
    let broken = engine.with_state_host(|s| {
        s.circuit_broken_tools
            .iter()
            .any(|name| is_terminal_tool_name(name, &terminal_tool))
    });
    if broken {
        return Ok(false);
    }
    Ok(cx.ports().tools.get(cx, &terminal_tool)?.is_some())
}

/// `_arm_forced_terminal_call(engine)` (`query.py:9590`).
pub fn arm_forced_terminal_call(engine: &QueryEngine) -> bool {
    engine.with_state_host(|s| s.terminal_only_active = true);
    forced_terminal::arm(engine)
}

/// `_release_forced_terminal_call(engine)` (`query.py:9602`): the
/// terminal-only latch goes back to the wind-down's.
pub fn release_forced_terminal_call(engine: &QueryEngine) {
    forced_terminal::release(engine, forced_terminal::REASON_RELEASED);
    let armed = soft_stop::is_armed(engine);
    engine.with_state_host(|s| s.terminal_only_active = armed);
}

/// `_trailing_tool_results(engine)` (`query.py:9614`): the tool results
/// after the latest assistant turn, in history order.
pub fn trailing_tool_results(
    history: &crate::ports::history::HistorySnapshot,
) -> Vec<crate::contracts::types::ToolResultBlock> {
    let run_messages: Vec<&Message> = this_run_messages(history).collect();
    let mut results: Vec<crate::contracts::types::ToolResultBlock> = Vec::new();
    for message in run_messages.iter().rev() {
        if message.role == MessageRole::Assistant {
            break;
        }
        if message.role != MessageRole::Tool {
            return Vec::new();
        }
        let blocks: Vec<_> = message
            .content_blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult(result) => Some(result.clone()),
                _ => None,
            })
            .collect();
        results.splice(0..0, blocks);
    }
    results
}

/// `_forced_terminal_question_pending(engine)` (`query.py:9629`).
pub fn forced_terminal_question_pending(engine: &QueryEngine) -> bool {
    let history = engine.history();
    let Some(last) = this_run_messages(&history).last() else {
        return false;
    };
    last.role == MessageRole::User
        && last.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
            != Some(&Value::from(
                crate::contracts::types::SYNTHETIC_RECOVERY_SOFT_STOP,
            ))
}

/// `_forced_terminal_working_again(engine)` (`query.py:9649`).
pub fn forced_terminal_working_again(engine: &QueryEngine) -> bool {
    let terminal_tool = resolved_terminal_tool_name(engine).unwrap_or_default();
    let history = engine.history();
    trailing_tool_results(&history).iter().any(|block| {
        !crate::runtime::result_eviction::tool_name_for_result(history.iter(), &block.tool_call_id)
            .is_some_and(|name| is_terminal_tool_name(name, &terminal_tool))
    })
}

/// `_is_needs_work_refusal(block, terminal_tool, call_names)` (`query.py:9661`).
pub fn is_needs_work_refusal(
    block: &crate::contracts::types::ToolResultBlock,
    terminal_tool: &str,
    call_names: &std::collections::HashMap<&str, &str>,
) -> bool {
    block.is_error
        && block
            .metadata
            .get(crate::contracts::types::TERMINAL_REFUSAL_NEEDS_WORK_METADATA_KEY)
            == Some(&Value::Bool(true))
        && call_names
            .get(block.tool_call_id.as_str())
            .is_some_and(|name| is_terminal_tool_name(name, terminal_tool))
}

/// `_forced_terminal_work_requested(engine)` (`query.py:9670`): the
/// terminal tool's last call was refused for missing work, for the first
/// time in this run.
pub fn forced_terminal_work_requested(engine: &QueryEngine) -> bool {
    let terminal_tool = resolved_terminal_tool_name(engine).unwrap_or_default();
    let history = engine.history();
    let run_messages: Vec<&Message> = this_run_messages(&history).collect();
    let call_names = tool_names_by_call_id(run_messages.iter().copied());
    if !trailing_tool_results(&history)
        .iter()
        .any(|block| is_needs_work_refusal(block, &terminal_tool, &call_names))
    {
        return false;
    }
    let refusals = run_messages
        .iter()
        .flat_map(|message| message.content_blocks.iter())
        .filter(|block| {
            matches!(block, ContentBlock::ToolResult(result)
                if is_needs_work_refusal(result, &terminal_tool, &call_names))
        })
        .count();
    refusals == 1
}

/// `_forced_terminal_write_first_before_sealing(engine)` (`query.py:9698`).
pub fn forced_terminal_write_first_before_sealing(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<bool, PortError> {
    let rc = engine.rc();
    if !(rc.terminal_tool_nudge_write_first_before_forcing
        && rc.terminal_tool_nudge_write_first_enabled)
    {
        return Ok(false);
    }
    let registry = cx.ports().tools.clone();
    let mut has_write_tool = false;
    for name in &rc.terminal_tool_nudge_file_write_tool_names {
        if registry.get(cx, name)?.is_some() {
            has_write_tool = true;
            break;
        }
    }
    if !has_write_tool {
        return Ok(false);
    }
    Ok(!history_has_file_write_result(engine))
}

/// `_forced_terminal_slot_taken(engine)` (`query.py:9719`).
pub fn forced_terminal_slot_taken(
    engine: &QueryEngine,
) -> Result<bool, crate::runtime::run_tool_preconditions::IndexOutOfRange> {
    Ok(crate::runtime::run_tool_preconditions::outstanding_tool(engine)?.is_some())
}

/// `_complete_on_delivered_answer(engine, reason)` (`query.py:9752`): the
/// closing events of a voluntary finish, after the state change that says
/// why the terminal tool was never called, then `COMPLETED`.
pub fn complete_on_delivered_answer(
    engine: &QueryEngine,
) -> crate::runtime::turn_policies::terminal_nudge::CompleteWithReason {
    let engine = engine.clone();
    Arc::new(move |cx, turn, reason, out| {
        let engine = engine.clone();
        let reason = reason.to_string();
        Box::pin(async move {
            tracing::warn!(
                target: forced_terminal::LOGGER,
                "DIAG forced_terminal.complete run={} reason={} attempts={}: completing on the \
                 delivered answer without the terminal call",
                engine.config().run_id,
                reason,
                forced_terminal::attempts_spent(&engine),
            );
            release_forced_terminal_call(&engine);
            let from = turn.state(cx).map_err(PolicyStop::Port)?;
            out.emit(state_change(&engine.config().run_id, from, from, &reason))
                .await
                .map_err(PolicyStop::from)?;
            for event in super::voluntary_completion_events(&engine).map_err(PolicyStop::Port)? {
                out.emit(event).await.map_err(PolicyStop::from)?;
            }
            turn.transition_to(cx, LoopState::Completed)
                .map_err(PolicyStop::Port)?;
            Ok(())
        })
    })
}

/// `TerminalNudgePolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13791`).
pub fn terminal_nudge_policy(
    engine: &QueryEngine,
) -> crate::runtime::turn_policies::terminal_nudge::TerminalNudgePolicy {
    use crate::runtime::turn_policies::terminal_nudge::{ForcedTerminalCall, TerminalNudgePolicy};
    let e = || engine.clone();
    let (e1, e2, e3) = (e(), e(), e());
    let required: RunPredicate = Arc::new(move |_, _| Ok(terminal_tool_nudge_required(&e1)));
    let append = Arc::new(
        move |cx: &CallCx, _: &dyn crate::ports::policy::TurnState| {
            append_terminal_tool_nudge(&e2, cx)
        },
    );
    let state_change_of = Arc::new(
        move |_: &CallCx, _: &dyn crate::ports::policy::TurnState, reason: &str| {
            let state = e3.state();
            Ok(state_change(&e3.config().run_id, state, state, reason))
        },
    );
    let forced = {
        let (a, b, c, d, f, g, h, i, j, k, l, m, n) = (
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
            e(),
        );
        ForcedTerminalCall {
            answer_delivered: Arc::new(move |_, _| Ok(terminal_answer_delivered(&a))),
            tool_registered: Arc::new(move |cx, _| terminal_tool_registered(&b, cx)),
            arm: Arc::new(move |_, _| Ok(arm_forced_terminal_call(&c))),
            armed: Arc::new(move |_, _| Ok(forced_terminal::is_armed(&d))),
            release: Arc::new(move |_, _| {
                release_forced_terminal_call(&f);
                Ok(())
            }),
            question_pending: Arc::new(move |_, _| Ok(forced_terminal_question_pending(&g))),
            working_again: Arc::new(move |_, _| Ok(forced_terminal_working_again(&h))),
            work_requested: Arc::new(move |_, _| Ok(forced_terminal_work_requested(&i))),
            write_first_before_sealing: Arc::new(move |cx, _| {
                forced_terminal_write_first_before_sealing(&j, cx)
            }),
            slot_taken: Arc::new(move |_, _| Ok(forced_terminal_slot_taken(&k)?)),
            charge: Arc::new(move |_, _| Ok(forced_terminal::charge_attempt(&l))),
            set_mode: Arc::new(move |_, _, mode| {
                forced_terminal::set_request_mode(&m, mode).map_err(|e| {
                    PortError::exception(
                        ["builtins.ValueError", "builtins.Exception"],
                        e.to_string(),
                    )
                })
            }),
            exhausted: Arc::new(move |_, _| Ok(forced_terminal::exhausted(&n))),
            complete: complete_on_delivered_answer(engine),
        }
    };
    TerminalNudgePolicy::new(required, append, state_change_of, forced)
}

// ------------------------------------------------ a truncated write's salvage

/// The display path of a call whose target cannot be read
/// (`_truncated_call_path`, `query.py:9851`).
pub const UNKNOWN_TARGET_FILE: &str = "the target file";

/// `_truncated_call_state_path(engine, tool_call)` (`query.py:9836`): the
/// real target of a truncated mutation call, never the display placeholder.
pub fn truncated_call_state_path(engine: &QueryEngine, tool_call: &ToolCall) -> Option<String> {
    crate::runtime::tool_arguments::string_argument(
        &Value::Object(tool_call.arguments.clone()),
        crate::contracts::tool_roles::ToolArgumentSlot::Path,
        &engine.config().tool_roles,
    )
    .map(str::to_string)
}

/// `_truncated_call_path(engine, tool_call)` (`query.py:9851`).
pub fn truncated_call_path(engine: &QueryEngine, tool_call: &ToolCall) -> String {
    truncated_call_state_path(engine, tool_call).unwrap_or_else(|| UNKNOWN_TARGET_FILE.to_string())
}

/// `_truncated_call_paths(engine, tool_calls)` (`query.py:9866`).
pub fn truncated_call_paths(engine: &QueryEngine, tool_calls: &[ToolCall]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for call in tool_calls {
        let path = truncated_call_path(engine, call);
        if !seen.contains(&path) {
            seen.push(path);
        }
    }
    seen
}

/// `_tool_content_schema(engine, tool_name)` (`query.py:9907`): the
/// tool's `(required, chunkable_content_mutation)`, `([], None)` for a tool
/// that is unknown.
pub fn tool_content_schema(
    cx: &CallCx,
    tool_name: &str,
) -> Result<(Vec<String>, Option<bool>), PortError> {
    if tool_name.is_empty() {
        return Ok((Vec::new(), None));
    }
    let Some(tool) = cx.ports().tools.get(cx, tool_name)? else {
        return Ok((Vec::new(), None));
    };
    let parameters = tool.definition(cx)?.parameters;
    Ok((parameters.required, parameters.chunkable_content_mutation))
}

/// `_is_content_mutation_truncation(engine, tool_call)` (`query.py:9874`).
pub fn is_content_mutation_truncation(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
) -> Result<bool, PortError> {
    if tool_call
        .arguments
        .contains_key(crate::contracts::tool_chunking::CHUNKABLE_CONTENT_FIELD)
    {
        return Ok(false);
    }
    let (required, flag) = tool_content_schema(cx, &tool_call.name)?;
    Ok(
        crate::contracts::tool_chunking::is_chunkable_content_mutation(
            Some(&tool_call.name),
            required.iter().map(String::as_str),
            flag,
            &engine.config().tool_roles,
        ),
    )
}

/// `_salvage_truncated_content(tool_call)` (`query.py:9898`).
pub fn salvage_truncated_content(tool_call: &ToolCall) -> String {
    match tool_call
        .arguments
        .get(crate::contracts::tool_chunking::CHUNKABLE_CONTENT_FIELD)
    {
        Some(Value::String(content)) if !content.is_empty() => content.clone(),
        _ => String::new(),
    }
}

/// `_lowered_header_budget(rc, prior_prompts)` (`query.py:9993`).
pub fn lowered_header_budget(
    rc: &crate::contracts::runtime_constants::LoopConstants,
    prior_prompts: i64,
) -> i64 {
    let base = rc.write_chunk_token_budget;
    let floor = rc
        .truncation_chunk_recovery_min_chunk_token_budget
        .min(base);
    let divisor = rc.truncation_chunk_recovery_repeat_budget_divisor;
    let mut budget = base;
    for _ in 0..prior_prompts.max(0) {
        if divisor > 1 {
            budget = budget.div_euclid(divisor);
        }
        if budget <= floor {
            return floor;
        }
    }
    budget.max(floor)
}

fn format_error(error: crate::runtime::longfile_convergence::StrictFormatError) -> PortError {
    use crate::runtime::longfile_convergence::StrictFormatError;
    match error {
        StrictFormatError::Value(e) => {
            PortError::exception(["builtins.ValueError", "builtins.Exception"], e.0)
        }
        StrictFormatError::Key(name) => PortError::exception(
            [
                "builtins.KeyError",
                "builtins.LookupError",
                "builtins.Exception",
            ],
            name,
        ),
    }
}

/// `_build_truncation_chunk_recovery_text(engine, truncated_tool_calls)`
/// (`query.py:9922`).
pub fn build_truncation_chunk_recovery_text(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_calls: &[ToolCall],
) -> Result<String, PortError> {
    use crate::runtime::longfile_convergence::{FormatValue, format_strict};
    use crate::runtime::query::dispatch::RoundState;
    let rc = engine.rc();
    let mut sections: Vec<String> = Vec::new();
    for call in tool_calls {
        if !is_content_mutation_truncation(engine, cx, call)? {
            let mut context = Map::new();
            context.insert("tool_name".into(), Value::from(call.name.clone()));
            sections.push(engine.prompt_text(cx, "tool_call_truncation_resume", context)?);
            continue;
        }
        let path = truncated_call_path(engine, call);
        let already_chunking = engine
            .slots()
            .with_unwitnessed(|r: &mut RoundState| r.mid_chunked_write_paths.contains(&path));
        let (chunk_budget, note_en, note_ru) = if already_chunking {
            let fields = [("path", FormatValue::Str(&path))];
            (
                rc.write_chunk_token_budget,
                format_strict(&rc.truncation_chunk_recovery_mid_chunked_note_en, &fields)
                    .map_err(format_error)?,
                format_strict(&rc.truncation_chunk_recovery_mid_chunked_note_ru, &fields)
                    .map_err(format_error)?,
            )
        } else {
            let prior = engine.slots().with_unwitnessed(|r: &mut RoundState| {
                let prior = r
                    .truncation_recovery_prompt_counts
                    .get(&path)
                    .copied()
                    .unwrap_or(0);
                r.truncation_recovery_prompt_counts
                    .insert(path.clone(), prior + 1);
                prior
            });
            (
                lowered_header_budget(&rc, prior),
                String::new(),
                String::new(),
            )
        };
        let en = format_strict(
            &rc.truncation_chunk_recovery_message_en,
            &[
                ("tool_name", FormatValue::Str(&call.name)),
                ("path", FormatValue::Str(&path)),
                ("chunk_budget_tokens", FormatValue::Int(chunk_budget)),
                ("mid_chunked_note_en", FormatValue::Str(&note_en)),
            ],
        )
        .map_err(format_error)?;
        let ru = format_strict(
            &rc.truncation_chunk_recovery_message_ru,
            &[
                ("tool_name", FormatValue::Str(&call.name)),
                ("path", FormatValue::Str(&path)),
                ("chunk_budget_tokens", FormatValue::Int(chunk_budget)),
                ("mid_chunked_note_ru", FormatValue::Str(&note_ru)),
            ],
        )
        .map_err(format_error)?;
        sections.push(format!("{en}\n\n{ru}"));
    }
    Ok(sections.join("\n\n"))
}

/// `_salvage_truncated_write_to_disk(engine, tool_call, salvaged_content)`
/// (`query.py:10039`): the recovered partial of a truncated write lands as
/// a synthetic write under the model's own tool name, paired with a
/// scaffold-flagged `tool_use` in history, the truncation latch set before
/// the dispatch and re-asserted after it.
pub async fn salvage_truncated_write_to_disk(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &ToolCall,
    salvaged_content: &str,
    out: &mut dyn crate::runtime::turn_policies::EventSink,
) -> Result<(), PolicyStop> {
    use crate::contracts::types::{
        ContentBlock, Message, MessageRole, SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
        SYNTHETIC_RECOVERY_METADATA_KEY, ToolUseBlock,
    };
    use crate::runtime::longfile_convergence::with_state;
    use crate::runtime::query::dispatch::{DispatchToolOptions, RoundSink, dispatch_tool_with};

    let Some(state_path) = truncated_call_state_path(engine, tool_call) else {
        return Ok(());
    };
    let salvage_name = tool_call.name.clone();
    let seq = with_state(engine, |state, _, _| {
        state.salvage_seq += 1;
        state.salvage_seq
    });
    let synthetic_id = format!("toolu-longfile-salvage-{}-{seq}", engine.config().run_id);
    let mut arguments = Map::new();
    arguments.insert("path".into(), Value::String(state_path.clone()));
    arguments.insert("content".into(), Value::String(salvaged_content.to_owned()));
    let salvage_call = ToolCall {
        id: synthetic_id.clone(),
        name: salvage_name.clone(),
        arguments: arguments.clone(),
        truncated_by_output_cap: false,
        args_partial_truncated: false,
    };
    crate::runtime::query::stream::remember_tool_name(engine, &synthetic_id, &salvage_name);
    let arguments_json = crate::json_utils::encode::dumps_serde(
        &Value::Object(arguments),
        crate::json_utils::encode::DumpOptions {
            ensure_ascii: false,
            ..Default::default()
        },
    );
    let mut message = Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: synthetic_id.clone(),
            name: salvage_name.clone(),
            arguments_json,
        })],
    );
    message.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
        Value::from(SYNTHETIC_RECOVERY_LONGFILE_SALVAGE),
    );
    engine.with_state_host(|s| s.history.push(message));
    with_state(engine, |state, _, lcx| {
        state.note_truncated_mutation(lcx.rc, Some(&state_path));
        state.last_mutation_truncated = true;
    });
    let state = engine.state();
    out.emit(crate::runtime::query::turn_event(
        engine,
        EventType::StateChanged,
        match json!({
            "from": state.as_str(),
            "to": state.as_str(),
            "reason": "longfile_truncation_salvaged_write",
        }) {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    ))
    .await?;
    {
        let mut sink = RoundSink::forwarding(&mut *out);
        dispatch_tool_with(
            engine,
            cx,
            &salvage_call,
            &mut sink,
            DispatchToolOptions {
                preapproved: true,
                synthetic_recovery: Some(SYNTHETIC_RECOVERY_LONGFILE_SALVAGE.to_owned()),
                keep_truncated_tail: true,
            },
        )
        .await?;
    }
    with_state(engine, |state, _, _| state.last_mutation_truncated = true);
    crate::runtime::query::persist_snapshot(engine, cx).await?;
    Ok(())
}

/// The `salvage=TruncationSalvage(...)` of `OutputCapRecoveryPolicy` in
/// `_CORE_TURN_POLICIES` (`query.py:13820-13831`). Landing the salvaged
/// partial dispatches a synthetic write (`_salvage_truncated_write_to_disk`,
/// `query.py:10039`) through `_dispatch_tool(preapproved=True,
/// synthetic_recovery=True, keep_truncated_tail=True)`.
pub fn truncation_salvage(
    engine: &QueryEngine,
) -> crate::runtime::turn_policies::output_cap::TruncationSalvage {
    use crate::runtime::longfile_convergence;
    use crate::runtime::turn_policies::output_cap::{TruncationSalvage, land_partial};
    let (e1, e2, e3, e4, e5, e6, e7, e8) = (
        engine.clone(),
        engine.clone(),
        engine.clone(),
        engine.clone(),
        engine.clone(),
        engine.clone(),
        engine.clone(),
        engine.clone(),
    );
    TruncationSalvage {
        state_path: Arc::new(move |_, _, call| Ok(truncated_call_state_path(&e1, call))),
        partial_content: Arc::new(salvage_truncated_content),
        land_partial: {
            let engine = engine.clone();
            land_partial(move |cx, _, call, content, out| {
                let engine = engine.clone();
                Box::pin(async move {
                    salvage_truncated_write_to_disk(&engine, cx, call, content, out).await
                })
            })
        },
        recovery_text: Arc::new(move |cx, _, calls| {
            build_truncation_chunk_recovery_text(&e2, cx, calls)
        }),
        is_content_mutation: Arc::new(move |cx, _, call| {
            is_content_mutation_truncation(&e3, cx, call)
        }),
        paths: Arc::new(move |_, _, calls| Ok(truncated_call_paths(&e4, calls))),
        // `_longfile.is_enabled` (`longfile_convergence.py:130`).
        driver_enabled: Arc::new(move |_, _| Ok(longfile_convergence::is_enabled(&e5.rc()))),
        // `_run_chunkable_write_names` (`query.py:724`).
        chunkable_names: Arc::new(move |_, _| {
            Ok(
                crate::contracts::tool_chunking::chunkable_content_mutation_names(
                    &e6.config().tool_roles,
                ),
            )
        }),
        note_truncated: Arc::new(move |_, _, path| {
            longfile_convergence::with_state(&e7, |state, _, lcx| {
                state.note_truncated_mutation(lcx.rc, path)
            });
            Ok(())
        }),
        register_turn: Arc::new(move |_, _| {
            longfile_convergence::with_state(&e8, |_, clock, lcx| {
                longfile_convergence::register_completed_turn(lcx.rc, clock)
            });
            Ok(())
        }),
    }
}

// ------------------------------------------------- the plain-stop answer floor

/// The prose gate's latches the reference keeps as engine attributes
/// (`_finalize_prose_gate_used`, `_pointer_answer_repair_attempts`), as the
/// caller holds them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProseGateLatches {
    /// `_finalize_prose_gate_used`: the short-answer repair was spent.
    pub used: bool,
    /// `_pointer_answer_repair_attempts`.
    pub pointer_attempts: i64,
}

/// `_terminal_tool_nudge_required(engine)` (`query.py:7797`): a terminal
/// tool is declared, the nudge is on, and no terminal tool result is in
/// this run's history yet.
pub fn terminal_tool_nudge_required(engine: &QueryEngine) -> bool {
    let config = engine.config();
    if history_has_terminal_tool_result(&engine.history(), config.expected_terminal_tool.as_deref())
    {
        return false;
    }
    config.expected_terminal_tool.is_some() && config.rc.terminal_tool_nudge_enabled
}

/// `_history_has_terminal_tool_result(engine)` (`query.py:7752`): a
/// successful terminal tool result in THIS run, through the declared tool
/// when one is declared.
pub fn history_has_terminal_tool_result(
    history: &crate::ports::history::HistorySnapshot,
    expected: Option<&str>,
) -> bool {
    history.fact(|run: &RunActivity| run.has_terminal_tool_result(expected))
}

/// [`history_has_terminal_tool_result`] by a pass over the whole history,
/// as the reference makes it: what the kept activity is checked against.
#[doc(hidden)]
pub fn history_has_terminal_tool_result_by_pass(
    history: &crate::ports::history::HistorySnapshot,
    expected: Option<&str>,
) -> bool {
    let run_messages: Vec<&Message> = this_run_messages(history).collect();
    for message in run_messages.iter().rev() {
        for block in message.content_blocks.iter().rev() {
            let ContentBlock::ToolResult(result) = block else {
                continue;
            };
            if result.is_error
                || result.metadata.get(TERMINAL_TOOL_METADATA_KEY) != Some(&Value::Bool(true))
            {
                continue;
            }
            let Some(expected) = expected else {
                return true;
            };
            // `_tool_name_for_call_id` reads the whole history (`:7745`).
            let name = crate::runtime::result_eviction::tool_name_for_result(
                history.iter(),
                &result.tool_call_id,
            );
            if name == Some(expected) {
                return true;
            }
        }
    }
    false
}

/// `_terminal_tool_carries_answer_field(engine, terminal_tool)`
/// (`query.py:8816`): whether the terminal tool's schema carries the answer
/// in its own arguments. Fails safe (`true`, exempt) whenever the schema
/// cannot be read: no tool of that name, a registry or a definition that
/// raises (`except Exception: return True`, `:8844`, `:8850`), or no
/// answer-carrying argument names declared. A part not built is not a
/// schema that cannot be read: its `UnbuiltError` goes on.
pub fn terminal_tool_carries_answer_field(
    engine: &QueryEngine,
    cx: &CallCx,
    terminal_tool: &str,
) -> Result<bool, TurnError> {
    let registry = cx.ports().tools.clone();
    let tool = match registry.get(cx, terminal_tool) {
        Ok(Some(tool)) => tool,
        Ok(None) => return Ok(true),
        Err(error) => {
            error.swallow_unless_unbuilt()?;
            return Ok(true);
        }
    };
    let definition = match tool.definition(cx) {
        Ok(definition) => definition,
        Err(error) => {
            error.swallow_unless_unbuilt()?;
            return Ok(true);
        }
    };
    let properties = &definition.parameters.properties;
    let names = crate::runtime::tool_arguments::argument_names(
        crate::contracts::tool_roles::ToolArgumentSlot::Answer,
        &engine.config().tool_roles,
    );
    if names.is_empty() {
        return Ok(true);
    }
    Ok(names.iter().any(|name| properties.contains_key(name)))
}

/// `_run_did_non_terminal_work(engine, terminal_tool)` (`query.py:9037`).
pub fn run_did_non_terminal_work(
    history: &crate::ports::history::HistorySnapshot,
    terminal_tool: &str,
) -> bool {
    history.fact(|run: &RunActivity| run.did_non_terminal_work(terminal_tool))
}

/// [`run_did_non_terminal_work`] by a pass over the whole history, as the
/// reference makes it: what the kept activity is checked against.
#[doc(hidden)]
pub fn run_did_non_terminal_work_by_pass(
    history: &crate::ports::history::HistorySnapshot,
    terminal_tool: &str,
) -> bool {
    let run_messages: Vec<&Message> = this_run_messages(history).collect();
    let call_names = tool_names_by_call_id(run_messages.iter().copied());
    for message in &run_messages {
        if refuses_answer(message) {
            return true;
        }
        for block in &message.content_blocks {
            if is_non_terminal_tool_activity(block, terminal_tool, &call_names) {
                return true;
            }
        }
    }
    false
}

/// `_parse_write_call(engine, arguments_json)` (`query.py:9070`): the
/// `(path, content characters)` a write call carries.
pub fn parse_write_call(
    arguments_json: &str,
    roles: &crate::contracts::tool_roles::ToolRoleMap,
) -> Option<(String, usize)> {
    let arguments: Value = serde_json::from_str(arguments_json).ok()?;
    let arguments = arguments.as_object()?;
    let content = arguments
        .get(crate::contracts::tool_chunking::CHUNKABLE_CONTENT_FIELD)?
        .as_str()?;
    if content.is_empty() {
        return None;
    }
    for key in crate::runtime::tool_arguments::argument_names(
        crate::contracts::tool_roles::ToolArgumentSlot::Path,
        roles,
    ) {
        if let Some(Value::String(value)) = arguments.get(&key) {
            let value = py_strip(value);
            if !value.is_empty() {
                return Some((value.to_string(), content.chars().count()));
            }
        }
    }
    None
}

/// `_run_written_content_by_path(engine)` (`query.py:9104`): characters of
/// content this run's landed writes put into each file, in the order the
/// reference's dict keeps them.
pub fn run_written_content_by_path(
    history: &crate::ports::history::HistorySnapshot,
    rc: &crate::contracts::runtime_constants::LoopConstants,
    roles: &crate::contracts::tool_roles::ToolRoleMap,
) -> Vec<(String, usize)> {
    let write_names = &rc.terminal_tool_nudge_file_write_tool_names;
    if write_names.is_empty() {
        return Vec::new();
    }
    let mut attempted: Vec<(String, (String, usize))> = Vec::new();
    let mut landed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for message in this_run_messages(history) {
        for block in &message.content_blocks {
            match block {
                ContentBlock::ToolUse(call) => {
                    let name = strip_tool_name_prefix(&call.name);
                    if !write_names.iter().any(|w| w == name) {
                        continue;
                    }
                    if let Some(parsed) = parse_write_call(&call.arguments_json, roles) {
                        // `attempted[block.tool_call_id] = parsed`: a repeated
                        // id keeps its first place and its last value.
                        match attempted
                            .iter_mut()
                            .find(|(id, _)| *id == call.tool_call_id)
                        {
                            Some(entry) => entry.1 = parsed,
                            None => attempted.push((call.tool_call_id.clone(), parsed)),
                        }
                    }
                }
                ContentBlock::ToolResult(result) if !result.is_error => {
                    landed.insert(result.tool_call_id.clone());
                }
                _ => {}
            }
        }
    }
    let mut written: Vec<(String, usize)> = Vec::new();
    for (call_id, (path, chars)) in attempted {
        if !landed.contains(&call_id) {
            continue;
        }
        match written.iter_mut().find(|(p, _)| *p == path) {
            Some(entry) => entry.1 += chars,
            None => written.push((path, chars)),
        }
    }
    written
}

/// `_visible_answer_after_work(engine, terminal_tool)` (`query.py:9150`).
pub fn visible_answer_after_work(
    history: &crate::ports::history::HistorySnapshot,
    terminal_tool: &str,
) -> String {
    let run_messages: Vec<&Message> = this_run_messages(history).collect();
    let call_names = tool_names_by_call_id(run_messages.iter().copied());
    let mut parts: Vec<String> = Vec::new();
    for message in &run_messages {
        let scaffolding = message
            .metadata
            .get(SYNTHETIC_RECOVERY_METADATA_KEY)
            .is_some_and(json_truthy);
        let partial = message.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
            == Some(&Value::Bool(true));
        if refuses_answer(message) {
            parts.clear();
            continue;
        }
        for block in &message.content_blocks {
            if is_non_terminal_tool_activity(block, terminal_tool, &call_names) {
                parts.clear();
                continue;
            }
            if message.role == MessageRole::Assistant
                && !scaffolding
                && !partial
                && let ContentBlock::Text(text) = block
                && !py_strip(&text.text).is_empty()
            {
                parts.push(py_strip(&text.text).to_string());
            }
        }
    }
    parts.join("\n")
}

/// Python's truthiness of a JSON value (`bool(metadata.get(key))`).
fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `_answer_names_file(answer, path)` (`query.py:9196`).
pub fn answer_names_file(answer: &str, path: &str) -> bool {
    use crate::runtime::text_analysis::pystr::casefold;
    let haystack = casefold(&answer.replace('\\', "/"));
    let mut needle = py_strip(path).replace('\\', "/");
    while needle.ends_with('/') {
        needle.pop();
    }
    let mut needle = needle.as_str();
    while let Some(rest) = needle.strip_prefix("./") {
        needle = rest;
    }
    let needle = casefold(needle);
    if needle.is_empty() {
        return false;
    }
    if haystack.contains(&needle) {
        return true;
    }
    let basename = needle.rsplit('/').next().unwrap_or_default();
    !basename.is_empty() && haystack.contains(basename)
}

/// `_pointer_answer_evidence(engine)` (`query.py:9226`): the file this run's
/// answer merely points at, `(path, answer characters, written characters)`.
pub fn pointer_answer_evidence(
    history: &crate::ports::history::HistorySnapshot,
    config: &crate::runtime::query_engine::QueryEngineConfig,
) -> Option<(String, usize, usize)> {
    let rc = &config.rc;
    if rc.workspace_visible_to_user {
        return None;
    }
    let max_fraction = rc.finalize_prose_gate_pointer_max_answer_fraction;
    let min_written = rc.finalize_prose_gate_pointer_min_written_chars;
    if max_fraction <= 0.0 || min_written <= 0 {
        return None;
    }
    let written = run_written_content_by_path(history, rc, &config.tool_roles);
    if written.is_empty() {
        return None;
    }
    let terminal_tool = config
        .expected_terminal_tool
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_default();
    let answer = visible_answer_after_work(history, &terminal_tool);
    if answer.is_empty() {
        return None;
    }
    let answer_chars = answer.chars().count();
    let mut evidence: Option<(String, usize, usize)> = None;
    for (path, written_chars) in written {
        if i64::try_from(written_chars).unwrap_or(i64::MAX) < min_written {
            continue;
        }
        if answer_chars as f64 >= max_fraction * written_chars as f64 {
            continue;
        }
        if !answer_names_file(&answer, &path) {
            continue;
        }
        if evidence.as_ref().is_none_or(|e| written_chars > e.2) {
            evidence = Some((path, answer_chars, written_chars));
        }
    }
    evidence
}

/// `_pointer_answer_repair_budget_spent(engine)` (`query.py:9313`).
pub fn pointer_answer_repair_budget_spent(
    rc: &crate::contracts::runtime_constants::LoopConstants,
    latches: ProseGateLatches,
) -> bool {
    latches.pointer_attempts >= rc.finalize_prose_gate_pointer_max_repair_attempts
}

/// `_plain_stop_answer_floor_applies(engine)` (`query.py:8930`): whether a
/// run completing on a plain stop still owes the user an answer.
pub fn plain_stop_answer_floor_applies(
    engine: &QueryEngine,
    cx: &CallCx,
    latches: ProseGateLatches,
) -> Result<bool, TurnError> {
    let config = engine.config();
    let rc = &config.rc;
    if !rc.finalize_prose_gate_enabled {
        return Ok(false);
    }
    let history = engine.history();
    if !crate::runtime::query_engine::history::run_has_final_answer(&history) {
        return Ok(false);
    }
    let terminal_tool = resolved_terminal_tool_name(engine);
    if let Some(tool) = &terminal_tool
        && history_has_terminal_tool_result(&history, config.expected_terminal_tool.as_deref())
        && terminal_tool_carries_answer_field(engine, cx, tool)?
    {
        return Ok(false);
    }
    let tool = terminal_tool.unwrap_or_default();
    if !run_did_non_terminal_work(&history, &tool) {
        return Ok(false);
    }
    if prose_after_work(&history, &tool, rc.finalize_prose_gate_min_chars) {
        if pointer_answer_repair_budget_spent(rc, latches) {
            return Ok(false);
        }
        return Ok(pointer_answer_evidence(&history, &config).is_some());
    }
    Ok(!latches.used)
}

/// `_suppress_terminal_only_meta_text(engine)` (`query.py:7815`): whether
/// the visible text of the turn now streaming is kept out of the stream and
/// the history.
pub fn suppress_terminal_only_meta_text(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<bool, TurnError> {
    if forced_terminal::request_mode(engine).is_some() {
        return Ok(true);
    }
    if !engine.with_state_host(|s| s.terminal_only_active) {
        return Ok(false);
    }
    let Some(terminal_tool) = resolved_terminal_tool_name(engine) else {
        return Ok(false);
    };
    if terminal_tool_carries_answer_field(engine, cx, &terminal_tool)? {
        return Ok(false);
    }
    Ok(prose_after_work(
        &engine.history(),
        &terminal_tool,
        engine.rc().finalize_prose_gate_min_chars,
    ))
}

// ---- long-file convergence at the end of a turn -------------------------------------

/// `_maybe_seal_longfile_at_voluntary_finish(engine)` (`query.py:10178`): a
/// truncation-gated file the run leaves unsealed is sealed by a synthetic
/// call of the sealing tool, dispatched preapproved after a scaffold-flagged
/// `tool_use`, once per run and charged to the forced-finalize budget. Every
/// skip is silent but the terminal-only one, which is logged.
pub async fn maybe_seal_longfile_at_voluntary_finish(
    engine: &QueryEngine,
    cx: &CallCx,
    out: &mut dyn crate::runtime::turn_policies::EventSink,
) -> Result<(), PolicyStop> {
    use crate::contracts::types::{SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL, ToolUseBlock};
    use crate::runtime::longfile_convergence as longfile;
    use crate::runtime::query::dispatch::{DispatchToolOptions, RoundSink, dispatch_tool_with};

    let (owed, path) = longfile::with_state(engine, |state, _, lcx| {
        (
            !state.voluntary_seal_used && state.terminal_seal_required(lcx.rc),
            state.active_path.clone(),
        )
    });
    if !owed {
        return Ok(());
    }
    if terminal_only_enforced(engine) {
        let config = engine.config();
        tracing::warn!(
            target: LOGGER,
            "DIAG query.longfile_seal.skipped_terminal_only run={} tenant={} path={}",
            config.run_id,
            config.tenant_id,
            path.as_deref().unwrap_or("None")
        );
        return Ok(());
    }
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let Some(seal_tool_name) = longfile::sealing_tool_name(&engine.config().tool_roles) else {
        return Ok(());
    };
    if cx
        .ports()
        .tools
        .get(cx, &seal_tool_name)
        .map_err(PolicyStop::Port)?
        .is_none()
    {
        return Ok(());
    }
    let seq = longfile::with_state(engine, |state, _, _| {
        state.voluntary_seal_used = true;
        state.salvage_seq += 1;
        state.salvage_seq
    });
    let synthetic_id = format!("toolu-longfile-seal-{}-{seq}", engine.config().run_id);
    let mut arguments = Map::new();
    arguments.insert("path".into(), Value::String(path));
    let seal_call = ToolCall {
        id: synthetic_id.clone(),
        name: seal_tool_name.clone(),
        arguments: arguments.clone(),
        truncated_by_output_cap: false,
        args_partial_truncated: false,
    };
    crate::runtime::query::stream::remember_tool_name(engine, &synthetic_id, &seal_tool_name);
    let arguments_json = crate::json_utils::encode::dumps_serde(
        &Value::Object(arguments),
        crate::json_utils::encode::DumpOptions {
            ensure_ascii: false,
            ..Default::default()
        },
    );
    let mut message = Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: synthetic_id,
            name: seal_tool_name,
            arguments_json,
        })],
    );
    message.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
        Value::from(SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL),
    );
    engine.with_state_host(|s| s.history.push(message));
    longfile::with_state(engine, |state, _, _| state.commit_forced_finalize());
    out.emit(state_change_event(
        engine,
        "longfile_terminal_seal_voluntary_finish",
    ))
    .await?;
    {
        let mut sink = RoundSink::forwarding(&mut *out);
        dispatch_tool_with(
            engine,
            cx,
            &seal_call,
            &mut sink,
            DispatchToolOptions {
                preapproved: true,
                synthetic_recovery: Some(SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL.to_owned()),
                keep_truncated_tail: false,
            },
        )
        .await?;
    }
    crate::runtime::query::persist_snapshot(engine, cx).await?;
    Ok(())
}

/// `_maybe_drive_longfile_convergence(engine)` (`query.py:10310`): the
/// stall clock advances for the turn just completed and, when the decision
/// module forces a tool, the INCOMPLETE continue message goes in, the next
/// request's tool choice is set, the budget is charged, the snapshot
/// persisted and the state change emitted. `true` when a forced action was
/// issued.
pub async fn maybe_drive_longfile_convergence(
    engine: &QueryEngine,
    cx: &CallCx,
    out: &mut dyn crate::runtime::turn_policies::EventSink,
) -> Result<bool, PolicyStop> {
    use crate::contracts::types::{SYNTHETIC_RECOVERY_LONGFILE_CONTINUE, TextBlock};
    use crate::runtime::longfile_convergence::{self as longfile, ForcedRole};
    // A forced append or finalize is not the terminal tool, so under the
    // terminal-only latch or an armed forced terminal call it is not
    // issued: the stall clock still advances, nothing is charged.
    if terminal_only_enforced(engine) || forced_terminal::is_armed(engine) {
        longfile_register_completed_turn(engine);
        let config = engine.config();
        tracing::warn!(
            target: LOGGER,
            "DIAG query.longfile_convergence.skipped_terminal_only run={} tenant={}",
            config.run_id,
            config.tenant_id
        );
        return Ok(false);
    }
    longfile_register_completed_turn(engine);
    let Some(forced) = longfile::with_state(engine, |state, clock, lcx| {
        state.decide_next_forced_tool(lcx.rc, clock)
    }) else {
        return Ok(false);
    };
    // The decision stands but no single tool carries it (the host named
    // none for the role, or two): nothing is charged and nothing injected.
    let Some(forced_name) =
        longfile::with_state(engine, |_, _, lcx| longfile::forced_tool_name(lcx, forced))
    else {
        return Ok(false);
    };
    // The INCOMPLETE continue message; the forcing rides on the next
    // request's tool choice (the forced-tool slot takes the hint set here).
    let history = engine.history();
    let text = longfile::with_state(engine, |state, _, lcx| {
        state.build_continue_message(lcx, &history)
    })
    .map_err(|error| {
        PortError::exception(
            [
                "builtins.ValueError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            error.to_string(),
        )
    })?;
    let mut message = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(text))],
    );
    message.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.into(),
        Value::from(SYNTHETIC_RECOVERY_LONGFILE_CONTINUE),
    );
    engine.with_state_host(|s| s.history.push(message));
    longfile::with_state(engine, |state, clock, _| {
        state.set_force_next_tool(&forced_name);
        match forced {
            ForcedRole::AppendsPath => state.commit_forced_append(clock),
            ForcedRole::FinalizesPath => state.commit_forced_finalize(),
        }
    });
    crate::runtime::query::persist_snapshot(engine, cx).await?;
    out.emit(state_change_event(
        engine,
        match forced {
            ForcedRole::AppendsPath => "longfile_forced_append",
            ForcedRole::FinalizesPath => "longfile_forced_finalize",
        },
    ))
    .await?;
    Ok(true)
}

/// `longfile_convergence.register_completed_turn(engine)` (`:458`): a turn
/// that added no bytes moves the stall clock on.
pub fn longfile_register_completed_turn(engine: &QueryEngine) {
    let enabled = engine.rc().longfile_convergence_enabled;
    engine.with_state_host(|s| {
        let added = std::mem::take(&mut s.longfile_turn_added_bytes);
        if enabled && !added {
            s.turns_since_last_byte_adding_mutation += 1;
        }
    });
}

/// `_emit_state_change(engine, engine.state, engine.state, reason=...)`.
fn state_change_event(engine: &QueryEngine, reason: &str) -> TurnEvent {
    let state = engine.state();
    crate::runtime::query::turn_event(
        engine,
        EventType::StateChanged,
        match json!({"from": state.as_str(), "to": state.as_str(), "reason": reason}) {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    )
}

/// [`maybe_seal_longfile_at_voluntary_finish`] with its events yielded by
/// the drive the call runs on (the host's `async for`).
pub async fn maybe_seal_longfile_at_voluntary_finish_yielding(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<(), TurnError> {
    let mut sink = super::policies::TurnSink::new(engine, cx);
    let ran = maybe_seal_longfile_at_voluntary_finish(engine, cx, &mut sink).await;
    sink.finish(ran)
}

/// [`maybe_drive_longfile_convergence`] with its events yielded by the
/// drive the call runs on; its sentinel is the value.
pub async fn maybe_drive_longfile_convergence_yielding(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<bool, TurnError> {
    let mut sink = super::policies::TurnSink::new(engine, cx);
    let mut forced = false;
    let ran = maybe_drive_longfile_convergence(engine, cx, &mut sink)
        .await
        .map(|issued| forced = issued);
    sink.finish(ran)?;
    Ok(forced)
}

// ---- a consultation the host makes ------------------------------------------------

/// `async for evt in policy.apply(turn)` of one policy on `turn`, its
/// events yielded by the drive the call runs on.
pub async fn apply_policy_yielding(
    engine: &QueryEngine,
    cx: &CallCx,
    policy: &dyn crate::runtime::turn_policies::NativeTurnPolicy,
    turn: &crate::contracts::turn_policy::TurnContext,
) -> Result<(), TurnError> {
    let mut sink = super::policies::TurnSink::new(engine, cx);
    let ran = policy.apply(cx, turn, &mut sink).await;
    sink.finish(ran)
}

/// `async for evt in _CORE_TURN_POLICIES.apply(turn)` (`query.py:13740`):
/// the core's policies at `turn.coordinate`, in order, until one takes the
/// turn; `turn.outcome` is what the consultation granted.
pub async fn apply_core_policies_yielding(
    engine: &QueryEngine,
    cx: &CallCx,
    turn: &mut crate::contracts::turn_policy::TurnContext,
) -> Result<(), TurnError> {
    apply_core_policies_reporting(engine, cx, turn, Arc::new(|_| {})).await
}

/// What a consultation driven by its caller has written so far, told
/// before each of its events: the flags and the outcome `turn.outcome` is
/// now, and that outcome's cell (`TurnOutcomeCell::same_cell` tells a new
/// one from the one told before). The reference's policies write into the
/// caller's `TurnContext` as they go, so a consumer of the events reads
/// there what was written before each one.
pub type ConsultationReport = Arc<
    dyn Fn(
            &(
                crate::contracts::turn_policy::TurnFlags,
                crate::contracts::turn_policy::TurnOutcomeCell,
            ),
        ) + Send
        + Sync,
>;

/// The drive's sink, telling `report` the consultation's state before each
/// event. The events go out as the policies made them: a consultation its
/// caller drives yields the reference's generator's events, which the
/// run's projection (`_project_public_turn_event`) has not touched.
struct ReportingSink<'s, 'a> {
    inner: &'s mut crate::runtime::turn_policies::DriveSink<'a>,
    flags: crate::contracts::turn_policy::TurnFlagsCell,
    outcome: Arc<crate::exec::lock::LevelLock<crate::contracts::turn_policy::TurnOutcomeCell>>,
    report: ConsultationReport,
}

impl crate::runtime::turn_policies::EventSink for ReportingSink<'_, '_> {
    fn emit(
        &mut self,
        event: TurnEvent,
    ) -> futures::future::BoxFuture<'_, Result<(), crate::exec::emitter::Closed>> {
        let outcome = self.outcome.with(|cell| cell.clone());
        (self.report)(&(self.flags.snapshot(), outcome));
        self.inner.emit(event)
    }
}

/// [`apply_core_policies_yielding`], telling `report` before each event.
pub async fn apply_core_policies_reporting(
    engine: &QueryEngine,
    cx: &CallCx,
    turn: &mut crate::contracts::turn_policy::TurnContext,
    report: ConsultationReport,
) -> Result<(), TurnError> {
    let registry = super::policies::skeleton_core_policies(engine);
    let mut sink = crate::runtime::turn_policies::DriveSink::new(cx);
    let current = Arc::new(crate::exec::lock::LevelLock::new(
        crate::exec::lock::Level::Cell,
        turn.outcome.clone(),
    ));
    let ran = {
        let mut reporting = ReportingSink {
            inner: &mut sink,
            flags: turn.flags.clone(),
            outcome: current.clone(),
            report,
        };
        let now = current.clone();
        registry
            .apply_observed(cx, turn, &mut reporting, &move |cell| {
                now.with(|slot| *slot = cell.clone());
            })
            .await
    };
    ran.map_err(TurnError::from)
}

/// [`apply_policy_yielding`], telling `report` before each event.
pub async fn apply_policy_reporting(
    cx: &CallCx,
    policy: &dyn crate::runtime::turn_policies::NativeTurnPolicy,
    turn: &crate::contracts::turn_policy::TurnContext,
    report: ConsultationReport,
) -> Result<(), TurnError> {
    let mut sink = crate::runtime::turn_policies::DriveSink::new(cx);
    let ran = {
        let mut reporting = ReportingSink {
            inner: &mut sink,
            flags: turn.flags.clone(),
            outcome: Arc::new(crate::exec::lock::LevelLock::new(
                crate::exec::lock::Level::Cell,
                turn.outcome.clone(),
            )),
            report,
        };
        policy.apply(cx, turn, &mut reporting).await
    };
    ran.map_err(TurnError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::{TextBlock, ToolUseBlock};

    fn assistant(blocks: Vec<ContentBlock>) -> Message {
        Message::new(MessageRole::Assistant, blocks)
    }

    fn tool_use(name: &str) -> ContentBlock {
        ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: format!("id-{name}"),
            name: name.into(),
            arguments_json: "{}".into(),
        })
    }

    #[test]
    fn prose_after_the_last_work_is_the_answer() {
        let history: crate::ports::history::HistorySnapshot = vec![
            assistant(vec![tool_use("Bash")]),
            assistant(vec![ContentBlock::Text(TextBlock::new(
                "The answer is here.",
            ))]),
            assistant(vec![tool_use("tool:Finalize")]),
        ]
        .into();
        assert!(prose_after_work(&history, "Finalize", 5));
        assert!(!prose_after_work(&history, "Finalize", 500));
        // Narration before the work is not the answer.
        let history: crate::ports::history::HistorySnapshot = vec![
            assistant(vec![ContentBlock::Text(TextBlock::new("Let me look."))]),
            assistant(vec![tool_use("Bash")]),
        ]
        .into();
        assert!(!prose_after_work(&history, "Finalize", 1));
    }

    #[test]
    fn terminal_names_are_exact_after_the_prefix() {
        assert!(is_terminal_tool_name("tool:Finalize", "Finalize"));
        assert!(!is_terminal_tool_name("FinalizeFile", "Finalize"));
    }
}

// ------------------------------------------------- the run's activity, kept

/// What the predicates of a run's end read off its history, kept with the
/// history and brought up to date by the messages appended since
/// ([`crate::ports::history::HistoryFact`]): which tools the run used and
/// where last, where it last refused an answer, where the assistant last
/// wrote prose of each length, and which successful terminal results it
/// holds. The predicates take a terminal tool's name and a floor of their
/// own, so this is an index they are read from, not their answers.
///
/// A position is the index of a content block among the blocks of this
/// run's messages, as the reference counts them
/// (`_has_visible_assistant_prose_after_work`).
#[derive(Default)]
pub struct RunActivity {
    /// The blocks of this run's messages taken so far.
    blocks: i64,
    /// The position of the first block of the last message that refuses
    /// an answer (`_refuses_answer`).
    last_refusal: Option<i64>,
    /// A tool's name, as a call or a result carries it, to the position of
    /// its last block: a `ToolUseBlock`, or a result named by its own
    /// metadata or by the call it answers.
    last_by_name: std::collections::HashMap<String, i64>,
    /// The results without a name of their own whose call this run had not
    /// made when they were taken, by call id: a call made later names them.
    unnamed: std::collections::HashMap<String, Unnamed>,
    /// `tool_names_by_call_id` over this run's messages: the first call of
    /// an id wins.
    run_calls: std::collections::HashMap<String, String>,
    /// The same over the whole history (`tool_name_for_result`).
    all_calls: std::collections::HashMap<String, String>,
    /// The assistant's prose blocks, each `(position, characters)`, without
    /// those a later block is at least as long as: characters fall and
    /// positions rise along the list, so the last block of at least a given
    /// length is the last entry that long.
    prose: Vec<(i64, usize)>,
    /// A successful result carrying the terminal mark is in this run.
    terminal_result: bool,
    /// The names of the tools such results answered, as far as the call
    /// was in the history when the result was taken.
    terminal_result_names: std::collections::HashSet<String>,
    /// The call ids of such results whose call was not there yet.
    terminal_result_pending: Vec<String>,
}

/// Where the results of one call id that no call named yet were last seen.
#[derive(Clone, Copy)]
struct Unnamed {
    last: i64,
    /// The last of them without the terminal mark: activity when no call
    /// ever names the id.
    last_unmarked: Option<i64>,
}

impl crate::ports::history::HistoryFact for RunActivity {
    fn take(&mut self, _index: usize, message: &Arc<Message>) {
        // `tool_name_for_result` reads the whole history, seeded turns
        // included.
        for block in &message.content_blocks {
            if let ContentBlock::ToolUse(call) = block
                && !self.all_calls.contains_key(&call.tool_call_id)
            {
                self.all_calls
                    .insert(call.tool_call_id.clone(), call.name.clone());
            }
        }
        // `_this_run_messages`: everything else is of this run only.
        if message
            .metadata
            .get(crate::contracts::types::SESSION_HISTORY_SEED_METADATA_KEY)
            == Some(&Value::Bool(true))
        {
            return;
        }
        // `tool_names_by_call_id` is built before the walk: a call names
        // the results of its own message too, whatever their order.
        for block in &message.content_blocks {
            if let ContentBlock::ToolUse(call) = block
                && !self.run_calls.contains_key(&call.tool_call_id)
            {
                self.run_calls
                    .insert(call.tool_call_id.clone(), call.name.clone());
            }
        }
        if refuses_answer(message) {
            self.last_refusal = Some(self.blocks);
        }
        let prose_counts = message.role == MessageRole::Assistant
            && message.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
                != Some(&Value::Bool(true));
        for block in &message.content_blocks {
            let at = self.blocks;
            match block {
                ContentBlock::ToolUse(call) => {
                    self.last_by_name.insert(call.name.clone(), at);
                }
                ContentBlock::ToolResult(result) => {
                    let named = result
                        .metadata
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .or_else(|| self.run_calls.get(&result.tool_call_id).map(String::as_str));
                    let marked =
                        result.metadata.get(TERMINAL_TOOL_METADATA_KEY) == Some(&Value::Bool(true));
                    match named {
                        Some(name) => {
                            self.last_by_name.insert(name.to_string(), at);
                        }
                        None => {
                            let seen = self.unnamed.entry(result.tool_call_id.clone()).or_insert(
                                Unnamed {
                                    last: at,
                                    last_unmarked: None,
                                },
                            );
                            seen.last = at;
                            if !marked {
                                seen.last_unmarked = Some(at);
                            }
                        }
                    }
                    if marked && !result.is_error {
                        self.terminal_result = true;
                        match self.all_calls.get(&result.tool_call_id) {
                            Some(name) => {
                                self.terminal_result_names.insert(name.clone());
                            }
                            None => self
                                .terminal_result_pending
                                .push(result.tool_call_id.clone()),
                        }
                    }
                }
                ContentBlock::Text(text) if prose_counts => {
                    let stripped = py_strip(&text.text);
                    // The characters of plain ASCII are its bytes.
                    let chars = if stripped.is_ascii() {
                        stripped.len()
                    } else {
                        stripped.chars().count()
                    };
                    if chars > 0 {
                        while self.prose.last().is_some_and(|(_, c)| *c <= chars) {
                            self.prose.pop();
                        }
                        self.prose.push((at, chars));
                    }
                }
                _ => {}
            }
            self.blocks += 1;
        }
    }
}

impl RunActivity {
    /// The position of the run's last non-terminal tool activity or
    /// refusal of an answer, with `terminal_tool` the terminal tool.
    fn last_work(&self, terminal_tool: &str) -> Option<i64> {
        let by_name = self
            .last_by_name
            .iter()
            .filter(|(name, _)| !is_terminal_tool_name(name, terminal_tool))
            .map(|(_, at)| *at);
        // A call made after the result names it, as the map built over the
        // whole run does; one that never came leaves the result's own mark.
        let unnamed =
            self.unnamed
                .iter()
                .filter_map(|(call_id, seen)| match self.run_calls.get(call_id) {
                    Some(name) => {
                        (!is_terminal_tool_name(name, terminal_tool)).then_some(seen.last)
                    }
                    None => seen.last_unmarked,
                });
        by_name.chain(unnamed).chain(self.last_refusal).max()
    }

    /// `_run_did_non_terminal_work`.
    pub fn did_non_terminal_work(&self, terminal_tool: &str) -> bool {
        self.last_work(terminal_tool).is_some()
    }

    /// `_has_visible_assistant_prose_after_work`.
    pub fn prose_after_work(&self, terminal_tool: &str, min_chars: i64) -> bool {
        let floor = usize::try_from(min_chars.max(1)).unwrap_or(usize::MAX);
        let long_enough = self.prose.partition_point(|(_, chars)| *chars >= floor);
        let latest_prose = long_enough
            .checked_sub(1)
            .and_then(|at| self.prose.get(at))
            .map_or(-1, |(at, _)| *at);
        latest_prose > self.last_work(terminal_tool).unwrap_or(-1)
    }

    /// `_history_has_terminal_tool_result`.
    pub fn has_terminal_tool_result(&self, expected: Option<&str>) -> bool {
        let Some(expected) = expected else {
            return self.terminal_result;
        };
        self.terminal_result_names.contains(expected)
            || self
                .terminal_result_pending
                .iter()
                .any(|call_id| self.all_calls.get(call_id).map(String::as_str) == Some(expected))
    }
}
