// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: one stream attempt
//! of an assistant message.
//!
//! [`drive_one_stream`] is `_drive_one_stream` (`query.py:4952`), called by
//! the turn's loop (`super::stream_one_assistant_message`) once per attempt
//! of the inner recovery loop (`query.py:3746-3754`). It reads the provider
//! stream into a [`StreamAttemptResult`] (`_StreamAttemptResult`,
//! `query.py:4882`) and emits the frames of the round; the loop decides what
//! the round means. What the area has not built yet - a thinking block, a
//! tool call, a finish other than `stop`, the loop guard - is refused as
//! [`TurnError::Unbuilt`], never answered differently.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{RoundContext, obj, turn_event, yield_event};
use crate::contracts::llm::{LLMRequest, ProviderDeltaKind};
use crate::contracts::types::{ContentBlock, Message, MessageRole, TextBlock, ToolCall};
use crate::exec::cancel::cancellable_task;
use crate::exec::timeout::{Timed, timeout_task};
use crate::ports::drive::CallCx;
use crate::ports::llm::StreamItem;
use crate::runtime::context::budgets::derive_budgets;
use crate::runtime::context::compaction::estimate::estimate_history_tokens_both;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::query::request;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::request_budget::{
    estimate_request_prompt_tokens_from, fit_request_to_prompt_tokens,
};

/// `_StreamAttemptResult` (`query.py:4882`): what one attempt read.
#[derive(Clone, Debug, Default)]
pub struct StreamAttemptResult {
    /// `result.finish_reason`: `None` for a stream that ended without a
    /// finish, or one the stop flag cut short.
    pub finish_reason: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub text_buffer: String,
    pub reasoning_buffer: String,
    /// The provider's opaque reasoning records for this message.
    pub reasoning_items: Vec<Map<String, Value>>,
    /// Where the live stream cut the prose into a collapsed narration and
    /// the answer behind it, in characters of `text_buffer`; 0 for no cut.
    pub narration_prefix_chars: usize,
}

/// How an attempt ended.
#[derive(Debug)]
pub enum AttemptEnd {
    /// The provider's stream ended (with or without a finish).
    Finished,
    /// The provider raised (`except Exception as exc`, `query.py:3792`).
    Raised(crate::ports::PortError),
}

/// `_split_answer_text_blocks(text, narration_prefix_chars)`
/// (`query.py:3512`): the durable text block(s) of a message's prose.
pub fn split_answer_text_blocks(
    text: &str,
    narration_prefix_chars: usize,
) -> Result<Vec<ContentBlock>, TurnError> {
    if narration_prefix_chars > 0 && narration_prefix_chars < text.chars().count() {
        return Err(TurnError::unbuilt(
            "stream",
            "_split_answer_text_blocks with a narration prefix",
        ));
    }
    Ok(vec![ContentBlock::Text(TextBlock::new(text))])
}

/// `_strip_stream_repeat(engine, stream_result)` (`query.py:1254`), the
/// `stream_repeat_guard` the loop offers at `stream_settled`. The loop guard
/// is refused by [`drive_one_stream`] before a round gets here, so no
/// round reaches it with a repeat to strip.
pub fn strip_stream_repeat(
    _engine: &QueryEngine,
    _result: &mut StreamAttemptResult,
) -> Result<Option<(String, i64)>, TurnError> {
    Err(TurnError::unbuilt("stream", "_strip_stream_repeat"))
}

/// `_drive_one_stream` (`query.py:4952-5770`) for a provider stream of text
/// blocks ending in `end_turn`, without tools.
///
/// It advertises the (empty) tool surface, places the cache breakpoints,
/// carries the observability context and reads the stream under the idle
/// watchdog. A thinking block, a tool call, a finish other than `stop` and
/// the loop guard are refused as not built.
pub async fn drive_one_stream(
    engine: &QueryEngine,
    cx: &mut CallCx,
    context: &RoundContext,
    result: &mut StreamAttemptResult,
    _previous_tool_results_ready_at: Option<f64>,
) -> Result<AttemptEnd, TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let history = &context.history;
    let estimate = &context.estimate;
    // The loop guard cuts a repeating tail while the stream is read
    // (`runtime/loop_guard.py`); it is the stream area's.
    if rc.loop_guard_enabled {
        return Err(TurnError::unbuilt(
            "stream",
            "the loop guard over the streamed text",
        ));
    }
    let model = engine.effective_model_name();
    // The request: system sections, then the history as it is; sized on
    // the round's one estimate.
    let budgets = derive_budgets(&rc);
    let max_output_tokens =
        1.max((budgets.max_context as f64 * rc.llm_output_max_tokens_ratio) as i64);
    let mut messages: Vec<Arc<Message>> = Vec::with_capacity(history.len() + 1);
    let body: Vec<&str> = config
        .system_prompt_sections
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let mut system_tokens = 0;
    if !config.system_prompt_sections.is_empty() && !body.is_empty() {
        let system = Arc::new(Message::new(
            MessageRole::System,
            vec![ContentBlock::Text(TextBlock::new(body.join("\n\n")))],
        ));
        system_tokens = estimate_history_tokens_both(std::iter::once(&system), &rc).1;
        messages.push(system);
    }
    messages.extend(history.iter().cloned());
    // `_normalize_outbound_system_messages`: a system message past the
    // first is turned into a user one (the context area's); the skeleton
    // refuses a history that carries one.
    if messages
        .iter()
        .skip(1)
        .any(|m| m.role == MessageRole::System)
    {
        return Err(TurnError::unbuilt(
            "context",
            "_normalize_outbound_system_messages over a non-leading system message",
        ));
    }
    // `apply_system_and_3(full_messages)` (`query.py:5036`).
    let cache_breakpoints: Vec<crate::contracts::llm::CacheBreakpoint> =
        crate::runtime::prompt_caching::placements(messages.len(), |i| {
            messages[i].role == MessageRole::System
        })
        .into_iter()
        .map(
            |(index, placement)| crate::contracts::llm::CacheBreakpoint {
                message_index: index as i64,
                cache_control_type: crate::contracts::llm::CacheControlType::FiveMinutes,
                rationale: placement.as_str().to_string(),
            },
        )
        .collect();
    // `_with_turn_context` (`query.py:5037`).
    if config.turn_context_provider.is_some() {
        return Err(TurnError::unbuilt(
            "policies",
            "_with_turn_context with a provider",
        ));
    }
    // The forced-tool slot (`query.py:5057-5205`): a precondition, a
    // forced terminal call, a convergence hint or a read-back gate may
    // claim it, and each may only name a tool this request advertises.
    // Not built over a surface with tools; refused while any of them could
    // want the slot.
    if !context.tools.is_empty() {
        refuse_forced_tool_slot(engine, &config)?;
    }
    // The calls this request comes back with are judged against what it
    // offered (`query.py:5209-5212`).
    let advertised: std::collections::BTreeSet<String> =
        context.tools.iter().map(|t| t.name.clone()).collect();
    let discovered: std::collections::BTreeSet<String> = engine
        .context_manager()
        .discovered_tool_names()
        .into_iter()
        .collect();
    engine
        .slots()
        .with_unwitnessed(|slots: &mut crate::runtime::tool_deferral::DeferralSlots| {
            slots.advertised_tool_names = Some(advertised);
            slots.discovered_when_advertised = discovered;
        });
    for seed_event in crate::runtime::tool_deferral::seed_group_events(engine, cx)? {
        yield_event(engine, cx, seed_event).await?;
    }
    // `tool_surface_advertised` (`query.py:5212-5223`), claimed once the
    // event was handed over.
    let (advert, described) = tool_surface_advertisement(engine, cx, &context.tools)?;
    yield_event(engine, cx, advert).await?;
    if let Some((digest, audience)) = described {
        crate::runtime::tool_surface::note_surface_described(&digest, &audience);
    }
    // The calibration is bound to the model it was measured on
    // (`query.py:5226-5231`).
    let calibration_model = engine.with_state(cx, |s| s.token_estimate_calibration_model.clone());
    if calibration_model != model {
        let baseline = engine.with_state(cx, |s| s.token_estimate_calibration_baseline);
        engine.set_token_estimate_calibration(baseline, &model);
    }
    let rc = engine.rc();
    let request = request::build_llm_request(request::RequestArgs {
        model: model.clone(),
        messages,
        max_tokens: max_output_tokens,
        thinking_enabled: Some(engine.effective_thinking_enabled()),
        reasoning_effort: Some(engine.effective_reasoning_effort()),
        cache_breakpoints: Some(cache_breakpoints),
        tools: context.tools.to_vec(),
        // `_observability_context(engine, call_purpose="run", ...)` (`query.py:1675`).
        observability: Some(crate::contracts::llm::LLMObservabilityContext {
            tenant_id: Some(config.tenant_id.clone()),
            run_id: Some(config.run_id.clone()),
            parent_run_id: config.parent_run_id.clone(),
            session_id: Some(config.session_id.clone()),
            principal_id: None,
            agent_id: config.subagent_id.clone(),
            call_purpose: Some("run".into()),
            // `_provider_call_category` (`query.py:1952`).
            call_category: Some(
                if config.parent_run_id.is_some() {
                    "subagent_call"
                } else {
                    "agent_call"
                }
                .into(),
            ),
            cache_key: config.cache_key.clone(),
        }),
        ..request::RequestArgs::default()
    })
    .map_err(|e| TurnError::Internal(e.to_string()))?;
    let raw_estimate = estimate.uncalibrated
        + system_tokens
        + crate::runtime::request_budget::request_surface_tokens(&request.tools, &rc);
    let prompt_tokens =
        estimate_request_prompt_tokens_from(&request, &rc, estimate.uncalibrated + system_tokens);
    let request = fit_request_to_prompt_tokens(request, &rc, prompt_tokens).map_err(|e| {
        TurnError::unbuilt(
            "stream",
            format!("a request that does not fit the window: {e}"),
        )
    })?;

    // `_record_step_settings` (`query.py:5323`), after the fit.
    let settings = record_step_settings(engine, cx, &request, EMPTY_SURFACE_DIGEST, None)?;
    if rc.step_settings_event_enabled {
        let evt = turn_event(
            engine,
            EventType::StepSettings,
            obj(serde_json::to_value(&settings).unwrap_or(Value::Null)),
        );
        yield_event(engine, cx, evt).await?;
    }
    let overhead = crate::runtime::request_budget::estimate_request_overhead_tokens_uncalibrated(
        &request, &rc,
    );
    let dispatched = engine.history();
    let request_model = request.model.clone();
    engine.with_state(cx, |s| {
        s.last_fitted_request_max_tokens = Some(request.max_tokens);
        s.last_dispatched_prompt = Some((request_model.clone(), raw_estimate));
        s.dispatched_history = Some(dispatched);
        s.request_overhead_tokens_raw = overhead;
    });
    let calibration_request = request.clone();

    let llm = cx.ports().llm.clone();
    // `result.reasoning_items` (`query.py:4927`): the opaque reasoning
    // records every delta may carry, kept for the assistant message.
    let text = &mut result.text_buffer;
    let reasoning = &mut result.reasoning_buffer;
    let reasoning_items = &mut result.reasoning_items;
    let mut stream = match cancellable_task(cx.cancel(), llm.stream_with_tools(cx, request)).await?
    {
        Ok(stream) => stream,
        Err(e @ crate::ports::PortError::Exception(_)) => {
            return Ok(AttemptEnd::Raised(e));
        }
        Err(other) => return Err(other.into()),
    };
    let mut open: Option<(i64, ProviderDeltaKind)> = None;
    let mut stop_reason: Option<String> = None;
    let mut kind: Option<crate::ports::llm::StreamKind> = None;
    // `_iter_with_idle_watchdog(_as_provider_deltas(upstream), ...)`
    // (`query.py:5429-5435`): every wait for the next delta has its budget.
    let timer_handle = engine.timer();
    let timer: &dyn crate::exec::clock::Timer = &**timer_handle;
    let mut watchdog = IdleWatchdog::new(&rc, first_delta_budget(&calibration_request, &rc));
    loop {
        let (active, window) = watchdog.budget();
        let began = timer.now();
        let mut waited = false;
        // The next item that is a delta: the others (`message_start`,
        // `content_block_start`, unknown events, items of the other kind)
        // are read within the same wait.
        let item = loop {
            let delay = wait_delay(active, began, timer, waited);
            waited = true;
            let outcome = match delay {
                Some(delay) => {
                    cancellable_task(cx.cancel(), timeout_task(timer, delay, stream.next(cx)))
                        .await?
                }
                None => Timed::Done(cancellable_task(cx.cancel(), stream.next(cx)).await?),
            };
            let next = match outcome {
                Timed::Elapsed => {
                    return Ok(AttemptEnd::Raised(watchdog.idle_error(active, window)));
                }
                Timed::Done(next) => next,
            };
            let item = match next {
                Ok(item) => item,
                Err(error) => return failed_attempt(error),
            };
            let Some(item) = item else { break None };
            // The first item decides the kind (`query.py:13650-13665`).
            let k = item.kind();
            if *kind.get_or_insert(k) != k {
                continue;
            }
            if yields_delta(&item) {
                break Some(item);
            }
        };
        let Some(item) = item else { break };
        watchdog.observe(&item, timer.now());
        // `if engine.stop_requested: break` (`query.py:5436`), the first
        // statement of every iteration over the provider's deltas.
        if engine.stop_requested() {
            break;
        }
        match item {
            StreamItem::Event(ev) => match ev.name.as_str() {
                // `stream_events_to_provider_deltas`: a block's stop is an
                // empty text delta, a delta of kind `thinking` is reasoning.
                "content_block_stop" => {
                    content_delta(engine, cx, &mut open, ProviderDeltaKind::Text, text, "").await?;
                }
                "content_block_delta" => {
                    let delta = ev.payload.get("text").and_then(Value::as_str).unwrap_or("");
                    if ev.payload.get("kind").and_then(Value::as_str) == Some("thinking") {
                        content_delta(
                            engine,
                            cx,
                            &mut open,
                            ProviderDeltaKind::Thinking,
                            reasoning,
                            delta,
                        )
                        .await?;
                    } else {
                        content_delta(engine, cx, &mut open, ProviderDeltaKind::Text, text, delta)
                            .await?;
                    }
                }
                // `if delta.kind is usage and delta.usage` (`query.py:5470`):
                // an empty envelope is not one.
                "usage" if !ev.payload.is_empty() => {
                    if let Err(error) = add_usage(engine, cx, &calibration_request, &ev.payload) {
                        return failed_attempt(error);
                    }
                }
                "message_stop" => {
                    // `_normalise_finish_reason(str(value).lower())`
                    // (`llm/delta_bridge.py`); no reason is `stop`.
                    let finish = ev.payload.get("stop_reason").map_or(
                        crate::contracts::llm::FinishReason::Stop,
                        crate::runtime::llm::delta_bridge::finish_reason_of_value,
                    );
                    stop_reason = Some(finish.as_str().to_string());
                    // The finish delta ends the iteration (`query.py:5468`):
                    // what the provider sends after it is not read.
                    break;
                }
                name @ ("tool_use_start" | "tool_use_input_delta" | "tool_use_stop") => {
                    return Err(TurnError::unbuilt(
                        "stream",
                        format!("the provider event {name:?}"),
                    ));
                }
                // Unknown events are ignored, telemetry only.
                _ => {}
            },
            StreamItem::Delta(d) => {
                // `if delta.reasoning_items: result.reasoning_items.extend(...)`
                // (`query.py:5439`), before the delta's kind is looked at.
                if let Some(items) = d.reasoning_items.as_ref() {
                    reasoning_items.extend(items.iter().cloned());
                }
                match d.kind {
                    ProviderDeltaKind::Text => {
                        content_delta(
                            engine,
                            cx,
                            &mut open,
                            ProviderDeltaKind::Text,
                            text,
                            d.content.as_deref().unwrap_or(""),
                        )
                        .await?;
                    }
                    ProviderDeltaKind::Thinking => {
                        content_delta(
                            engine,
                            cx,
                            &mut open,
                            ProviderDeltaKind::Thinking,
                            reasoning,
                            d.content.as_deref().unwrap_or(""),
                        )
                        .await?;
                    }
                    ProviderDeltaKind::Usage => {
                        if let Some(u) = d.usage.as_ref().filter(|u| !u.is_empty())
                            && let Err(error) = add_usage(engine, cx, &calibration_request, u)
                        {
                            return failed_attempt(error);
                        }
                    }
                    ProviderDeltaKind::Finish => {
                        // `result.finish_reason = delta.finish_reason; break`.
                        stop_reason = d.finish_reason.map(|f| f.as_str().to_string());
                        break;
                    }
                    // A transport heartbeat: it resets the watchdog and is
                    // nothing else (`query.py:5436-5747` has no branch for it).
                    ProviderDeltaKind::Progress => {}
                    other => {
                        return Err(TurnError::unbuilt("stream", format!("a {other:?} delta")));
                    }
                }
            }
        }
    }
    // Leaving the iteration drops the provider's stream, as the reference
    // leaves its generator behind at the `break`.
    drop(stream);
    // The finish reason of the round (`result.finish_reason`): `None` when
    // the stream ended without a finish or the stop flag cut it short;
    // `stop` is the model's own end of turn.
    if let Some(finish) = stop_reason.as_deref()
        && finish != "stop"
    {
        return Err(TurnError::unbuilt(
            "stream",
            format!("a round that stopped with {finish:?}"),
        ));
    }
    // Every exit closes a block still open (`query.py:5748-5768`).
    if let Some((idx, kind)) = open.take() {
        close_block(engine, cx, idx, kind).await?;
    }
    result.finish_reason = stop_reason;
    Ok(AttemptEnd::Finished)
}

/// Whatever could claim the forced-tool slot of a request (`query.py:
/// 5057-5205`): a run-level tool precondition, a forced terminal call, the
/// convergence driver's hint, a pending read-back. Refused loudly rather
/// than a request sent without the choice the reference would force.
fn refuse_forced_tool_slot(
    engine: &QueryEngine,
    config: &crate::runtime::query_engine::QueryEngineConfig,
) -> Result<(), TurnError> {
    let claim = if !config.tool_preconditions.is_empty() {
        Some("a run-level tool precondition")
    } else if crate::runtime::forced_terminal::request_mode(engine).is_some() {
        Some("a forced terminal call")
    } else if engine.slots().with_unwitnessed(
        |state: &mut crate::runtime::longfile_convergence::LongfileState| {
            state.peek_force_next_tool().is_some()
        },
    ) {
        Some("the convergence driver's forced tool")
    } else if engine.slots().with_unwitnessed(
        |state: &mut crate::runtime::pending_reads::PendingReadsState| !state.paths.is_empty(),
    ) {
        Some("the read-back gate")
    } else {
        None
    };
    match claim {
        Some(what) => Err(TurnError::unbuilt(
            "stream",
            format!("the forced-tool slot of a request with tools, claimed by {what}"),
        )),
        None => Ok(()),
    }
}

/// `_tool_surface_advertised_payload(engine, context)` (`query.py:1969`):
/// the exact tool list sent to the provider, why each tool is on it and the
/// roles it carries, with the descriptions on the first advertisement of a
/// surface to each reader; and the claim to record once it was handed over.
fn tool_surface_advertisement(
    engine: &QueryEngine,
    cx: &mut CallCx,
    tools: &[crate::contracts::types::ToolDefinition],
) -> Result<(TurnEvent, Option<(String, String)>), TurnError> {
    let config = engine.config();
    let policy = engine.effective_tool_policy();
    let roles = &config.tool_roles;
    let discovered = engine.context_manager().discovered_tool_names();
    let discovered_set: std::collections::HashSet<&str> =
        discovered.iter().map(String::as_str).collect();
    let forced_pins: std::collections::BTreeSet<String> =
        policy.forced_pinned.iter().cloned().collect();
    let configured_pins: std::collections::BTreeSet<String> = config
        .tool_visibility_policy
        .pinned
        .iter()
        .cloned()
        .collect();
    let deferral = engine.with_state(cx, |s| s.deferral.tool_deferral.clone());
    let surface = crate::runtime::tool_surface::read_tool_surface(tools);
    let audience = if config.session_id.is_empty() {
        config.run_id.clone()
    } else {
        config.session_id.clone()
    };
    let describe =
        crate::runtime::tool_surface::surface_needs_describing(&surface.digest, &audience);
    let mut entries: Vec<Value> = Vec::with_capacity(tools.len());
    for tool in tools {
        let mut sources: Vec<&str> = Vec::new();
        if discovered_set.contains(tool.name.as_str()) {
            sources.push("discovered");
        }
        if configured_pins.contains(&tool.name) {
            sources.push("configured_pin");
        }
        if forced_pins.contains(&tool.name) {
            sources.push("forced_pin");
        }
        if sources.is_empty() {
            sources.push("retrieved_or_visible");
        }
        let mut role_names: Vec<&str> = roles
            .roles_of(Some(&tool.name))
            .iter()
            .map(|role| role.as_str())
            .collect();
        role_names.sort_unstable();
        let mut entry = obj(json!({
            "name": tool.name,
            "sources": sources,
            "roles": role_names,
        }));
        if describe {
            entry.insert("description".into(), Value::from(tool.description.clone()));
        }
        entries.push(Value::Object(entry));
    }
    let advertised: std::collections::BTreeSet<String> = surface.names.iter().cloned().collect();
    let groups: Vec<Value> = crate::runtime::tool_deferral::tool_group_states(
        engine,
        cx,
        deferral.as_ref(),
        &advertised,
    )?
    .into_iter()
    .map(|(name, load, state)| json!({"name": name, "load": load, "state": state}))
    .collect();
    let argument_names: std::collections::BTreeMap<&str, &[String]> = config
        .tool_roles
        .argument_aliases()
        .map(|(slot, names)| (slot.as_str(), names))
        .collect();
    let payload = obj(json!({
        "turn_id": engine.turn_id(),
        "tool_count": surface.names.len(),
        "tool_names": surface.names,
        "tool_surface_digest": surface.digest,
        "tool_surface_described": describe,
        "discovered_tool_names": discovered,
        "configured_pinned_tool_names": configured_pins,
        "forced_pinned_tool_names": forced_pins,
        "deferred_tool_groups": deferral.as_ref().map(|d| d.deferred_groups.clone()).unwrap_or_default(),
        "deferred_tool_count": deferral.as_ref().map_or(0, |d| d.deferred_names.len()),
        "tool_deferral_reasons": deferral.as_ref().map(|d| d.reasons.clone()).unwrap_or_default(),
        "tool_groups": groups,
        "retrieval_top_k": config.rc.tool_retrieval_top_k,
        "argument_names": argument_names,
        "tools": entries,
    }));
    let claim = describe.then(|| (surface.digest.clone(), audience));
    Ok((
        turn_event(engine, EventType::ToolSurfaceAdvertised, payload),
        claim,
    ))
}

/// `_first_delta_budget(request, rc)` (`query.py:6156`): a request that
/// asked for thinking may stay silent for the reasoning budget before its
/// first token.
pub fn first_delta_budget(
    request: &LLMRequest,
    rc: &crate::contracts::runtime_constants::LoopConstants,
) -> Option<f64> {
    (request.extra.get("enable_thinking") == Some(&Value::Bool(true)))
        .then_some(rc.llm_stream_reasoning_idle_timeout_seconds)
}

/// What is left of a wait's budget: all of it on the first read, the rest
/// of it after items that were not deltas; `None` for a budget without end.
fn wait_delay(
    active: f64,
    began: std::time::Duration,
    timer: &dyn crate::exec::clock::Timer,
    waited: bool,
) -> Option<std::time::Duration> {
    if !active.is_finite() && active > 0.0 {
        return None;
    }
    // `wait_for` with a timeout of zero or less times out at once.
    let budget = std::time::Duration::try_from_secs_f64(active).unwrap_or_default();
    if !waited {
        return Some(budget);
    }
    Some((began + budget).saturating_sub(timer.now()))
}

/// The state `_iter_with_idle_watchdog` (`query.py:6170`) keeps between two
/// deltas: which budget the next wait gets, and when the last delta came.
///
/// Contract, for a caller that reads a provider stream of its own (see
/// [`next_watched_delta`], which does all of it):
///
/// * before each wait for the next delta, [`IdleWatchdog::budget`] gives the
///   seconds the wait may last and the window they belong to (`first_token`
///   until the first non-progress delta when a first-delta budget was given,
///   `reasoning` while thinking deltas flow, `baseline` otherwise); an
///   infinite budget waits without end, zero or less times out at once;
/// * items that are not deltas (`message_start`, `content_block_start`,
///   unknown events, items of the stream's other kind) are read within the
///   same wait, they neither reset nor extend it;
/// * every delta is handed to [`IdleWatchdog::observe`] with the timer's
///   `now` before it is acted on: it logs the stall warning and moves the
///   windows;
/// * a wait that runs out ends the stream with [`IdleWatchdog::idle_error`]
///   (`LLMStreamIdleError`, classified `timeout`, retryable), raised where
///   the provider's own failure would be.
pub struct IdleWatchdog {
    idle_timeout: f64,
    stall_threshold: f64,
    reasoning_idle_timeout: f64,
    first_delta_timeout: Option<f64>,
    last_delta_at: Option<std::time::Duration>,
    in_reasoning_window: bool,
    awaiting_first_token: bool,
}

impl IdleWatchdog {
    /// A watchdog over the constants' idle, stall and reasoning budgets;
    /// `first_delta_timeout` is [`first_delta_budget`] of the request.
    pub fn new(
        rc: &crate::contracts::runtime_constants::LoopConstants,
        first_delta_timeout: Option<f64>,
    ) -> Self {
        Self {
            idle_timeout: rc.llm_stream_idle_timeout_seconds,
            stall_threshold: rc.llm_stream_stall_threshold_seconds,
            reasoning_idle_timeout: rc.llm_stream_reasoning_idle_timeout_seconds,
            first_delta_timeout,
            last_delta_at: None,
            in_reasoning_window: false,
            awaiting_first_token: first_delta_timeout.is_some(),
        }
    }

    /// The budget of the next wait and the window it belongs to.
    pub fn budget(&self) -> (f64, &'static str) {
        match self.first_delta_timeout {
            Some(first) if self.awaiting_first_token => {
                (first.max(self.idle_timeout), "first_token")
            }
            _ if self.in_reasoning_window => (self.reasoning_idle_timeout, "reasoning"),
            _ => (self.idle_timeout, "baseline"),
        }
    }

    /// A delta came at `now`: the stall warning, then the windows.
    pub fn observe(&mut self, item: &StreamItem, now: std::time::Duration) {
        let (active, window) = self.budget();
        if let Some(last) = self.last_delta_at {
            let gap = now.saturating_sub(last).as_secs_f64();
            if gap > self.stall_threshold {
                tracing::warn!(
                    target: "protocore.runtime.query",
                    "DIAG llm_stream.stall gap_s={gap:.1} stall_threshold_s={:.1} \
                     active_timeout_s={active:.1} window={window}",
                    self.stall_threshold
                );
            }
        }
        let kind = delta_kind(item);
        if kind == Some(ProviderDeltaKind::Thinking) {
            if !self.in_reasoning_window {
                tracing::warn!(
                    target: "protocore.runtime.query",
                    "DIAG llm_stream.reasoning_window_open idle_timeout_s={:.1} \
                     reasoning_idle_timeout_s={}",
                    self.idle_timeout,
                    crate::contracts::config::python_float_repr(self.reasoning_idle_timeout)
                );
            }
            self.in_reasoning_window = true;
        } else if kind == Some(ProviderDeltaKind::Progress) {
        } else if self.in_reasoning_window {
            tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG llm_stream.reasoning_window_close delta_kind={}",
                kind.map_or("text", ProviderDeltaKind::as_str)
            );
            self.in_reasoning_window = false;
        }
        if kind != Some(ProviderDeltaKind::Progress) {
            self.awaiting_first_token = false;
        }
        self.last_delta_at = Some(now);
    }

    /// `LLMStreamIdleError`, classified as a timeout the next provider may
    /// answer (`query.py:6237-6256`).
    pub fn idle_error(&self, active: f64, window: &str) -> crate::ports::PortError {
        use crate::contracts::llm::{
            LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason,
        };
        let message = format!(
            "LLM stream idle for >{active:.1}s (window={window}, last_delta_seen=thinking={}) \
             \u{2014} terminating",
            if self.in_reasoning_window {
                "True"
            } else {
                "False"
            }
        );
        let error = LlmError::new(
            LlmErrorKind::StreamIdle,
            message.clone(),
            None,
            Some(ProviderFailure::new(
                ProviderFailureReason::Timeout,
                true,
                "",
            )),
        );
        crate::ports::PortError::Exception(
            crate::ports::Raised::new(LlmErrorKind::StreamIdle.class_chain(), message)
                .with_native(Arc::new(error)),
        )
    }
}

/// What [`next_watched_delta`] read.
pub enum WatchedDelta {
    /// The next delta, already observed by the watchdog.
    Delta(StreamItem),
    /// The provider's stream ended.
    End,
    /// The wait ran out: the watchdog's idle error.
    Idle(crate::ports::PortError),
    /// The provider's stream raised.
    Failed(crate::ports::PortError),
}

/// `_iter_with_idle_watchdog(_as_provider_deltas(upstream), ...)`
/// (`query.py:5429-5435`, `:6170`) for one delta: waits for the next item
/// of `stream` that is a delta within the watchdog's budget, the stream's
/// kind decided by its first item (`kind`, `None` before it), and hands the
/// delta to the watchdog. A cancellation of the drive ends the wait as
/// [`TurnError::Cancelled`].
pub async fn next_watched_delta(
    watchdog: &mut IdleWatchdog,
    stream: &mut crate::ports::llm::ProviderStream,
    kind: &mut Option<crate::ports::llm::StreamKind>,
    cx: &CallCx,
    timer: &dyn crate::exec::clock::Timer,
) -> Result<WatchedDelta, TurnError> {
    let (active, window) = watchdog.budget();
    let began = timer.now();
    let mut waited = false;
    loop {
        let delay = wait_delay(active, began, timer, waited);
        waited = true;
        let outcome = match delay {
            Some(delay) => {
                cancellable_task(cx.cancel(), timeout_task(timer, delay, stream.next(cx))).await?
            }
            None => Timed::Done(cancellable_task(cx.cancel(), stream.next(cx)).await?),
        };
        let next = match outcome {
            Timed::Elapsed => return Ok(WatchedDelta::Idle(watchdog.idle_error(active, window))),
            Timed::Done(next) => next,
        };
        let item = match next {
            Ok(Some(item)) => item,
            Ok(None) => return Ok(WatchedDelta::End),
            Err(error) => return Ok(WatchedDelta::Failed(error)),
        };
        let k = item.kind();
        if *kind.get_or_insert(k) != k {
            continue;
        }
        if yields_delta(&item) {
            watchdog.observe(&item, timer.now());
            return Ok(WatchedDelta::Delta(item));
        }
    }
}

/// The kind of the `ProviderDelta` an item becomes, `None` for none.
fn delta_kind(item: &StreamItem) -> Option<ProviderDeltaKind> {
    match item {
        StreamItem::Delta(d) => Some(d.kind),
        StreamItem::Event(ev) => match ev.name.as_str() {
            "content_block_delta"
                if ev.payload.get("kind").and_then(Value::as_str) == Some("thinking") =>
            {
                Some(ProviderDeltaKind::Thinking)
            }
            "content_block_delta" | "content_block_stop" => Some(ProviderDeltaKind::Text),
            "tool_use_start" => Some(ProviderDeltaKind::ToolUseStart),
            "tool_use_input_delta" => Some(ProviderDeltaKind::ToolUseInput),
            "tool_use_stop" => Some(ProviderDeltaKind::ToolUseStop),
            "usage" => Some(ProviderDeltaKind::Usage),
            "message_stop" => Some(ProviderDeltaKind::Finish),
            _ => None,
        },
    }
}

/// Whether a stream item becomes a `ProviderDelta` of the reference
/// (`stream_events_to_provider_deltas`, `runtime/llm/delta_bridge.py:32`):
/// every delta does, and every event but `message_start`,
/// `content_block_start` and the unknown ones.
fn yields_delta(item: &StreamItem) -> bool {
    delta_kind(item).is_some()
}

/// How a raise inside the stream's iteration ends the round: an `Exception`
/// is the attempt's failure (`except Exception as exc`, `query.py:3791`),
/// anything else leaves the turn.
fn failed_attempt(error: crate::ports::PortError) -> Result<AttemptEnd, TurnError> {
    match error {
        e @ crate::ports::PortError::Exception(_) => Ok(AttemptEnd::Raised(e)),
        other => Err(other.into()),
    }
}

/// A usage envelope of the stream (`query.py:5470-5525`): the totals, and
/// when the provider reported the prompt, the observed size, the anchor and
/// the calibration; then the host's cache observer, whose raise is the
/// attempt's.
fn add_usage(
    engine: &QueryEngine,
    cx: &mut CallCx,
    request: &LLMRequest,
    usage: &Map<String, Value>,
) -> Result<(), crate::ports::PortError> {
    // `int(delta.usage.get(key, 0))`, in the reference's order; a value
    // `int()` refuses raises, as there.
    let n = |k: &str| usage.get(k).map_or(Ok(0), py_int);
    // `int(a or b or c)`: the first count that is truthy.
    let cache_read = [
        "cache_read_input_tokens",
        "cache_read_tokens",
        "cached_tokens",
    ]
    .iter()
    .filter_map(|k| usage.get(*k))
    .find(|v| crate::contracts::types::is_truthy(v))
    .map_or(Ok(0), py_int)?;
    let c = n("cache_creation_input_tokens")?;
    let i = n("input_tokens")?;
    let o = n("output_tokens")?;
    let r = cache_read;
    // `_charge_run_work_tokens` (`query.py:7124`): the tree's shared ledger,
    // minted if the run state has none, charged outside the state's lock.
    let rc = engine.rc();
    let allowances = crate::runtime::run_work_budget::RcAllowances::new(
        Some(rc.max_subagent_runs_per_tree),
        Some(rc.max_total_tokens_per_tree),
    );
    let ledger = engine
        .run_state()
        .with(|d| d.ensure_run_work_ledger(&allowances).clone());
    engine.with_state(cx, |s| {
        s.total_usage.add(i, o, r, c);
        if i > 0 {
            s.last_observed_prompt_tokens = i;
            // `note_observed_prompt` (`query_engine.py:4480`).
            if let Some(prefix) = s.dispatched_history.clone() {
                s.prompt_anchor = Some(crate::runtime::query_engine::state::PromptAnchor {
                    model: request.model.clone(),
                    prompt_tokens: i,
                    prefix,
                });
            }
        }
    });
    ledger.charge_tokens(i, o);
    if i > 0 {
        calibrate_token_estimate(engine, request, i);
    }
    // `observer.record_run_cache_hit_rate(...)` (`query.py:5515-5525`),
    // outside every lock; the count is that of the placement hints on the
    // request (`request.extra["cache_breakpoints"]`).
    let config = engine.config();
    if let Some(observer) = config.cache_observer.as_ref() {
        let breakpoints = request
            .extra
            .get("cache_breakpoints")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        observer.record_run_cache_hit_rate(
            cx,
            &config.tenant_id,
            r,
            i,
            i64::try_from(breakpoints).unwrap_or(i64::MAX),
        )?;
    }
    Ok(())
}

/// `int(value)` of a usage count: an integer as it is, a float truncated
/// toward zero, a bool as 0 or 1, a string parsed as a base-10 literal
/// (surrounding whitespace, a sign and single underscores between digits
/// allowed); anything else raises as `int()` does.
fn py_int(value: &Value) -> Result<i64, crate::ports::PortError> {
    let raise = |class: &str, message: String| {
        crate::ports::PortError::exception(
            [
                format!("builtins.{class}"),
                "builtins.Exception".to_owned(),
                "builtins.BaseException".to_owned(),
            ],
            message,
        )
    };
    let type_error = |name: &str| {
        raise(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, \
                 not '{name}'"
            ),
        )
    };
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Ok(int);
            }
            let float = number.as_f64().unwrap_or(f64::NAN);
            if float.is_nan() {
                return Err(raise(
                    "ValueError",
                    "cannot convert float NaN to integer".into(),
                ));
            }
            if float.is_infinite() {
                return Err(raise(
                    "OverflowError",
                    "cannot convert float infinity to integer".into(),
                ));
            }
            // `as` saturates beyond the range, where Python's int grows.
            Ok(float.trunc() as i64)
        }
        Value::String(text) => parse_int_literal(text).ok_or_else(|| {
            raise(
                "ValueError",
                format!("invalid literal for int() with base 10: '{text}'"),
            )
        }),
        Value::Null => Err(type_error("NoneType")),
        Value::Array(_) => Err(type_error("list")),
        Value::Object(_) => Err(type_error("dict")),
    }
}

/// `int(text)` for base 10, `None` when `int()` would refuse it.
fn parse_int_literal(text: &str) -> Option<i64> {
    let body = text.trim();
    let (negative, digits) = match body.as_bytes().first()? {
        b'-' => (true, &body[1..]),
        b'+' => (false, &body[1..]),
        _ => (false, body),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|ch| ch.is_ascii_digit() || ch == '_')
    {
        return None;
    }
    let mut out: i64 = 0;
    for ch in digits.chars().filter(char::is_ascii_digit) {
        out = out
            .saturating_mul(10)
            .saturating_add(i64::from(ch as u8 - b'0'));
    }
    Some(if negative { -out } else { out })
}

/// `_calibrate_token_estimate(engine, request, observed)` (`query.py:5771`)
/// for a usage report (`exact=False`).
fn calibrate_token_estimate(engine: &QueryEngine, request: &LLMRequest, observed: i64) {
    if request.model != engine.effective_model_name() {
        return;
    }
    let (bound, baseline) = engine.with_state_host(|s| {
        (
            s.token_estimate_calibration_model.clone(),
            s.token_estimate_calibration_baseline,
        )
    });
    if bound != request.model {
        engine.set_token_estimate_calibration(baseline, &request.model);
    }
    let rc = engine.rc();
    if !rc.token_estimate_calibration_enabled || observed <= 0 {
        return;
    }
    let raw =
        crate::runtime::request_budget::estimate_request_prompt_tokens_uncalibrated(request, &rc);
    if raw <= 0 {
        return;
    }
    let measured = (observed as f64 / raw as f64).clamp(1.0, 4.0);
    let current = rc.token_estimate_calibration;
    let smoothed = py_round3(current + (measured - current) * 0.5);
    if (smoothed - current).abs() < 0.02 {
        return;
    }
    engine.set_token_estimate_calibration(smoothed, &request.model);
}

/// `round(x, 3)`: to the nearest thousandth, ties to even.
fn py_round3(x: f64) -> f64 {
    (x * 1000.0).round_ties_even() / 1000.0
}

/// The digest of an empty tool surface: SHA-256 of nothing.
pub const EMPTY_SURFACE_DIGEST: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// `_tool_policy_digest` (`query.py:1882`).
fn tool_policy_digest(policy: &crate::contracts::tool_registry::ToolVisibilityPolicy) -> String {
    crate::contracts::observability::digest_of(&json!({
        "visible": policy.visible,
        "blocked": policy.blocked,
        "pinned": policy.pinned,
        "forced_pinned": policy.forced_pinned,
    }))
}

/// `_record_step_settings` (`query.py:1898`).
fn record_step_settings(
    engine: &QueryEngine,
    cx: &mut CallCx,
    request: &LLMRequest,
    tool_surface_digest: &str,
    forced_tool: Option<&str>,
) -> Result<crate::contracts::step_settings::StepSettings, TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let provider_model = match cx.ports().provider_chain.clone() {
        Some(chain) => Some(chain.current_model_name(cx)?),
        None => None,
    };
    let thinking = request
        .extra
        .get("enable_thinking")
        .and_then(Value::as_bool);
    let effort = request
        .extra
        .get("reasoning_effort")
        .and_then(Value::as_str);
    let (rules_mark, previous) = engine.with_state(cx, |s| {
        (
            s.deferral.tool_rules_mark.clone(),
            s.last_step_settings.clone(),
        )
    });
    let values = obj(json!({
        "turn_id": engine.turn_id(),
        "model": request.model,
        "provider_model": provider_model,
        // `_provider_chain_advances`: the stream area's count; no chain
        // advances on the skeleton's path.
        "provider_rung": 0,
        "thinking_enabled": thinking,
        "reasoning_effort": effort,
        "forced_tool": forced_tool,
        "tool_surface_digest": tool_surface_digest,
        "tool_count": request.tools.len(),
        "tool_policy_digest": tool_policy_digest(&engine.effective_tool_policy()),
        "rules_mark": rules_mark,
        "execution_profile": config.execution_profile,
        "run_mode": config.run_mode,
        "max_output_tokens": request.max_tokens,
        "context_window": rc.model_context_window,
        "max_turns_per_run": rc.max_turns_per_run,
        "tool_timeout_seconds": rc.tool_timeout_seconds as f64,
        // `last_request_manifest`: the observability area's; `None` while
        // no manifest sink is wired.
        "request_manifest_id": Value::Null,
    }));
    if config.request_manifest_sink.is_some() {
        return Err(TurnError::unbuilt(
            "stream",
            "_manifest_request with a manifest sink",
        ));
    }
    let settings =
        crate::contracts::step_settings::settle_step_settings(&values, previous.as_ref())
            .map_err(TurnError::Internal)?;
    engine.with_state(cx, |s| s.last_step_settings = Some(settings.clone()));
    if !settings.changed.is_empty() {
        tracing::info!(
            target: "protocore.runtime.query",
            "DIAG query.step_settings.changed run={} turn={} attempt={} changed={}",
            config.run_id,
            settings.turn_id,
            settings.attempt,
            settings.changed.join(",")
        );
    }
    Ok(settings)
}

/// `_content_block_visibility(kind, tool_interleaved=False)`
/// (`query.py:3369`): reasoning is collapsed, prose public.
fn block_visibility(kind: ProviderDeltaKind) -> &'static str {
    if kind == ProviderDeltaKind::Thinking {
        "collapsed"
    } else {
        "public"
    }
}

/// The `content_block_stop` of the open block (`query.py:5546-5557`).
async fn close_block(
    engine: &QueryEngine,
    cx: &mut CallCx,
    idx: i64,
    kind: ProviderDeltaKind,
) -> Result<(), TurnError> {
    let stop = turn_event(
        engine,
        EventType::ContentBlockStop,
        obj(json!({
            "turn_id": engine.turn_id(),
            "block_idx": idx,
            "visibility": block_visibility(kind),
        })),
    );
    yield_event(engine, cx, stop).await
}

/// A text or thinking delta (`query.py:5528-5617`): a change of kind closes
/// the open block, a delta with no block open opens one (an empty delta
/// too), the content goes to its buffer and, when there is any, on the wire
/// (`delta_to_turn_events`).
async fn content_delta(
    engine: &QueryEngine,
    cx: &mut CallCx,
    open: &mut Option<(i64, ProviderDeltaKind)>,
    kind: ProviderDeltaKind,
    buffer: &mut String,
    delta: &str,
) -> Result<(), TurnError> {
    if let Some((idx, open_kind)) = *open
        && open_kind != kind
    {
        close_block(engine, cx, idx, open_kind).await?;
        *open = None;
    }
    let idx = match *open {
        Some((idx, _)) => idx,
        None => {
            let (idx, turn_id) = {
                let run_id = engine.config().run_id.clone();
                engine.with_state(cx, |s| (s.next_block_idx(), s.turn_id(&run_id)))
            };
            *open = Some((idx, kind));
            let start = turn_event(
                engine,
                EventType::ContentBlockStart,
                obj(json!({
                    "turn_id": turn_id,
                    "block_idx": idx,
                    "kind": kind.as_str(),
                    "visibility": block_visibility(kind),
                })),
            );
            yield_event(engine, cx, start).await?;
            idx
        }
    };
    buffer.push_str(delta);
    let mut d = crate::contracts::llm::ProviderDelta::new(kind);
    d.content = Some(delta.to_string());
    let run_id = engine.config().run_id.clone();
    for evt in
        crate::runtime::llm::delta_bridge::delta_to_turn_events(&d, &run_id, &engine.turn_id(), idx)
    {
        yield_event(engine, cx, evt).await?;
    }
    Ok(())
}
