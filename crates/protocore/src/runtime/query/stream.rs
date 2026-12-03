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
use crate::contracts::llm::{LLMRequest, ProviderDelta, ProviderDeltaKind};
use crate::contracts::types::{ContentBlock, Message, MessageRole, TextBlock, ToolCall};
use crate::exec::cancel::{IsCancelled, cancellable_task};
use crate::exec::timeout::{Timed, timeout_task};
use crate::ports::drive::CallCx;
use crate::ports::llm::StreamItem;
use crate::runtime::context::compaction::estimate::estimate_history_tokens_both;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::query::request;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::request_budget::{
    CountFailure, ExactTokenCountCache, FittedRequest, estimate_request_prompt_tokens_from,
    fit_request_to_prompt_tokens,
};

/// `_StreamAttemptResult` (`query.py:4882`): what one attempt read.
#[derive(Clone, Debug, Default)]
pub struct StreamAttemptResult {
    /// `result.finish_reason`: `None` for a stream that ended without a
    /// finish, or one the stop flag cut short.
    pub finish_reason: Option<String>,
    /// The tool calls completed in the attempt.
    pub tool_calls: Vec<ToolCall>,
    /// The visible text it streamed.
    pub text_buffer: String,
    /// The reasoning it streamed.
    pub reasoning_buffer: String,
    /// The provider's opaque reasoning records for this message.
    pub reasoning_items: Vec<Map<String, Value>>,
    /// Where the live stream cut the prose into a collapsed narration and
    /// the answer behind it, in characters of `text_buffer`; 0 for no cut.
    pub narration_prefix_chars: usize,
    /// The run stopped reading the stream: once its calls were past what the
    /// admission runs ([`StreamCallWatch`]), or once it had only reasoned up
    /// to its limit ([`ReasoningOnlyWatch`]). The message is a cut one.
    pub stream_cut: bool,
    /// Why, for a cut other than the tool-call one, which carries none:
    /// `STREAM_CUT_REASONING_ONLY` for the reasoning-only watch.
    pub stream_cut_reason: Option<String>,
}

/// Where one attempt's result is gathered as the deltas arrive: the turn's
/// own value, or one the host holds and reads between the attempt's events
/// (`_drive_one_stream` mutates its `result` in place on every delta, so
/// whoever iterates it sees the result so far). One object either way; the
/// shared one is locked for each change only, never across an await.
pub trait AttemptAccumulator: Send {
    /// Run `f` on the attempt's result.
    fn with<R>(&mut self, f: impl FnOnce(&mut StreamAttemptResult) -> R) -> R;
}

impl AttemptAccumulator for StreamAttemptResult {
    fn with<R>(&mut self, f: impl FnOnce(&mut StreamAttemptResult) -> R) -> R {
        f(self)
    }
}

impl AttemptAccumulator for Arc<crate::exec::lock::LevelLock<StreamAttemptResult>> {
    fn with<R>(&mut self, f: impl FnOnce(&mut StreamAttemptResult) -> R) -> R {
        crate::exec::lock::LevelLock::with(self, f)
    }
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
        // The cut is in characters; the slice is at its byte offset.
        let at = text
            .char_indices()
            .nth(narration_prefix_chars)
            .map_or(text.len(), |(i, _)| i);
        let mut narration = TextBlock::new(&text[..at]);
        narration.visibility = crate::contracts::types::BlockVisibility::Collapsed;
        return Ok(vec![
            ContentBlock::Text(narration),
            ContentBlock::Text(TextBlock::new(&text[at..])),
        ]);
    }
    Ok(vec![ContentBlock::Text(TextBlock::new(text))])
}

/// `_strip_stream_repeat(engine, stream_result)` (`query.py:1254`), the
/// `stream_repeat_guard` the loop offers at `stream_settled`: a repeated
/// tail taken off the round's buffers, and what went (the kind and the
/// characters stripped). What a repetition means for the run is the
/// `stream_loop_guard` policy's.
pub fn strip_stream_repeat(
    engine: &QueryEngine,
    result: &mut StreamAttemptResult,
) -> Result<Option<(String, i64)>, TurnError> {
    let (text, reasoning, hit) = crate::runtime::loop_guard::inspect_stream_repeat(
        &result.text_buffer,
        &result.reasoning_buffer,
        &engine.rc(),
    );
    let Some(hit) = hit else {
        return Ok(None);
    };
    result.text_buffer = text;
    result.reasoning_buffer = reasoning;
    Ok(Some((hit.kind.as_str().to_owned(), hit.stripped_chars)))
}

/// `_resolve_safety_band_value(engine)` (`query.py:13680`): the run's band
/// now, 0 with the kill-switch off, without a band, or when the band raises
/// (logged; the telemetry plane never blocks the call). A cancellation and
/// the other `BaseException`s pass, as they pass `except Exception`.
pub fn resolve_safety_band_value(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<i64, crate::ports::PortError> {
    if !engine.rc().adaptive_safety_band_enabled {
        return Ok(0);
    }
    let Some(band) = engine
        .run_state()
        .with(|data| data.adaptive_safety_band.clone())
    else {
        return Ok(0);
    };
    match band.current(cx) {
        Ok(current) => Ok(current.max(0)),
        Err(error) => {
            let error = error.swallow_unless_unbuilt()?;
            tracing::warn!(
                target: "protocore.runtime.query",
                "adaptive_safety_band.current() raised — assuming band=0: {error}"
            );
            Ok(0)
        }
    }
}

/// `_outbound_system_normalized_warned`: the fire-once latch of the
/// normalization warning, dropped with the engine's slots at a re-arm
/// (`_REARM_ATTACHED_DROPPED`).
#[derive(Default)]
struct OutboundSystemNormalized {
    warned: bool,
}

/// `_normalize_outbound_system_messages(messages)` (`query.py:13163`): every
/// `system` message past index 0 as a `user`-role copy with the same
/// content and metadata; the others shared as they are. Returns how many
/// were turned.
pub fn normalize_outbound_system_messages(
    messages: Vec<Arc<Message>>,
) -> (Vec<Arc<Message>>, usize) {
    if !messages
        .iter()
        .skip(1)
        .any(|m| m.role == MessageRole::System)
    {
        return (messages, 0);
    }
    let mut converted = 0;
    let out = messages
        .into_iter()
        .enumerate()
        .map(|(index, message)| {
            if index != 0 && message.role == MessageRole::System {
                converted += 1;
                let mut copy = (*message).clone();
                copy.role = MessageRole::User;
                Arc::new(copy)
            } else {
                message
            }
        })
        .collect();
    (out, converted)
}

/// [`normalize_outbound_system_messages`], and the warning of the first
/// conversion of the run (`_outbound_system_normalized_warned`) naming the
/// boundary it happened at.
pub fn normalize_outbound_system_messages_warned(
    engine: &QueryEngine,
    messages: Vec<Arc<Message>>,
    boundary: &str,
) -> Vec<Arc<Message>> {
    let (messages, converted) = normalize_outbound_system_messages(messages);
    if converted > 0 {
        let first = engine
            .slots()
            .with_unwitnessed(|slot: &mut OutboundSystemNormalized| {
                !std::mem::replace(&mut slot.warned, true)
            });
        if first {
            tracing::warn!(
                target: "protocore.runtime.query",
                "normalized {converted} non-leading system message(s) to user role at the {boundary}"
            );
        }
    }
    messages
}

/// `_apply_context_overflow_retry_output_cap(engine, max_output_tokens)`
/// (`query.py:7921`): inside a bounded context-overflow recovery the output
/// headroom is the recovery's, never more than asked.
pub fn apply_context_overflow_retry_output_cap(
    engine: &QueryEngine,
    max_output_tokens: i64,
) -> i64 {
    let retry_cap = engine.with_state_host(|s| s.context_overflow_retry_max_tokens);
    context_overflow_retry_output_cap(retry_cap, max_output_tokens)
}

fn context_overflow_retry_output_cap(retry_cap: Option<i64>, max_output_tokens: i64) -> i64 {
    match retry_cap {
        Some(cap) => max_output_tokens.min(cap),
        None => max_output_tokens,
    }
}

/// Whether `fit_request_to_context_measured` would ask the provider for an
/// exact count of `request` (`request_budget.py:416-427`): counting is on,
/// the provider counts requests, and the calibrated estimate is within the
/// margin of the prompt size at which the output cap starts being clipped.
fn exact_count_would_be_asked(
    rc: &crate::contracts::runtime_constants::LoopConstants,
    request: &LLMRequest,
    estimate: i64,
    cx: &CallCx,
) -> bool {
    if !rc.exact_token_count_enabled {
        return false;
    }
    let clip_limit =
        rc.model_context_window - rc.request_context_safety_tokens - request.max_tokens;
    crate::runtime::request_budget::near_limit(estimate, clip_limit, rc)
        && cx.ports().llm.request_token_counter().is_some()
}

/// The run's count cache (`engine._exact_token_counts`): the one live cache
/// of the engine, locked only for each read and write of the count, never
/// across the provider's await, so the host sees and keeps what it holds
/// while the provider counts.
fn count_cache(engine: &QueryEngine) -> Arc<crate::exec::lock::LevelLock<ExactTokenCountCache>> {
    engine.with_state_host(|s| s.exact_token_counts.clone())
}

/// `await asyncio.wait_for(counter(request), timeout=...)` inside
/// `count_request_tokens_exactly` (`request_budget.py:262-266`): what the
/// provider's counter answered, the timeout and an `Exception` as a failure
/// the estimate covers, a cancellation (or `UnbuiltError`) passed through.
async fn count_with_timeout(
    llm: &dyn crate::ports::llm::LlmProvider,
    cx: &CallCx,
    timer: &dyn crate::exec::clock::Timer,
    timeout: f64,
    request: LLMRequest,
) -> Result<Option<i64>, CountFailure> {
    let Some(counter) = llm.request_token_counter() else {
        return Ok(None);
    };
    let call = counter.count_request_tokens(cx, request);
    // `wait_for` with a timeout at or below zero times out at once; one
    // too long for a deadline waits for the counter alone.
    let delay = if timeout.is_nan() {
        None
    } else if timeout <= 0.0 {
        Some(std::time::Duration::ZERO)
    } else {
        std::time::Duration::try_from_secs_f64(timeout).ok()
    };
    let outcome = match delay {
        Some(delay) => cancellable_task(cx.cancel(), timeout_task(timer, delay, call)).await,
        None => cancellable_task(cx.cancel(), call).await.map(Timed::Done),
    };
    match outcome {
        Err(_) => Err(CountFailure::Raised(crate::ports::PortError::cancelled())),
        Ok(Timed::Elapsed) => Err(CountFailure::Failed("TimeoutError()".to_owned())),
        Ok(Timed::Done(Ok(measured))) => Ok(measured),
        Ok(Timed::Done(Err(error))) => match error.swallow_unless_unbuilt() {
            Ok(error) => {
                let raised = error.raised();
                let class = raised.class().rsplit('.').next().unwrap_or_default();
                Err(CountFailure::Failed(format!(
                    "{class}({:?})",
                    raised.message()
                )))
            }
            Err(error) => Err(CountFailure::Raised(error)),
        },
    }
}

/// `await count_request_tokens_exactly(request, engine.llm, rc,
/// cache=engine._exact_token_counts, estimate=estimate)`
/// (`request_budget.py:225`): the provider's count, `None` when it cannot
/// say.
pub(super) async fn count_request_exactly(
    engine: &QueryEngine,
    cx: &CallCx,
    request: &LLMRequest,
    rc: &crate::contracts::runtime_constants::LoopConstants,
    estimate: i64,
) -> Result<Option<i64>, crate::ports::PortError> {
    let llm = cx.ports().llm.clone();
    let timer = engine.timer();
    let (llm, timer): (
        &dyn crate::ports::llm::LlmProvider,
        &dyn crate::exec::clock::Timer,
    ) = (&*llm, &**timer);
    let timeout = rc.exact_token_count_timeout_seconds;
    let mut count = move |request: LLMRequest| {
        let call: futures::future::BoxFuture<'_, Result<Option<i64>, CountFailure>> =
            Box::pin(count_with_timeout(llm, cx, timer, timeout, request));
        call
    };
    let counter: Option<crate::runtime::request_budget::CountCall<'_>> =
        llm.request_token_counter().is_some().then_some(&mut count);
    let cache = count_cache(engine);
    crate::runtime::request_budget::count_request_tokens_exactly(
        request,
        counter,
        rc,
        Some(&*cache),
        Some(estimate),
        None,
    )
    .await
}

/// `await fit_request_to_context_measured(request, rc, engine.llm,
/// cache=engine._exact_token_counts, on_measured=...)` (`query.py:5263-5273`):
/// a count is handed to `_calibrate_token_estimate(engine, request,
/// measured, exact=True)` before the fit is attempted on it.
async fn fit_request_measured(
    engine: &QueryEngine,
    cx: &CallCx,
    request: LLMRequest,
    rc: &crate::contracts::runtime_constants::LoopConstants,
    host_estimate: Option<i64>,
) -> Result<FittedRequest, crate::runtime::request_budget::BudgetError> {
    let counted_request = request.clone();
    let llm = cx.ports().llm.clone();
    let timer = engine.timer();
    let (llm, timer): (
        &dyn crate::ports::llm::LlmProvider,
        &dyn crate::exec::clock::Timer,
    ) = (&*llm, &**timer);
    let timeout = rc.exact_token_count_timeout_seconds;
    let mut count = move |request: LLMRequest| {
        let call: futures::future::BoxFuture<'_, Result<Option<i64>, CountFailure>> =
            Box::pin(count_with_timeout(llm, cx, timer, timeout, request));
        call
    };
    let mut on_measured = |measured: i64| {
        calibrate_token_estimate(engine, &counted_request, measured, true);
    };
    // `estimate_request_prompt_tokens(request, rc)` as the request-budget
    // module holds it: the host's replacement's answer when there is one.
    let estimate = host_estimate.unwrap_or_else(|| {
        crate::runtime::request_budget::estimate_request_prompt_tokens(&request, rc)
    });
    let cache = count_cache(engine);
    crate::runtime::request_budget::fit_request_to_context_measured_from(
        request,
        rc,
        estimate,
        Some(&mut count),
        Some(&*cache),
        Some(&mut on_measured),
    )
    .await
}

/// `_close_on_partial_reply(engine, messages)`: `messages` closed with a
/// note when they end on a reply a dropped stream cut short, and how many
/// messages it added.
///
/// A stream that fails mid-reply leaves its partial reply in the history,
/// so the transcript and what the reader saw agree, and the retry is then
/// built on a history that ends on that assistant message. Some providers
/// take a request ending on an assistant message as a prefill and refuse it
/// outright, and a chat template renders a second assistant turn after the
/// first. A short user note (`partial_reply_resume`) asking the model to go
/// on from where it stopped closes the request for every adapter. Like the
/// turn context it exists in this request only, after the cache
/// breakpoints; it is never written to the history.
pub fn close_on_partial_reply(
    engine: &QueryEngine,
    cx: &CallCx,
    mut messages: Vec<Arc<Message>>,
) -> Result<(Vec<Arc<Message>>, i64), TurnError> {
    let Some(last) = messages.last() else {
        return Ok((messages, 0));
    };
    if last.role != MessageRole::Assistant
        || last
            .metadata
            .get(crate::contracts::types::PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
            != Some(&Value::Bool(true))
    {
        return Ok((messages, 0));
    }
    let text = engine.prompt_text(cx, "partial_reply_resume", Map::new())?;
    let mut note = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(text))],
    );
    note.metadata.insert(
        crate::contracts::types::SYNTHETIC_RECOVERY_METADATA_KEY.into(),
        Value::from(crate::contracts::types::SYNTHETIC_RECOVERY_PARTIAL_REPLY_RESUME),
    );
    messages.push(Arc::new(note));
    Ok((messages, 1))
}

/// `_tool_call_ids_in_use(engine, outbound, result)`: every id a call
/// arriving now must not be given, as the engine's own set - the whole
/// history (an earlier run's call is paired by id like any other), the
/// outbound list's ids, and the calls already taken from this stream's
/// earlier tries. Kept in the engine, so the ids the stream issues stay used
/// after a compaction folds their calls away.
fn tool_call_ids_in_use(
    engine: &QueryEngine,
    cx: &mut CallCx,
    outbound: std::collections::HashSet<String>,
    result: &mut impl AttemptAccumulator,
) {
    let history = engine.history();
    let attempt: Vec<String> = result.with(|r| r.tool_calls.iter().map(|c| c.id.clone()).collect());
    engine.with_state(cx, |s| {
        crate::runtime::tool_call_ids::extend_tool_call_ids(
            &mut s.tool_call_ids_used,
            history.iter(),
        );
        s.tool_call_ids_used.extend(outbound);
        s.tool_call_ids_used.extend(attempt);
    });
}

/// `call_ids.assign(delta)` over the engine's set of ids; a repeat renamed
/// is warned about once the state is let go of.
fn assign_call_id(
    engine: &QueryEngine,
    cx: &mut CallCx,
    call_ids: &mut crate::runtime::tool_call_ids::ToolCallIdAssigner,
    delta: ProviderDelta,
) -> ProviderDelta {
    use crate::runtime::tool_call_ids::{Assigned, CALL_DELTAS, warn_repeat};
    if !CALL_DELTAS.contains(&delta.kind) || delta.tool_call_id.as_deref().is_none_or(str::is_empty)
    {
        return delta;
    }
    let assignment = engine.with_state(cx, |s| {
        call_ids.assign_in(
            delta.kind,
            delta.tool_call_id.as_deref(),
            &mut s.tool_call_ids_used,
        )
    });
    if let Some((provider_id, call_id)) = &assignment.renamed_repeat {
        warn_repeat(provider_id, call_id);
    }
    match assignment.assigned {
        Assigned::Same => delta,
        Assigned::Renamed(call_id) => ProviderDelta {
            tool_call_id: Some(call_id),
            ..delta
        },
    }
}

/// `_drive_one_stream` (`query.py:4952-5770`): one provider stream, its
/// deltas turned into the turn's events and gathered into `result`.
///
/// The output budget is sized as the reference sizes it (the global cap,
/// the adaptive safety band, the final-turn reserve, the overflow retry's
/// cap); the request advertises the tool surface, places the cache
/// breakpoints, carries the observability context and is read under the
/// idle watchdog.
pub async fn drive_one_stream(
    engine: &QueryEngine,
    cx: &mut CallCx,
    context: &RoundContext,
    result: &mut impl AttemptAccumulator,
    previous_tool_results_ready_at: Option<f64>,
    call_cut: bool,
) -> Result<AttemptEnd, TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let history = &context.history;
    let estimate = &context.estimate;
    // The request: system sections, then the history as it is; sized on
    // the round's one estimate, its output on the bundle's
    // `budgets.max_context` (`query.py:5072-5075`).
    let max_output_tokens =
        1.max((context.max_context as f64 * rc.llm_output_max_tokens_ratio) as i64);
    // The global per-message output cap (`query.py:4980-4985`), which the
    // final-turn floor below never exceeds.
    let output_cap_before_band = max_output_tokens;
    // The adaptive safety band (`query.py:4986-4993`): the calibrated drift
    // margin comes off the output budget so prompt + max_tokens stay under
    // the window.
    let safety_band = resolve_safety_band_value(engine, cx)?;
    let max_output_tokens = if safety_band > 0 {
        1.max(max_output_tokens.saturating_sub(safety_band))
    } else {
        max_output_tokens
    };
    // `_apply_terminal_synthesis_output_reserve` (`query.py:4994-4999`): on
    // the forced-final turn the band's tokens are reclaimed up to the
    // reserve, never above the global cap.
    let max_output_tokens = super::terminal::apply_terminal_synthesis_output_reserve(
        engine,
        max_output_tokens,
        output_cap_before_band,
    );
    // `_apply_context_overflow_retry_output_cap` (`query.py:7920`): a
    // bounded context-overflow recovery asks for less output.
    let retry_cap = engine.with_state(cx, |s| s.context_overflow_retry_max_tokens);
    let max_output_tokens = context_overflow_retry_output_cap(retry_cap, max_output_tokens);
    let mut messages: Vec<Arc<Message>> = Vec::with_capacity(history.len() + 1);
    let body: Vec<&str> = context
        .system_sections
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let mut system_tokens = 0;
    if !context.system_sections.is_empty() && !body.is_empty() {
        let system = Arc::new(Message::new(
            MessageRole::System,
            vec![ContentBlock::Text(TextBlock::new(body.join("\n\n")))],
        ));
        system_tokens = estimate_history_tokens_both(std::iter::once(&system), &rc).1;
        messages.push(system);
    }
    messages.extend(history.iter().cloned());
    // `_repair_outbound_tool_pairing` (`query.py:5017`), on every request.
    // The host's prompt provider renders the placeholder up front, as the
    // reference does; the bundled template, static text, is rendered only
    // when a call has no result to pair with.
    let placeholder = || engine.prompt_text(cx, "tool_result_pairing_repair", Map::new());
    let messages = if engine.config().prompt_provider.is_some() {
        request::repair_outbound_tool_pairing(messages, &placeholder()?)
    } else {
        request::repair_outbound_tool_pairing_with(messages, placeholder)?
    };
    // `_normalize_outbound_system_messages` (`query.py:5028-5041`): a system
    // message past the first goes out as a user one, said once per run.
    let messages = normalize_outbound_system_messages_warned(
        engine,
        messages,
        "request boundary (vLLM-400 guard; likely a legacy compaction summary from a \
         persisted snapshot)",
    );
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
    // `_with_turn_context` (`query.py:5056`), after the breakpoints: the
    // block differs every time and carries no cache marker.
    // `_close_on_partial_reply` first: a request that ends on a reply a
    // dropped stream cut short is closed with a note of this request only.
    let (messages, resume_note) = close_on_partial_reply(engine, cx, messages)?;
    let (messages, volatile_suffix) =
        crate::runtime::turn_policies::turn_context::with_turn_context(engine, cx, messages)
            .await?;
    let volatile_suffix = volatile_suffix + resume_note;
    let context_messages = messages.len();
    // The ids of the outbound list, for `_tool_call_ids_in_use` below: the
    // pairing repair gave a stored repeat an id the history does not carry.
    let outbound_call_ids =
        crate::runtime::tool_call_ids::tool_call_ids_in(messages.iter().map(|message| &**message));
    // The forced-tool slot (`query.py:5057-5205`): a precondition, a
    // forced terminal call, a convergence hint or a read-back gate may
    // claim it, and each may only name a tool this request advertises.
    let advertised_names: Vec<String> = context.tools.iter().map(|t| t.name.clone()).collect();
    let forced_slot =
        super::terminal::choose_forced_tool_slot(engine, cx, &advertised_names).await?;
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
    let (advert, described, advert_digest) =
        tool_surface_advertisement(engine, cx, &context.tools)?;
    yield_event(engine, cx, advert).await?;
    if let Some((digest, audience)) = described {
        crate::runtime::tool_surface::note_surface_described(&digest, &audience);
    }
    // The model is read once the advertisement was handed over
    // (`request_model = engine.effective_model_name`, `query.py:5226`): a
    // live switch its consumer made meanwhile is the request's model.
    let model = engine.effective_model_name();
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
        thinking_enabled: Some(super::terminal::request_thinking_enabled(
            engine,
            &forced_slot,
        )),
        reasoning_effort: Some(engine.effective_reasoning_effort()),
        forced_tool_choice: forced_slot.forced_tool_choice.clone(),
        tool_choice_required: forced_slot.tool_choice_required,
        cache_breakpoints: Some(cache_breakpoints),
        volatile_suffix_messages: volatile_suffix,
        tools: context.tools.to_vec(),
        // `_observability_context(engine, call_purpose="run", ...)` (`query.py:1675`).
        observability: Some(super::observability_context(
            engine,
            "run",
            super::provider_call_category(engine),
        )),
        ..request::RequestArgs::default()
    })
    .map_err(|e| TurnError::Internal(e.to_string()))?;
    // `estimate_request_prompt_tokens(request, rc)` (`request_budget.py:413`)
    // as the request-budget module holds it: a host's replacement sizes the
    // request (asked once per request; whether it is replaced was settled
    // when the turn opened), and the raw figure is recovered from it as the
    // reference's fit recovers it (`round(estimate / calibration)`).
    let host_estimate = match engine.host().filter(|host| host.host_request_estimate()) {
        Some(host) => Some(host.host_estimate_request_prompt_tokens(cx, &request)?),
        None => None,
    };
    let (raw_estimate, prompt_tokens) = match host_estimate {
        None => (
            estimate.uncalibrated
                + system_tokens
                + crate::runtime::request_budget::request_surface_tokens(&request.tools, &rc),
            estimate_request_prompt_tokens_from(
                &request,
                &rc,
                estimate.uncalibrated + system_tokens,
            ),
        ),
        Some(estimate) => (
            crate::runtime::context::compaction::py_round(
                estimate as f64 / rc.token_estimate_calibration,
            ),
            estimate,
        ),
    };
    // Cleared before the fit (`query.py:5262`): a fit that refuses the
    // request locally raises what a provider does, and the rejection's
    // handler must not read a size the provider never saw as evidence.
    engine.with_state(cx, |s| s.last_dispatched_prompt = None);
    // `fit_request_to_context_measured` (`query.py:5264-5273`): near the
    // edge a provider that counts requests is asked, and its count sizes the
    // request in place of the estimate, after it set the calibration. Where
    // nothing would be asked, the fit is the estimate's, made on the
    // estimate already in hand.
    let fitted = if exact_count_would_be_asked(&rc, &request, prompt_tokens, cx) {
        fit_request_measured(engine, cx, request, &rc, host_estimate)
            .await
            .map(|fitted| fitted.request)
    } else {
        fit_request_to_prompt_tokens(request, &rc, prompt_tokens)
    };
    let request = match fitted {
        Ok(request) => request,
        Err(crate::runtime::request_budget::BudgetError::ContextWindowExceeded(error)) => {
            return Ok(AttemptEnd::Raised(
                crate::runtime::turn_policies::llm_port_error(*error),
            ));
        }
        Err(crate::runtime::request_budget::BudgetError::Port(error)) => return Err(error.into()),
    };

    // `block_idx = engine.next_block_idx()` (`query.py:5275`): the round's
    // first block index is taken before the provider is asked, whether or
    // not a block ever opens on it.
    let mut blocks = Blocks::new(engine.with_state(cx, |s| s.next_block_idx()));
    // The time from the previous round's tool results to this request
    // (`query.py:5306-5318`), on every round that follows a tool round.
    if let Some(ready_at) = previous_tool_results_ready_at {
        let gap_ms = (engine.timer().now().as_secs_f64() - ready_at) * 1000.0;
        tracing::warn!(
            target: "protocore.runtime.query",
            "DIAG query.internal_turn_gap run={} tenant={} turn={} gap_ms={:.1} \
             context_messages={} context_tools={} history_messages={}",
            config.run_id,
            config.tenant_id,
            engine.turn_id(),
            gap_ms,
            context_messages,
            context.tools.len(),
            engine.history_len(),
        );
    }
    // `_manifest_request(engine, request, call_purpose="run")` (`query.py:5319`).
    let _ = manifest_request(engine, cx, &request, "run").await?;
    // `_record_step_settings` (`query.py:5323`), after the fit and the manifest.
    let settings = record_step_settings(engine, cx, &request, &advert_digest, None)?;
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
    // `call_watch = _StreamCallWatch.for_stream(engine) if call_cut else
    // None`, `reasoning_watch = _ReasoningOnlyWatch.for_stream(engine,
    // request)` (`query.py:5597`): a message that cannot be cut is read as
    // before, and the request carries the hint only when it can.
    let mut call_watch = if call_cut {
        StreamCallWatch::for_stream(engine)
    } else {
        None
    };
    let mut reasoning_watch = ReasoningOnlyWatch::for_stream(engine, &request);
    // The request the stream is opened with, read again for the usage's
    // calibration below: shared with the provider, not copied for it.
    let calibration_request = Arc::new(match call_watch.as_ref() {
        Some(watch) => watch.request(request),
        None => request,
    });

    let llm = cx.ports().llm.clone();
    let mut stream = match cancellable_task(
        cx.cancel(),
        llm.stream_with_tools_shared(cx, calibration_request.clone()),
    )
    .await?
    {
        Ok(stream) => stream,
        // `except Exception` (`query.py:3792`); an `UnbuiltError` leaves.
        Err(e) => return failed_attempt(e),
    };
    // Decided once per attempt (`query.py:5355-5379`): the text of a
    // terminal-only turn that only narrates is kept off the wire and out of
    // the transcript; calls a forced terminal turn does not admit are
    // withheld from the reader; the leading narration of a delegating run's
    // first text block is held until it can be cut off the answer.
    let suppress_meta_text = suppress_terminal_only_meta_text(engine, cx)?;
    let mut withheld_call_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    blocks.head_scan_available = answer_narration_split_active(engine);
    let mut kind: Option<crate::ports::llm::StreamKind> = None;
    // `_iter_with_idle_watchdog(_as_provider_deltas(upstream), ...)`
    // (`query.py:5429-5435`): every wait for the next delta has its budget.
    let timer_handle = engine.timer();
    let timer: &dyn crate::exec::clock::Timer = &**timer_handle;
    let mut watchdog = IdleWatchdog::new(&rc, first_delta_budget(&calibration_request, &rc));
    // `call_ids = ToolCallIdAssigner(_tool_call_ids_in_use(engine,
    // full_messages, result))`: the calls are renamed before anything reads
    // them - the events, the attempt's calls and through them the history,
    // the dispatcher and the approvals all carry the conversation's id, and a
    // provider that repeats an id cannot make two calls one.
    let mut call_ids = crate::runtime::tool_call_ids::ToolCallIdAssigner::new();
    tool_call_ids_in_use(engine, cx, outbound_call_ids, result);
    // What the call watch let through of one item, in order, before the next
    // item is asked for; `usage_read`: a usage envelope was read.
    let mut ready: std::collections::VecDeque<ProviderDelta> = std::collections::VecDeque::new();
    let mut usage_read = false;
    'deltas: loop {
        let delta = match ready.pop_front() {
            Some(delta) => delta,
            None => {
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
                            cancellable_task(
                                cx.cancel(),
                                timeout_task(timer, delay, stream.next(cx)),
                            )
                            .await?
                        }
                        None => Timed::Done(cancellable_task(cx.cancel(), stream.next(cx)).await?),
                    };
                    // `_StreamCallWatch.read` (`query.py:6193`): a stream that fails
                    // after the cut ends there instead - the calls kept are whole,
                    // and what failed was the part nobody was going to read.
                    let cut_made = call_watch.as_ref().is_some_and(|watch| watch.cut);
                    let next = match outcome {
                        Timed::Elapsed if cut_made => {
                            warn_failed_after_cut(engine, IDLE_ERROR_CLASS);
                            break 'deltas;
                        }
                        Timed::Elapsed => {
                            return Ok(AttemptEnd::Raised(watchdog.idle_error(active, window)));
                        }
                        Timed::Done(next) => next,
                    };
                    let item = match next {
                        Ok(item) => item,
                        Err(error) if cut_made && !error.is_cancelled() => {
                            // The watchdog turns a `TimeoutError` of the stream into its
                            // own idle error before `read` sees it.
                            if error.is_instance(TIMEOUT_ERROR) {
                                warn_failed_after_cut(engine, IDLE_ERROR_CLASS);
                                break 'deltas;
                            }
                            warn_failed_after_cut(
                                engine,
                                error
                                    .raised()
                                    .class()
                                    .rsplit('.')
                                    .next()
                                    .unwrap_or("Exception"),
                            );
                            break 'deltas;
                        }
                        // `except TimeoutError` around `wait_for(iterator.__anext__())`
                        // (`query.py:6241`): a `TimeoutError` the provider's stream
                        // raised itself is taken as the watchdog's own timeout.
                        Err(error) if error.is_instance(TIMEOUT_ERROR) => {
                            return Ok(AttemptEnd::Raised(watchdog.idle_error(active, window)));
                        }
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
                let Some(item) = item else { break 'deltas };
                watchdog.observe(&item, timer.now());
                // `ProviderDelta(...)` of an event (`delta_bridge.py:32`): a value
                // the model refuses raises out of the iteration, as the attempt's
                // failure.
                let delta = match item {
                    StreamItem::Delta(d) => d,
                    StreamItem::Event(ev) => {
                        match crate::runtime::llm::delta_bridge::provider_delta_of(&ev) {
                            Ok(Some(d)) => d,
                            Ok(None) => continue,
                            Err(error) if call_watch.as_ref().is_some_and(|watch| watch.cut) => {
                                let _ = error;
                                warn_failed_after_cut(engine, "ValueError");
                                break 'deltas;
                            }
                            Err(error) => return Ok(AttemptEnd::Raised(delta_value_error(&error))),
                        }
                    }
                };
                // `_StreamCallWatch.read`: the frames of the calls past the room are
                // held back, and what is let through is read in order.
                match call_watch.as_mut() {
                    Some(watch)
                        if delta
                            .tool_call_id
                            .as_deref()
                            .is_some_and(|id| !id.is_empty()) =>
                    {
                        watch.pass_into(delta, &mut ready);
                        continue;
                    }
                    // Nothing of a tool call's is held, so the delta goes on as it is.
                    _ => delta,
                }
            }
        };
        // `if engine.stop_requested: break` (`query.py:5436`), the first
        // statement of every iteration over the provider's deltas.
        if engine.stop_requested() {
            break;
        }
        if let Some(watch) = call_watch.as_ref()
            && watch.cut
            && !watch.finishing(&delta)
        {
            // The model is still writing: everything from here on is past what
            // the admission runs, so nothing more is read.
            break;
        }
        if let Some(watch) = reasoning_watch.as_mut()
            && watch.stops_at(&delta)
        {
            // Reasoned to the limit, and still reasoning, without beginning an
            // answer or a call: the round goes to the reasoning-only recovery
            // now, not at the cap.
            break;
        }
        // `delta = call_ids.assign(delta)`, into the engine's own set of ids.
        let delta = assign_call_id(engine, cx, &mut call_ids, delta);
        // `result.reasoning_items.extend(...)` (`query.py:5439`), before the
        // delta's kind is looked at.
        if let Some(items) = delta.reasoning_items.as_ref() {
            result.with(|r| r.reasoning_items.extend(items.iter().cloned()));
        }
        match delta.kind {
            // `query.py:5442-5468`: the open block closes on its settled
            // visibility, and the finish ends the iteration.
            ProviderDeltaKind::Finish => {
                blocks.close_open(engine, cx, result).await?;
                result.with(|r| {
                    r.finish_reason = delta.finish_reason.map(|f| f.as_str().to_string());
                });
                break;
            }
            // `if delta.kind is usage and delta.usage` (`query.py:5470`): an
            // empty envelope is not one.
            ProviderDeltaKind::Usage => {
                if let Some(u) = delta.usage.as_ref().filter(|u| !u.is_empty()) {
                    usage_read = true;
                    if let Err(error) = add_usage(engine, cx, &calibration_request, u) {
                        return failed_attempt(error);
                    }
                }
            }
            ProviderDeltaKind::Text | ProviderDeltaKind::Thinking => {
                if suppress_meta_text && delta.kind == ProviderDeltaKind::Text {
                    continue;
                }
                blocks.content(engine, cx, result, &delta).await?;
            }
            // `query.py:5620-5645`: a call a forced terminal turn does not
            // admit is recorded on the attempt and never shown.
            ProviderDeltaKind::ToolUseStart
                if delta
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty())
                    && delta.tool_name.as_deref().is_some_and(|n| !n.is_empty())
                    && crate::runtime::forced_terminal::request_mode(engine).is_some()
                    && !super::terminal::forced_terminal_admits(
                        engine,
                        delta.tool_name.as_deref().unwrap_or_default(),
                    ) =>
            {
                let id = delta.tool_call_id.clone().unwrap_or_default();
                remember_tool_name(engine, &id, delta.tool_name.as_deref().unwrap_or_default());
                withheld_call_ids.insert(id);
            }
            ProviderDeltaKind::ToolUseInput | ProviderDeltaKind::ToolUseStop
                if delta
                    .tool_call_id
                    .as_ref()
                    .is_some_and(|id| withheld_call_ids.contains(id)) =>
            {
                if delta.kind == ProviderDeltaKind::ToolUseStop
                    && let Some(id) = delta.tool_call_id.as_deref().filter(|id| !id.is_empty())
                {
                    let call = ToolCall {
                        id: id.to_string(),
                        name: tool_name_for(engine, id),
                        arguments: delta.tool_input_final.clone().unwrap_or_default(),
                        truncated_by_output_cap: false,
                        args_partial_truncated: false,
                    };
                    result.with(|r| r.tool_calls.push(call));
                }
            }
            ProviderDeltaKind::ToolUseStart => {
                blocks.tool_use_start(engine, cx, result, &delta).await?;
            }
            ProviderDeltaKind::ToolUseInput => {
                blocks.emit(engine, cx, &delta).await?;
            }
            ProviderDeltaKind::ToolUseStop => {
                blocks.tool_use_stop(engine, cx, result, &delta).await?;
                // The call just completed is whole and stays. Only what the
                // stream has already finished is read on: the usage and the
                // finish, when they are there.
                if let Some(watch) = call_watch.as_mut()
                    && delta
                        .tool_call_id
                        .as_deref()
                        .is_some_and(|id| !id.is_empty())
                    && result.with(|r| {
                        r.tool_calls
                            .last()
                            .is_some_and(|call| watch.completed(call))
                    })
                {
                    let kept = result.with(|r| {
                        r.stream_cut = true;
                        r.tool_calls.clone()
                    });
                    let evt = watch.cut_event(&kept);
                    yield_event(engine, cx, evt).await?;
                }
            }
            // A transport heartbeat, or a kind the reference has no branch
            // for: it resets the watchdog and is nothing else.
            _ => {}
        }
    }
    if let Some(watch) = call_watch.as_ref().filter(|watch| watch.cut) {
        // Closed as a cut, so a provider that keeps a spend ledger settles the
        // call instead of releasing it, and says what it settled.
        let mut notice = crate::contracts::llm::StreamCutNotice::new(Some("tool_use".into()));
        close_as_cut(&mut stream, cx, &mut notice).await?;
        if result.with(|r| r.finish_reason.is_none()) {
            // Stopped while the model was writing: the message is one that
            // made tool calls, and the model's own finish was never sent.
            result.with(|r| r.finish_reason = Some("tool_use".to_owned()));
        }
        if !usage_read {
            charge_cut_stream_usage(
                engine,
                result,
                &notice,
                prompt_tokens,
                &watch.unread_text(),
                "tool_call_stream",
            )?;
        }
    }
    if let Some(watch) = reasoning_watch.as_ref().filter(|watch| watch.cut) {
        // Closed as a cut for the same reason: the call is settled at what was
        // written, not released as one that reported nothing. It finishes as a
        // reasoning-only round cut short of its answer, which is what the
        // output cap would have made of it, and is marked as the run's cut so
        // neither a host nor the recovery takes it for the cap.
        let mut notice = crate::contracts::llm::StreamCutNotice::new(Some("length".into()));
        close_as_cut(&mut stream, cx, &mut notice).await?;
        result.with(|r| {
            r.finish_reason = notice.finish_reason.clone();
            r.stream_cut = true;
            r.stream_cut_reason =
                Some(crate::contracts::turn_policy::STREAM_CUT_REASONING_ONLY.to_owned());
        });
        if !usage_read {
            // The reasoning delta past the limit was generated too, though the
            // loop never read it into the message.
            charge_cut_stream_usage(
                engine,
                result,
                &notice,
                prompt_tokens,
                &watch.unread,
                "reasoning_only_stream",
            )?;
        }
        watch.log_cut();
    }
    // Leaving the iteration drops the provider's stream, as the reference
    // leaves its generator behind at the `break`.
    drop(stream);
    // Every non-finish exit closes a block still open (`query.py:5748-5768`).
    blocks.close_open(engine, cx, result).await?;
    // The loop answers `stop`, `tool_use` and `length` (the output-cap
    // policy); a round a provider's filter stopped is the refusal policy's,
    // which the native turn does not drive yet.
    if let Some(finish) = result.with(|r| r.finish_reason.clone())
        && !matches!(finish.as_str(), "stop" | "tool_use" | "length")
    {
        return Err(TurnError::unbuilt(
            "stream",
            format!("a round that stopped with {finish:?}"),
        ));
    }
    Ok(AttemptEnd::Finished)
}

/// The `tool_surface_advertised` event, the claim to record once it was
/// handed over (the digest and the reader, when the event describes the
/// surface), and the surface's digest.
type Advertisement = (TurnEvent, Option<(String, String)>, String);

/// `_tool_surface_advertised_payload(engine, context)` (`query.py:1969`):
/// the exact tool list sent to the provider, why each tool is on it and the
/// roles it carries, with the descriptions on the first advertisement of a
/// surface to each reader; and the claim to record once it was handed over.
fn tool_surface_advertisement(
    engine: &QueryEngine,
    cx: &mut CallCx,
    tools: &[crate::contracts::types::ToolDefinition],
) -> Result<Advertisement, TurnError> {
    let advert = tool_surface_advertised_payload(engine, cx, tools)?;
    let claim = advert
        .describes
        .then(|| (advert.digest.clone(), advert.audience));
    Ok((
        turn_event(engine, EventType::ToolSurfaceAdvertised, advert.payload),
        claim,
        advert.digest,
    ))
}

/// `_ToolSurfaceAdvert` (`query.py:1960`): the advertisement's payload, the
/// surface's digest, the reader it is for, and whether it describes the
/// tools.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ToolSurfaceAdvert {
    /// The `tool_surface_advertised` event's payload.
    pub payload: Map<String, Value>,
    /// The digest of the surface it describes.
    pub digest: String,
    /// The reader the advertisement is for.
    pub audience: String,
    /// Whether it carries the tools' descriptions.
    pub describes: bool,
}

/// `_tool_surface_advertised_payload(engine, context)` over the context's
/// tools.
pub fn tool_surface_advertised_payload(
    engine: &QueryEngine,
    cx: &mut CallCx,
    tools: &[crate::contracts::types::ToolDefinition],
) -> Result<ToolSurfaceAdvert, TurnError> {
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
    Ok(ToolSurfaceAdvert {
        payload,
        digest: surface.digest,
        audience,
        describes: describe,
    })
}

/// `_StreamCallWatch` (`query.py:6091`): stops reading one model message once
/// its tool calls are past what would run.
///
/// A model can write a hundred tool calls into one message until the output
/// cap stops it, and every call past the admission's room is generation the
/// run waits for and pays for, only to refuse it. The watch keeps the calls
/// the admission would run and the first one past them, which is answered with
/// the usual refusal so the model reads it; once that call is complete the
/// stream is stopped. Nothing the admission would run is dropped: it runs the
/// first calls of a message in the order they were asked for, and a call whose
/// arguments were cut short is not counted, so the cut comes later rather than
/// sooner.
///
/// [`pass`](Self::pass) sits between the stream and the loop. It holds back the
/// frames of a call that starts once enough calls have started to fill the
/// room, so an adapter that streams every call's start before any call is
/// complete (its stops come with the finish) never shows a call that is then
/// dropped: a held call is released, whole, only if its stop arrives before the
/// cut, and dropped unseen after it. Once the cut is made the loop reads on
/// only what the stream had already finished
/// ([`finishing`](Self::finishing)): the stops of calls it already shows, the
/// usage, the finish.
#[non_exhaustive]
pub struct StreamCallWatch {
    engine: QueryEngine,
    room: i64,
    budget_left: Option<i64>,
    /// The calls whose frames are let through: the room and one past it.
    keep: i64,
    started: i64,
    completed: i64,
    open: std::collections::HashSet<String>,
    held: indexmap::IndexMap<String, Vec<ProviderDelta>>,
    dropped: Vec<String>,
    /// The stream was stopped.
    pub cut: bool,
}

/// `_stream_call_room(engine)` (`query.py:6120`): how many calls of the
/// message in flight the admission runs, with what is left of the run's
/// tool-call budget, or `None`.
///
/// The two limits `calls_not_admitted` applies, read without spending either:
/// what is left of `max_tool_calls_per_turn` in this message and what is left
/// of the run's tool-call budget. `None` when neither bounds the message, and
/// while a wind-down is in force: its terminal call is admitted wherever in
/// the message it comes, so no call is known to be past what would run.
/// Neither quantity moves during a stream, so it is read once.
pub fn stream_call_room(engine: &QueryEngine) -> Option<(i64, Option<i64>)> {
    let rc = engine.rc();
    if crate::runtime::soft_stop::is_enabled(&rc) && crate::runtime::soft_stop::is_armed(engine) {
        return None;
    }
    let per_message = rc.max_tool_calls_per_turn;
    let left_in_message = if per_message > 0 {
        let spent = engine
            .slots()
            .with_unwitnessed(|r: &mut super::dispatch::RoundState| r.message_calls_admitted);
        Some(per_message.saturating_sub(spent).max(0))
    } else {
        None
    };
    let budget_left = super::policies::tool_calls_left_in_budget(engine);
    let bound = [left_in_message, budget_left].into_iter().flatten().min()?;
    Some((bound, budget_left))
}

impl StreamCallWatch {
    /// `for_stream(engine)`: a watch for the stream about to be read, or
    /// `None` when nothing bounds it.
    pub fn for_stream(engine: &QueryEngine) -> Option<Self> {
        if !engine.rc().stream_tool_call_cut_enabled {
            return None;
        }
        let (calls, budget_left) = stream_call_room(engine)?;
        Some(Self::new(engine, calls, budget_left))
    }

    /// `_StreamCallWatch(engine, room, budget_left=...)`.
    pub fn new(engine: &QueryEngine, room: i64, budget_left: Option<i64>) -> Self {
        Self {
            engine: engine.clone(),
            room,
            budget_left,
            keep: room.saturating_add(1),
            started: 0,
            completed: 0,
            open: std::collections::HashSet::new(),
            held: indexmap::IndexMap::new(),
            dropped: Vec::new(),
            cut: false,
        }
    }

    /// `_StreamCallWatch._pass(delta)`: what the loop is shown for `delta`.
    pub fn pass(&mut self, delta: ProviderDelta) -> Vec<ProviderDelta> {
        let mut shown = std::collections::VecDeque::new();
        self.pass_into(delta, &mut shown);
        shown.into()
    }

    /// [`pass`](Self::pass) writing what the loop is shown at the end of
    /// `shown`, the turn's own queue: a delta that is no tool call's is queued
    /// as it is, nothing is allocated for it, and the id of a call is copied
    /// only where it is first kept (a call's start).
    pub fn pass_into(
        &mut self,
        delta: ProviderDelta,
        shown: &mut std::collections::VecDeque<ProviderDelta>,
    ) {
        let kind = delta.kind;
        let Some(call_id) = delta.tool_call_id.as_deref().filter(|id| !id.is_empty()) else {
            shown.push_back(delta);
            return;
        };
        if kind == ProviderDeltaKind::ToolUseStart {
            if self.cut || self.started < self.keep {
                // After the cut a new call means the model is still writing:
                // let it through, and the loop stops reading at it.
                self.started += 1;
                self.open.insert(call_id.to_owned());
                shown.push_back(delta);
                return;
            }
            self.held.insert(call_id.to_owned(), vec![delta]);
            return;
        }
        let Some(slot) = self.held.get_index_of(call_id) else {
            if kind == ProviderDeltaKind::ToolUseStop {
                self.open.remove(call_id);
            }
            shown.push_back(delta);
            return;
        };
        match kind {
            ProviderDeltaKind::ToolUseInput => {
                if let Some((_, held)) = self.held.get_index_mut(slot) {
                    held.push(delta);
                }
            }
            ProviderDeltaKind::ToolUseStop => {
                let held = self
                    .held
                    .shift_remove_index(slot)
                    .map(|(_, held)| held)
                    .unwrap_or_default();
                if self.cut {
                    self.dropped.extend(
                        held.into_iter()
                            .map(|frame| frame.tool_input_delta.unwrap_or_default()),
                    );
                    return;
                }
                // The stop of a held call before the cut: a call before it was not
                // counted, so this one may still be within the room. Released whole.
                self.started += 1;
                shown.extend(held);
                shown.push_back(delta);
            }
            _ => shown.push_back(delta),
        }
    }

    /// `request(request)`: `request` asking the adapter to close finished
    /// calls once past the room.
    ///
    /// Until the message has begun more calls than the room, the adapter
    /// streams it exactly as it would unwatched; after that, a call it closes
    /// as soon as the next one begins is what lets the stream be cut while the
    /// model is still writing.
    pub fn request(&self, mut request: LLMRequest) -> LLMRequest {
        request.close_finished_tool_calls_after = Some(self.room);
        request
    }

    /// `finishing(delta)`: whether `delta` is something the stream already
    /// finished, read after the cut.
    pub fn finishing(&self, delta: &ProviderDelta) -> bool {
        match delta.kind {
            ProviderDeltaKind::Usage | ProviderDeltaKind::Finish => true,
            ProviderDeltaKind::ToolUseInput | ProviderDeltaKind::ToolUseStop => delta
                .tool_call_id
                .as_ref()
                .is_some_and(|id| self.open.contains(id)),
            _ => false,
        }
    }

    /// `completed(call)`: count `call`, just completed; `true` when the stream
    /// is cut after it.
    pub fn completed(&mut self, call: &ToolCall) -> bool {
        if self.cut || call.truncated_by_output_cap || call.args_partial_truncated {
            return false;
        }
        self.completed += 1;
        if self.completed > self.room {
            self.cut = true;
        }
        self.cut
    }

    /// `unread_text()`: the arguments streamed for calls that were held back
    /// and never shown.
    pub fn unread_text(&self) -> String {
        let pending = self
            .held
            .values()
            .flatten()
            .map(|frame| frame.tool_input_delta.as_deref().unwrap_or_default());
        self.dropped
            .iter()
            .map(String::as_str)
            .chain(pending)
            .collect()
    }

    /// The warning of a stream that failed after the cut (`query.py:6208`).
    pub fn failed_after_cut(&self, error_type: &str) {
        warn_failed_after_cut(&self.engine, error_type);
    }

    /// `cut_event(calls)`: record the cut: a warning in the log and a
    /// `tool_call_stream_cut` event.
    pub fn cut_event(&self, calls: &[ToolCall]) -> TurnEvent {
        let engine = &self.engine;
        let refused = (self.completed - self.room).max(0);
        let per_message = engine.rc().max_tool_calls_per_turn;
        let mut payload = Map::new();
        payload.insert("turn_id".into(), Value::from(engine.turn_id()));
        payload.insert("kept".into(), Value::from(calls.len()));
        payload.insert("room".into(), Value::from(self.room));
        payload.insert(
            "max_tool_calls_per_turn".into(),
            if per_message > 0 {
                Value::from(per_message)
            } else {
                Value::Null
            },
        );
        payload.insert(
            "budget_left".into(),
            self.budget_left.map_or(Value::Null, Value::from),
        );
        payload.insert("refused".into(), Value::from(refused));
        tracing::warn!(
            target: "protocore.runtime.query",
            "DIAG query.tool_call_stream.cut run={} turn={} kept={} room={} \
             max_tool_calls_per_turn={} budget_left={} refused={}",
            engine.config().run_id,
            engine.turn_id(),
            calls.len(),
            self.room,
            per_message,
            self.budget_left
                .map_or_else(|| "none".to_owned(), |left| left.to_string()),
            refused,
        );
        turn_event(engine, EventType::ToolCallStreamCut, payload)
    }
}

/// The warning of a stream that failed after the cut (`query.py:6208`).
fn warn_failed_after_cut(engine: &QueryEngine, error_type: &str) {
    tracing::warn!(
        target: "protocore.runtime.query",
        "DIAG query.tool_call_stream.failed_after_cut run={} error_type={}",
        engine.config().run_id,
        error_type,
    );
}

/// `_charge_cut_stream_usage(engine, result, notice, *, prompt_tokens,
/// unread, kind)`: charge a stream cut before its usage was read.
///
/// The output written up to the cut was generated, and is billed, whether or
/// not the provider got as far as reporting it. `kind` names the cut in the
/// log line of an estimate (`tool_call_stream` or `reasoning_only_stream`).
/// When the provider had the server's usage and settled it on the close
/// (`notice`), the run is charged exactly that, so the run and the
/// provider's ledger agree. Otherwise it is charged the run's own estimate
/// (one the provider recorded on the notice is the provider's and is not
/// adopted): the prompt is the request's calibrated estimate, the output the
/// estimate of the text, the reasoning and the call arguments streamed.
/// Either goes to the engine's usage and the run's token ledger like a usage
/// read from the stream; neither trains the prompt calibration, which takes
/// only what was read from a provider.
pub fn charge_cut_stream_usage(
    engine: &QueryEngine,
    result: &mut impl AttemptAccumulator,
    notice: &crate::contracts::llm::StreamCutNotice,
    prompt_tokens: i64,
    unread: &str,
    kind: &str,
) -> Result<(), TurnError> {
    use crate::runtime::query::dispatch::delegation::charge_run_work_tokens;
    if let Some(reported) = notice.usage.as_ref().filter(|_| !notice.estimated) {
        let n = |key: &str| reported.get(key).map_or(Ok(0), py_int);
        let (input_tokens, output_tokens) = (
            n("input_tokens").map_err(TurnError::from)?,
            n("output_tokens").map_err(TurnError::from)?,
        );
        let (cache_read, cache_creation) = (
            n("cache_read_tokens").map_err(TurnError::from)?,
            n("cache_creation_input_tokens").map_err(TurnError::from)?,
        );
        engine
            .with_state_host(|s| {
                s.total_usage
                    .add(input_tokens, output_tokens, cache_read, cache_creation)
            })
            .map_err(|e| TurnError::from(usage_overflow(e.to_string())))?;
        return charge_run_work_tokens(engine, input_tokens, output_tokens);
    }
    let rc = engine.rc();
    let written = result.with(|r| {
        let mut written = String::new();
        written.push_str(&r.text_buffer);
        written.push_str(&r.reasoning_buffer);
        for call in &r.tool_calls {
            written.push_str(&call.name);
            written.push_str(&crate::json_utils::dumps_serde(
                &Value::Object(call.arguments.clone()),
                crate::json_utils::DumpOptions::default().utf8(),
            ));
        }
        written.push_str(unread);
        written
    });
    let output_tokens = if written.is_empty() {
        0
    } else {
        crate::runtime::token_counting::estimate_tokens(&written, &rc)
    };
    engine
        .with_state_host(|s| s.total_usage.add(prompt_tokens, output_tokens, 0, 0))
        .map_err(|e| TurnError::from(usage_overflow(e.to_string())))?;
    charge_run_work_tokens(engine, prompt_tokens, output_tokens)?;
    tracing::warn!(
        target: "protocore.runtime.query",
        "DIAG query.{kind}.estimated_usage run={} turn={} input_tokens={} output_tokens={}",
        engine.config().run_id,
        engine.turn_id(),
        prompt_tokens,
        output_tokens,
    );
    Ok(())
}

/// `await _close_provider_streams(...)` under `closing_as_stream_cut(notice)`:
/// the provider's stream is closed as a stream cut, so a provider that keeps a
/// spend ledger settles the call instead of releasing it, and says what it
/// settled. A stream that cannot be closed is logged and left; a cancellation
/// goes on.
async fn close_as_cut(
    stream: &mut crate::ports::llm::ProviderStream,
    cx: &mut CallCx,
    notice: &mut crate::contracts::llm::StreamCutNotice,
) -> Result<(), TurnError> {
    let closed = cancellable_task(cx.cancel(), stream.aclose_cut(cx, notice)).await?;
    if let Err(error) = closed {
        if error.is_cancelled() {
            return Err(error.into());
        }
        let raised = error.raised();
        tracing::warn!(
            target: "protocore.runtime.query",
            "DIAG llm_stream.close_failed error_type={} error={}",
            raised.class().rsplit('.').next().unwrap_or("Exception"),
            raised.message(),
        );
    }
    Ok(())
}

/// `_reasoning_cut_retries(engine)` (`query.py:6342`): whether a reasoning-only
/// cut of the message about to stream would be retried.
///
/// The question the empty-model-turn policy answers for a cut: a retry is left
/// (`reasoning_length_cut_retries`) and it has a control to change. A cut it
/// would not retry winds the run down instead, and that is not a recovery to
/// bring forward.
pub fn reasoning_cut_retries(engine: &QueryEngine) -> bool {
    let round = engine.with_state_host(|s| s.reasoning_length_cut_count) + 1;
    if round > engine.rc().reasoning_length_cut_retries {
        return false;
    }
    super::recovery::reasoning_cut_change(engine, round).is_some()
}

/// `_ReasoningOnlyWatch` (`query.py:6356`): stops reading a message that has
/// only reasoned, up to a share of its output cap.
///
/// A model can fill a whole call's output cap with reasoning and write neither
/// an answer nor a tool call; the round is then retried by the reasoning-only
/// recovery after a minute of generation nobody reads. The watch counts the
/// reasoning the loop reads, as the run's character-based estimate, and once
/// the reasoning read has reached the limit it stops the stream at the next
/// reasoning delta, unless an answer or a tool call came first. The delta that
/// reaches the limit is read into the message like any other, so a provider that
/// sends its reasoning in one large chunk and then the answer keeps its answer,
/// and a cut round always has reasoning to be recovered as reasoning.
///
/// The reasoning text is estimated whole, and only once enough characters have
/// arrived to reach the limit at the densest characters-per-token ratio, so a
/// long stream is estimated a few times rather than per delta.
#[non_exhaustive]
pub struct ReasoningOnlyWatch {
    engine: QueryEngine,
    rc: crate::contracts::runtime_constants::SharedLoopConstants,
    /// `_limit`: the reasoning tokens the message may stream.
    pub limit: i64,
    max_tokens: i64,
    min_chars_per_token: f64,
    fragments: String,
    chars: i64,
    tokens: i64,
    next_check: i64,
    /// The message began to answer (text or a tool call), or its reasoning
    /// chunk said the answer follows: it is read to its end.
    pub answering: bool,
    /// The reasoning read so far has reached the limit: the next reasoning
    /// delta, unless an answer or a call comes first, stops the stream.
    pub reached: bool,
    /// The stream was stopped.
    pub cut: bool,
    /// The reasoning the delta past the limit carried: generated, but never
    /// read into the message.
    pub unread: String,
}

impl ReasoningOnlyWatch {
    /// `_ReasoningOnlyWatch(engine, limit, max_tokens)`.
    pub fn new(engine: &QueryEngine, limit: i64, max_tokens: i64) -> Self {
        let rc = engine.rc();
        let min_chars_per_token = [
            rc.token_count_chars_per_token_latin,
            rc.token_count_chars_per_token_cyrillic,
            rc.token_count_chars_per_token_cyrillic_json_escape,
            rc.token_count_chars_per_token_cjk,
            rc.token_count_chars_per_token_json_struct,
        ]
        .into_iter()
        .fold(f64::INFINITY, f64::min);
        let mut watch = Self {
            engine: engine.clone(),
            rc,
            limit,
            max_tokens,
            min_chars_per_token,
            fragments: String::new(),
            chars: 0,
            tokens: 0,
            next_check: 0,
            answering: false,
            reached: false,
            cut: false,
            unread: String::new(),
        };
        watch.next_check = watch.chars_for(limit);
        watch
    }

    /// `_ReasoningOnlyWatch.for_stream(engine, request)`: a watch for the
    /// message `request` asks for, or `None` when it is read to its end.
    ///
    /// Only a message the reasoning-only recovery would retry is watched: one
    /// that reasons, outside deep mode (where long reasoning is what was asked
    /// for) and outside a forced terminal call (whose empty rounds are retried
    /// by the forcing, on its own budget).
    pub fn for_stream(engine: &QueryEngine, request: &LLMRequest) -> Option<Self> {
        let ratio = engine.rc().reasoning_only_stream_cut_ratio;
        if ratio <= 0.0 {
            return None;
        }
        if engine.config().run_mode == "deep" {
            return None;
        }
        let limit = (ratio * request.max_tokens as f64) as i64;
        if limit <= 0 || limit >= request.max_tokens {
            return None;
        }
        if request.extra.get("enable_thinking") != Some(&Value::Bool(true)) {
            return None;
        }
        if super::super::forced_terminal::request_mode(engine).is_some() {
            return None;
        }
        if !reasoning_cut_retries(engine) {
            return None;
        }
        Some(Self::new(engine, limit, request.max_tokens))
    }

    /// `_chars_for(tokens)`: the fewest characters that could estimate to
    /// `tokens` more tokens.
    fn chars_for(&self, tokens: i64) -> i64 {
        ((tokens - 1).max(0) as f64 * self.min_chars_per_token) as i64
    }

    /// `stops_at(delta)`: read `delta`; `true` when the stream is to be stopped
    /// before it.
    ///
    /// That is a reasoning delta arriving once the reasoning already read has
    /// reached the limit, with still no answer text and no tool call. A
    /// reasoning delta whose chunk also begins the answer is the answer
    /// beginning: it is read, and so is the rest of the message.
    pub fn stops_at(&mut self, delta: &ProviderDelta) -> bool {
        if self.answering {
            return false;
        }
        let content = delta.content.as_deref().filter(|text| !text.is_empty());
        match delta.kind {
            ProviderDeltaKind::ToolUseStart
            | ProviderDeltaKind::ToolUseInput
            | ProviderDeltaKind::ToolUseStop => {
                self.answering = true;
                return false;
            }
            ProviderDeltaKind::Text if content.is_some() => {
                self.answering = true;
                return false;
            }
            _ => {}
        }
        let (ProviderDeltaKind::Thinking, Some(content)) = (delta.kind, content) else {
            return false;
        };
        if delta.answer_follows {
            self.answering = true;
            return false;
        }
        if self.reached {
            self.cut = true;
            self.unread = content.to_owned();
            return true;
        }
        self.fragments.push_str(content);
        self.chars += content.chars().count() as i64;
        if self.chars < self.next_check {
            return false;
        }
        self.tokens = crate::runtime::token_counting::estimate_tokens(&self.fragments, &self.rc);
        if self.tokens >= self.limit {
            self.reached = true;
            return false;
        }
        self.next_check = self
            .chars
            .saturating_add(self.chars_for(self.limit - self.tokens));
        false
    }

    /// `log_cut()`: the cut with what it was made on and what the retry will
    /// change. The reasoning counts are those of the reasoning read into the
    /// message, up to and including the delta that reached the limit. The
    /// round and the change are the ones the reasoning-only recovery is about
    /// to make of this cut.
    pub fn log_cut(&self) {
        let engine = &self.engine;
        let round = engine.with_state_host(|s| s.reasoning_length_cut_count) + 1;
        let change = super::recovery::reasoning_cut_change(engine, round);
        tracing::warn!(
            target: "protocore.runtime.query",
            "DIAG query.reasoning_only_stream.cut run={} turn={} round={} change={} \
             reasoning_tokens={} reasoning_chars={} limit={} ratio={} max_tokens={}",
            engine.config().run_id,
            engine.turn_id(),
            round,
            change.unwrap_or("None"),
            self.tokens,
            self.chars,
            self.limit,
            crate::prompts::value::float_repr(self.rc.reasoning_only_stream_cut_ratio),
            self.max_tokens,
        );
    }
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
    Some(began.saturating_add(budget).saturating_sub(timer.now()))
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
    reasoning_idle_timeout: Option<f64>,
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
        Self::with_budgets(
            rc.llm_stream_idle_timeout_seconds,
            rc.llm_stream_stall_threshold_seconds,
            Some(rc.llm_stream_reasoning_idle_timeout_seconds),
            first_delta_timeout,
        )
    }

    /// `_iter_with_idle_watchdog(source, idle_timeout=, stall_threshold=,
    /// reasoning_idle_timeout=, first_delta_timeout=)` as its caller gives
    /// the budgets: without a reasoning budget a thinking delta opens no
    /// window of its own.
    pub fn with_budgets(
        idle_timeout: f64,
        stall_threshold: f64,
        reasoning_idle_timeout: Option<f64>,
        first_delta_timeout: Option<f64>,
    ) -> Self {
        Self {
            idle_timeout,
            stall_threshold,
            reasoning_idle_timeout,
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
            _ if self.in_reasoning_window && self.reasoning_idle_timeout.is_some() => (
                self.reasoning_idle_timeout.unwrap_or(self.idle_timeout),
                "reasoning",
            ),
            _ => (self.idle_timeout, "baseline"),
        }
    }

    /// A delta came at `now`: the stall warning, then the windows.
    pub fn observe(&mut self, item: &StreamItem, now: std::time::Duration) {
        self.observe_kind(delta_kind(item), now);
    }

    /// [`IdleWatchdog::observe`] of a delta of `kind` (`None` for a kind
    /// that is neither thinking nor a heartbeat).
    pub fn observe_kind(&mut self, kind: Option<ProviderDeltaKind>, now: std::time::Duration) {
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
        if kind == Some(ProviderDeltaKind::Thinking) {
            if !self.in_reasoning_window {
                tracing::warn!(
                    target: "protocore.runtime.query",
                    "DIAG llm_stream.reasoning_window_open idle_timeout_s={:.1} \
                     reasoning_idle_timeout_s={}",
                    self.idle_timeout,
                    self.reasoning_idle_timeout
                        .map_or_else(|| "None".to_string(), crate::contracts::config::python_float_repr)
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

    /// The text of the idle error of a wait of `active` seconds in `window`.
    pub fn idle_message(&self, active: f64, window: &str) -> String {
        format!(
            "LLM stream idle for >{active:.1}s (window={window}, last_delta_seen=thinking={}) \
             \u{2014} terminating",
            if self.in_reasoning_window {
                "True"
            } else {
                "False"
            }
        )
    }

    /// `LLMStreamIdleError`, classified as a timeout the next provider may
    /// answer (`query.py:6237-6256`).
    pub fn idle_error(&self, active: f64, window: &str) -> crate::ports::PortError {
        use crate::contracts::llm::{
            LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason,
        };
        let message = self.idle_message(active, window);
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

/// `builtins.TimeoutError` (`asyncio.TimeoutError` and `socket.timeout`
/// are the same class).
const TIMEOUT_ERROR: &str = "builtins.TimeoutError";

/// What the pin's `read` logs for a stream that went idle after the cut: the
/// watchdog's own error (`type(exc).__name__`).
const IDLE_ERROR_CLASS: &str = "LLMStreamIdleError";

/// What [`next_watched_delta`] read.
#[non_exhaustive]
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
            // `except TimeoutError` around `wait_for(iterator.__anext__())`
            // (`query.py:6241`): a `TimeoutError` the provider's stream
            // raised itself (an `asyncio.timeout()` of its own read) is
            // taken as the watchdog's own timeout - the idle error, a
            // retryable timeout.
            Err(error) if error.is_instance(TIMEOUT_ERROR) => {
                return Ok(WatchedDelta::Idle(watchdog.idle_error(active, window)));
            }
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
/// anything else leaves the turn - an `UnbuiltError` too, which is a part
/// not built and not a provider that failed.
fn failed_attempt(error: crate::ports::PortError) -> Result<AttemptEnd, TurnError> {
    match error.swallow_unless_unbuilt() {
        Ok(e) => Ok(AttemptEnd::Raised(e)),
        Err(other) => Err(other.into()),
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
    // The reference adds Python integers; the engine's counters are `i64`.
    // A count past what a report may state is refused here, loudly, before
    // anything was added, instead of a sum below that overflows.
    for (key, count) in [
        ("cache_read_input_tokens", r),
        ("cache_creation_input_tokens", c),
        ("input_tokens", i),
        ("output_tokens", o),
    ] {
        if count.unsigned_abs() > crate::runtime::usage::USAGE_COUNT_LIMIT.unsigned_abs() {
            return Err(usage_overflow(format!(
                "the provider's usage {key} is {count}, past {}, the largest count a native \
                 engine reads",
                crate::runtime::usage::USAGE_COUNT_LIMIT
            )));
        }
    }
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
    engine
        .with_state(cx, |s| {
            s.total_usage.add(i, o, r, c)?;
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
            Ok::<_, crate::runtime::usage::UsageOverflow>(())
        })
        .map_err(|e| usage_overflow(e.to_string()))?;
    ledger.charge_tokens(i, o);
    if i > 0 {
        calibrate_token_estimate(engine, request, i, false);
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
/// The `OverflowError` of a usage count the engine cannot add: where the
/// reference's Python integers would grow, the native engine says so.
pub(crate) fn usage_overflow(message: String) -> crate::ports::PortError {
    crate::ports::PortError::exception(
        [
            "builtins.OverflowError".to_owned(),
            "builtins.ArithmeticError".to_owned(),
            "builtins.Exception".to_owned(),
            "builtins.BaseException".to_owned(),
        ],
        message,
    )
}

pub(crate) fn py_int(value: &Value) -> Result<i64, crate::ports::PortError> {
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

/// The factor a provider's count of a request moves the estimate to
/// (`query.py:5815-5820`): `observed` over the raw estimate `raw`, clamped
/// to `[1, 4]`; set outright for an `exact` count, half-way from `current`
/// for a usage report, rounded to three places. `None` when the move is too
/// small to write (under 0.02).
pub fn calibration_step(current: f64, observed: i64, raw: i64, exact: bool) -> Option<f64> {
    let measured = (observed as f64 / raw as f64).clamp(1.0, 4.0);
    let smoothed = if exact {
        py_round3(measured)
    } else {
        py_round3(current + (measured - current) * 0.5)
    };
    ((smoothed - current).abs() >= 0.02).then_some(smoothed)
}

/// `_calibrate_token_estimate(engine, request, observed, exact=)`
/// (`query.py:5772`).
pub fn calibrate_token_estimate(
    engine: &QueryEngine,
    request: &LLMRequest,
    observed: i64,
    exact: bool,
) {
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
    if exact {
        engine.with_state_host(|s| s.exact_count_model = Some(request.model.clone()));
    }
    if let Some(smoothed) = calibration_step(rc.token_estimate_calibration, observed, raw, exact) {
        engine.set_token_estimate_calibration(smoothed, &request.model);
    }
}

/// `round(x, 3)`: to the nearest thousandth, ties to even.
pub(super) fn py_round3(x: f64) -> f64 {
    (x * 1000.0).round_ties_even() / 1000.0
}

/// The digest of an empty tool surface: SHA-256 of nothing.
pub const EMPTY_SURFACE_DIGEST: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// `_tool_policy_digest` (`query.py:1882`).
pub fn tool_policy_digest(
    policy: &crate::contracts::tool_registry::ToolVisibilityPolicy,
) -> String {
    crate::contracts::observability::digest_of(&json!({
        "visible": policy.visible,
        "blocked": policy.blocked,
        "pinned": policy.pinned,
        "forced_pinned": policy.forced_pinned,
    }))
}

/// `_manifest_request(engine, request, call_purpose=...)` (`query.py:1822`):
/// with a sink configured, the manifest of the request about to be sent is
/// built, its reference stamped on the engine (`note_request_manifest`,
/// `query_engine.py:4634`), then handed to the sink; a sink that raises is
/// logged and the run goes on. Inert without a sink.
pub async fn manifest_request(
    engine: &QueryEngine,
    cx: &CallCx,
    request: &LLMRequest,
    call_purpose: &str,
) -> Result<Option<crate::contracts::observability::RequestManifest>, TurnError> {
    use crate::contracts::observability::{
        ManifestScope, REQUEST_MANIFEST_SCHEMA_KEY, build_request_manifest, constants_digest,
    };
    let config = engine.config();
    let Some(sink) = config.request_manifest_sink.clone() else {
        return Ok(None);
    };
    let provider_chain_model = match cx.ports().provider_chain.clone() {
        Some(chain) => Some(chain.current_model_name(cx)?),
        None => None,
    };
    let rc = engine.rc();
    let scope = ManifestScope {
        attempt_scope: format!("{}/{}/{}", config.run_id, engine.turn_id(), call_purpose),
        constants_sha256: constants_digest(&Value::Object(rc.to_document())),
        inline_value_max_bytes: rc.request_manifest_inline_value_max_bytes,
        provider_chain_position: engine.with_state_host(|s| s.provider_chain_advances),
        provider_chain_model,
    };
    let (manifest, bodies) =
        build_request_manifest(request, &scope).map_err(TurnError::Internal)?;
    let manifest_id = manifest.manifest_id();
    let mut reference = Map::new();
    reference.insert("manifest_id".into(), Value::from(manifest_id.clone()));
    reference.insert(
        REQUEST_MANIFEST_SCHEMA_KEY.into(),
        Value::from(manifest.manifest_schema_version),
    );
    reference.insert(
        "attempt_id".into(),
        Value::from(manifest.attempt_id.clone()),
    );
    engine.with_state_host(|s| s.last_request_manifest = Some(reference));
    let attempt_id = manifest.attempt_id.clone();
    let bodies: std::collections::BTreeMap<String, Vec<u8>> = bodies.into_iter().collect();
    match sink
        .record_request_manifest(cx, manifest.clone(), &manifest_id, bodies)
        .await
    {
        Ok(()) => {}
        // `except Exception as exc` (`query.py:1871`); anything else leaves,
        // an `UnbuiltError` too.
        Err(error) => {
            let raised = error.swallow_unless_unbuilt()?;
            tracing::warn!(
                target: "protocore.runtime.query",
                "request manifest sink failed for run={} attempt={} (err={}); the run continues \
                 without the record",
                config.run_id,
                attempt_id,
                raised.raised().message()
            );
        }
    }
    Ok(Some(manifest))
}

/// `_record_step_settings` (`query.py:1898`).
pub fn record_step_settings(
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
    let (rules_mark, previous, rung, manifest_id) = engine.with_state(cx, |s| {
        (
            s.deferral.tool_rules_mark.clone(),
            s.last_step_settings.clone(),
            s.provider_chain_advances,
            // `str(manifest["manifest_id"])` of `engine.last_request_manifest`.
            s.last_request_manifest
                .as_ref()
                .map(|m| match m.get("manifest_id") {
                    Some(Value::String(id)) => id.clone(),
                    Some(other) => crate::json_utils::marker::text(other),
                    None => String::new(),
                }),
        )
    });
    let values = obj(json!({
        "turn_id": engine.turn_id(),
        "model": request.model,
        "provider_model": provider_model,
        "provider_rung": rung,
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
        "request_manifest_id": manifest_id,
    }));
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

/// `_content_block_visibility(kind, tool_interleaved=..., narration_prefix=...)`
/// (`query.py:3369`): reasoning is collapsed, and so is text that shares a
/// message with a call that continues the run or that is a narration cut off
/// the answer; prose is public otherwise.
pub fn block_visibility(
    kind: ProviderDeltaKind,
    tool_interleaved: bool,
    narration_prefix: bool,
) -> &'static str {
    if kind == ProviderDeltaKind::Thinking || tool_interleaved || narration_prefix {
        "collapsed"
    } else {
        "public"
    }
}

/// `_tool_call_continues_run(engine, tool_name)` (`query.py:3533`): every
/// call but the run's terminal one guarantees another turn; an unnamed call
/// proves it only when the run has no terminal tool.
pub fn tool_call_continues_run(engine: &QueryEngine, tool_name: Option<&str>) -> bool {
    match engine.config().expected_terminal_tool.as_deref() {
        None => true,
        Some(terminal) => tool_name.is_some_and(|name| name != terminal),
    }
}

/// `_answer_narration_split_active(engine)` (`query.py:3434`).
pub fn answer_narration_split_active(engine: &QueryEngine) -> bool {
    let rc = engine.rc();
    rc.delegated_answer_narration_split_enabled
        && rc.delegated_answer_narration_scan_chars > 0
        && engine.with_state_host(|s| s.run_delegated)
}

/// `_settled_narration_split(engine, text, complete=...)` (`query.py:3452`):
/// `(narration, answer)` once knowable, `None` while the head may still grow.
pub fn settled_narration_split(
    engine: &QueryEngine,
    text: &str,
    complete: bool,
) -> Option<(String, String)> {
    let rc = engine.rc();
    let span = crate::runtime::answer_narration::leading_narration_span(
        text,
        rc.delegated_answer_narration_scan_chars,
        complete,
    );
    if !span.settled {
        return None;
    }
    if !span.found() {
        return Some((String::new(), text.to_string()));
    }
    let total = text.chars().count();
    let answer_chars = i64::try_from(total - span.length).unwrap_or(i64::MAX);
    if answer_chars < rc.delegated_answer_narration_min_answer_chars {
        return complete.then(|| (String::new(), text.to_string()));
    }
    let cut = text
        .char_indices()
        .nth(span.length)
        .map_or(text.len(), |(at, _)| at);
    Some((text[..cut].to_string(), text[cut..].to_string()))
}

/// `_terminal_tool_carries_answer_field(engine, terminal_tool)`
/// (`query.py:8816`): whether the terminal tool takes the answer in its
/// arguments; anything that cannot be read is treated as carrying it
/// (`except Exception: return True`, `:8844`, `:8850`), but a part not built
/// is not a schema that cannot be read and goes on as `UnbuiltError`.
fn terminal_tool_carries_answer_field(
    engine: &QueryEngine,
    cx: &CallCx,
    terminal_tool: &str,
) -> Result<bool, TurnError> {
    use crate::contracts::tool_roles::ToolArgumentSlot;
    let tool = match cx.ports().tools.get(cx, terminal_tool) {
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
    let config = engine.config();
    let answer_names: Vec<&String> = config
        .tool_roles
        .argument_aliases()
        .filter(|(slot, _)| *slot == ToolArgumentSlot::Answer)
        .flat_map(|(_, names)| names.iter())
        .collect();
    if answer_names.is_empty() {
        return Ok(true);
    }
    Ok(answer_names
        .iter()
        .any(|name| definition.parameters.properties.contains_key(name.as_str())))
}

/// `_suppress_terminal_only_meta_text(engine)` (`query.py:7815`): the text
/// of a forced terminal request, or of a terminal-only turn of a background
/// terminal tool after an answer was given, is narration nobody reads.
fn suppress_terminal_only_meta_text(engine: &QueryEngine, cx: &CallCx) -> Result<bool, TurnError> {
    if crate::runtime::forced_terminal::request_mode(engine).is_some() {
        return Ok(true);
    }
    if !engine.with_state_host(|s| s.terminal_only_active) {
        return Ok(false);
    }
    let Some(terminal_tool) = super::terminal::resolved_terminal_tool_name(engine) else {
        return Ok(false);
    };
    if terminal_tool_carries_answer_field(engine, cx, &terminal_tool)? {
        return Ok(false);
    }
    Ok(super::terminal::has_visible_assistant_prose_after_work(
        engine,
    )?)
}

/// `_pending_tool_call_names` (`query_engine.py:1280`): the name each
/// streamed call announced at its start, by call id, for the stop that
/// closes it. Not in `_REARM_PRESERVED_ATTRS`: an engine slot.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct PendingToolCallNames(pub std::collections::HashMap<String, String>);

/// `engine.remember_tool_name(tool_call_id, tool_name)` (`:2814`).
pub fn remember_tool_name(engine: &QueryEngine, tool_call_id: &str, tool_name: &str) {
    engine
        .slots()
        .with_unwitnessed(|names: &mut PendingToolCallNames| {
            names
                .0
                .insert(tool_call_id.to_string(), tool_name.to_string());
        });
}

/// `engine.tool_name_for(tool_call_id)` (`:2817`): `""` for an unknown id.
pub fn tool_name_for(engine: &QueryEngine, tool_call_id: &str) -> String {
    engine
        .slots()
        .with_unwitnessed(|names: &mut PendingToolCallNames| {
            names.0.get(tool_call_id).cloned().unwrap_or_default()
        })
}

/// `engine.forget_tool_name(tool_call_id)` (`:2820`).
pub fn forget_tool_name(engine: &QueryEngine, tool_call_id: &str) {
    engine
        .slots()
        .with_unwitnessed(|names: &mut PendingToolCallNames| {
            names.0.remove(tool_call_id);
        });
}

/// The `ValidationError` a `ProviderDelta` built from an event's payload
/// raises, as the attempt's failure.
fn delta_value_error(
    error: &crate::runtime::llm::delta_bridge::DeltaValueError,
) -> crate::ports::PortError {
    crate::ports::PortError::exception(
        [
            "pydantic_core._pydantic_core.ValidationError".to_owned(),
            "builtins.ValueError".to_owned(),
            "builtins.Exception".to_owned(),
            "builtins.BaseException".to_owned(),
        ],
        error.to_string(),
    )
}

/// The content blocks of one attempt (`query.py:5275-5305`, `:5360-5425`):
/// the index of the current block, the kind of the open one, whether the
/// last index went to a tool call, whether a call that continues the run
/// has started in this message, and the held head of a narration split.
struct Blocks {
    block_idx: i64,
    open: Option<ProviderDeltaKind>,
    last_block_was_tool: bool,
    tool_interleaved: bool,
    head: Option<String>,
    head_scan_available: bool,
}

impl Blocks {
    fn new(block_idx: i64) -> Self {
        Self {
            block_idx,
            open: None,
            last_block_was_tool: false,
            tool_interleaved: false,
            head: None,
            head_scan_available: false,
        }
    }

    fn next_idx(engine: &QueryEngine, cx: &mut CallCx) -> i64 {
        engine.with_state(cx, |s| s.next_block_idx())
    }

    async fn event(
        &self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        kind: EventType,
        payload: Value,
    ) -> Result<(), TurnError> {
        let evt = turn_event(engine, kind, obj(payload));
        yield_event(engine, cx, evt).await
    }

    /// `delta_to_turn_events(delta, ..., block_idx=block_idx)`.
    async fn emit(
        &self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        delta: &crate::contracts::llm::ProviderDelta,
    ) -> Result<(), TurnError> {
        let run_id = engine.config().run_id.clone();
        for evt in crate::runtime::llm::delta_bridge::delta_to_turn_events(
            delta,
            &run_id,
            &engine.turn_id(),
            self.block_idx,
        ) {
            yield_event(engine, cx, evt).await?;
        }
        Ok(())
    }

    /// `_text_delta_events(engine, text, block_idx=...)` (`query.py:3490`).
    async fn text(
        &self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        text: &str,
    ) -> Result<(), TurnError> {
        let mut d = crate::contracts::llm::ProviderDelta::new(ProviderDeltaKind::Text);
        d.content = Some(text.to_string());
        self.emit(engine, cx, &d).await
    }

    /// `_emit_pending_head(complete=...)` (`query.py:5375-5425`).
    async fn pending_head(
        &mut self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        result: &mut impl AttemptAccumulator,
        complete: bool,
    ) -> Result<(), TurnError> {
        let Some(head) = self.head.as_deref() else {
            return Ok(());
        };
        let Some((narration, answer)) = settled_narration_split(engine, head, complete) else {
            return Ok(());
        };
        self.head = None;
        if !narration.is_empty() {
            self.text(engine, cx, &narration).await?;
            self.event(
                engine,
                cx,
                EventType::ContentBlockStop,
                json!({
                    "turn_id": engine.turn_id(),
                    "block_idx": self.block_idx,
                    "visibility": block_visibility(ProviderDeltaKind::Text, self.tool_interleaved, true),
                }),
            )
            .await?;
            self.block_idx = Self::next_idx(engine, cx);
            self.event(
                engine,
                cx,
                EventType::ContentBlockStart,
                json!({
                    "turn_id": engine.turn_id(),
                    "block_idx": self.block_idx,
                    "kind": ProviderDeltaKind::Text.as_str(),
                    "visibility": block_visibility(ProviderDeltaKind::Text, self.tool_interleaved, false),
                }),
            )
            .await?;
            result.with(|r| r.narration_prefix_chars = narration.chars().count());
        }
        if !answer.is_empty() {
            self.text(engine, cx, &answer).await?;
        }
        Ok(())
    }

    /// Close the open block, its held head released first, on the block's
    /// settled visibility; nothing when no block is open.
    async fn close_open(
        &mut self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        result: &mut impl AttemptAccumulator,
    ) -> Result<(), TurnError> {
        let Some(kind) = self.open else {
            return Ok(());
        };
        self.pending_head(engine, cx, result, true).await?;
        self.event(
            engine,
            cx,
            EventType::ContentBlockStop,
            json!({
                "turn_id": engine.turn_id(),
                "block_idx": self.block_idx,
                "visibility": block_visibility(kind, self.tool_interleaved, false),
            }),
        )
        .await?;
        self.open = None;
        Ok(())
    }

    /// A text or thinking delta (`query.py:5528-5617`).
    async fn content(
        &mut self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        result: &mut impl AttemptAccumulator,
        delta: &crate::contracts::llm::ProviderDelta,
    ) -> Result<(), TurnError> {
        if self.open.is_some_and(|open| open != delta.kind) {
            self.close_open(engine, cx, result).await?;
            self.block_idx = Self::next_idx(engine, cx);
        }
        if self.open.is_none() {
            if self.last_block_was_tool {
                self.block_idx = Self::next_idx(engine, cx);
            }
            self.event(
                engine,
                cx,
                EventType::ContentBlockStart,
                json!({
                    "turn_id": engine.turn_id(),
                    "block_idx": self.block_idx,
                    "kind": delta.kind.as_str(),
                    "visibility": block_visibility(delta.kind, self.tool_interleaved, false),
                }),
            )
            .await?;
            self.open = Some(delta.kind);
            if self.head_scan_available && delta.kind == ProviderDeltaKind::Text {
                self.head = Some(String::new());
                self.head_scan_available = false;
            }
        }
        let content = delta.content.as_deref().unwrap_or("");
        if delta.kind == ProviderDeltaKind::Text {
            result.with(|r| r.text_buffer.push_str(content));
            if let Some(head) = self.head.as_mut() {
                head.push_str(content);
                return self.pending_head(engine, cx, result, false).await;
            }
        } else {
            result.with(|r| r.reasoning_buffer.push_str(content));
        }
        self.emit(engine, cx, delta).await
    }

    /// `tool_use_start` (`query.py:5647-5685`).
    async fn tool_use_start(
        &mut self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        result: &mut impl AttemptAccumulator,
        delta: &crate::contracts::llm::ProviderDelta,
    ) -> Result<(), TurnError> {
        self.tool_interleaved =
            self.tool_interleaved || tool_call_continues_run(engine, delta.tool_name.as_deref());
        self.close_open(engine, cx, result).await?;
        self.block_idx = Self::next_idx(engine, cx);
        self.last_block_was_tool = true;
        if let (Some(id), Some(name)) = (
            delta.tool_call_id.as_deref().filter(|id| !id.is_empty()),
            delta.tool_name.as_deref().filter(|name| !name.is_empty()),
        ) {
            remember_tool_name(engine, id, name);
        }
        self.emit(engine, cx, delta).await
    }

    /// `tool_use_stop` (`query.py:5697-5734`): the call is recorded with the
    /// parser's truncation signals, and the next block gets a fresh index.
    async fn tool_use_stop(
        &mut self,
        engine: &QueryEngine,
        cx: &mut CallCx,
        result: &mut impl AttemptAccumulator,
        delta: &crate::contracts::llm::ProviderDelta,
    ) -> Result<(), TurnError> {
        self.emit(engine, cx, delta).await?;
        if let Some(id) = delta.tool_call_id.as_deref().filter(|id| !id.is_empty()) {
            let call = ToolCall {
                id: id.to_string(),
                name: tool_name_for(engine, id),
                arguments: delta.tool_input_final.clone().unwrap_or_default(),
                truncated_by_output_cap: delta.truncated_by_output_cap,
                args_partial_truncated: delta.args_partial_truncated,
            };
            result.with(|r| r.tool_calls.push(call));
        }
        self.last_block_was_tool = false;
        self.block_idx = Self::next_idx(engine, cx);
        Ok(())
    }
}
