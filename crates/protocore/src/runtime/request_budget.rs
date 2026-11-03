// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/request_budget.py @ 5e0f073.
//!
//! Hard context-window budgeting of an assembled request. The estimate is
//! local and free; a provider that can count the rendered request is asked
//! only near a limit, and its count is kept per request content.
//!
//! The functions read an [`OutboundRequest`], whose messages are the
//! history's shared messages, so sizing a request walks it once and copies
//! nothing. Per-message digests are remembered per message allocation, as
//! the estimates are.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::contracts::llm::{LLMObservabilityContext, LLMRequest, LlmError};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{Message, MessageRole, ToolDefinition};
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortError;
use crate::runtime::context::compaction::{estimate_history_tokens_uncalibrated, py_round};
use crate::runtime::context::compaction::hex;

/// Request fields a request's size does not depend on.
const SIZE_INDEPENDENT_FIELDS: [&str; 3] = ["max_tokens", "temperature", "observability"];

/// `extra` keys that move between iterations without changing the render.
const RENDER_NEUTRAL_EXTRA_KEYS: [&str; 3] =
    ["cache_breakpoints", "forced_tool_choice", "tool_choice_required"];

/// How many message digests a process remembers.
const MAX_DIGEST_CACHE_ENTRIES: usize = 8192;

/// The token weight of a tool surface (`tool_surface_tokens(read_tool_surface(tools), rc)`).
///
/// The tool surface is the tools area's module; until it lands the caller
/// hands its costing in, and the budget never computes it itself.
pub type SurfaceTokens<'s> = &'s (dyn Fn(&[ToolDefinition], &LoopConstants) -> i64 + Sync);

/// A request as the turn builds it: the [`LLMRequest`] fields with the
/// messages shared with the history. [`OutboundRequest::to_llm_request`]
/// copies them out where a port takes the contract model.
#[derive(Clone, Debug, PartialEq)]
pub struct OutboundRequest {
    pub model: String,
    pub messages: Vec<Arc<Message>>,
    pub tools: Arc<Vec<ToolDefinition>>,
    pub max_tokens: i64,
    pub temperature: Option<f64>,
    pub extra: Map<String, Value>,
    pub observability: Option<LLMObservabilityContext>,
}

impl OutboundRequest {
    /// The contract model the provider port takes: one copy of the messages.
    pub fn to_llm_request(&self) -> LLMRequest {
        LLMRequest {
            model: self.model.clone(),
            messages: self.messages.iter().map(|m| (**m).clone()).collect(),
            tools: self.tools.as_ref().clone(),
            max_tokens: self.max_tokens,
            temperature: self.temperature,
            extra: self.extra.clone(),
            observability: self.observability.clone(),
        }
    }

    /// The request of a contract model (a host's request handed in).
    pub fn from_llm_request(request: LLMRequest) -> Self {
        Self {
            model: request.model,
            messages: request.messages.into_iter().map(Arc::new).collect(),
            tools: Arc::new(request.tools),
            max_tokens: request.max_tokens,
            temperature: request.temperature,
            extra: request.extra,
            observability: request.observability,
        }
    }
}

/// A refusal of the budget: `LLMContextWindowExceeded`, or a port's error.
#[derive(Debug, thiserror::Error)]
pub enum BudgetError {
    #[error("{0}")]
    ContextWindowExceeded(LlmError),
    #[error(transparent)]
    Port(#[from] PortError),
}

fn exceeded(message: String) -> BudgetError {
    BudgetError::ContextWindowExceeded(LlmError::context_window_exceeded(message, None, None, None))
}

/// The complete request before adaptive calibration
/// (`estimate_request_prompt_tokens_uncalibrated`).
pub fn estimate_request_prompt_tokens_uncalibrated(
    request: &OutboundRequest,
    rc: &LoopConstants,
    surface: SurfaceTokens<'_>,
) -> i64 {
    estimate_history_tokens_uncalibrated(request.messages.iter(), rc) + surface(&request.tools, rc)
}

/// System messages and tool definitions (`estimate_request_overhead_tokens_uncalibrated`).
pub fn estimate_request_overhead_tokens_uncalibrated(
    request: &OutboundRequest,
    rc: &LoopConstants,
    surface: SurfaceTokens<'_>,
) -> i64 {
    let system: Vec<Arc<Message>> = request
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::System)
        .cloned()
        .collect();
    estimate_history_tokens_uncalibrated(system.iter(), rc) + surface(&request.tools, rc)
}

/// The largest output cap after the safety margin (`fit_max_tokens`).
pub fn fit_max_tokens(
    prompt_tokens: i64,
    requested_max_tokens: i64,
    context_window: i64,
    safety_tokens: i64,
) -> Result<i64, BudgetError> {
    let usable_window = context_window - safety_tokens;
    if prompt_tokens >= usable_window {
        return Err(exceeded(format!(
            "estimated prompt fills the usable model context window ({prompt_tokens} >= \
             {usable_window}; context={context_window}, safety={safety_tokens})"
        )));
    }
    Ok(requested_max_tokens.min(usable_window - prompt_tokens))
}

/// The current prompt with adaptive calibration (`estimate_request_prompt_tokens`).
pub fn estimate_request_prompt_tokens(
    request: &OutboundRequest,
    rc: &LoopConstants,
    surface: SurfaceTokens<'_>,
) -> i64 {
    py_round(
        estimate_request_prompt_tokens_uncalibrated(request, rc, surface) as f64
            * rc.token_estimate_calibration,
    )
}

/// Clip one request so prompt and output fit the window (`fit_request_to_context`).
pub fn fit_request_to_context(
    request: OutboundRequest,
    rc: &LoopConstants,
    surface: SurfaceTokens<'_>,
) -> Result<OutboundRequest, BudgetError> {
    let prompt_tokens = estimate_request_prompt_tokens(&request, rc, surface);
    fit_to_prompt_tokens(request, rc, prompt_tokens)
}

fn fit_to_prompt_tokens(
    mut request: OutboundRequest,
    rc: &LoopConstants,
    prompt_tokens: i64,
) -> Result<OutboundRequest, BudgetError> {
    let max_tokens = fit_max_tokens(
        prompt_tokens,
        request.max_tokens,
        rc.model_context_window,
        rc.request_context_safety_tokens,
    )?;
    request.max_tokens = max_tokens;
    Ok(request)
}

/// Whether `estimate` is close enough to `limit` to be worth counting (`near_limit`).
pub fn near_limit(estimate: i64, limit: i64, rc: &LoopConstants) -> bool {
    estimate as f64 >= limit as f64 * (1.0 - rc.exact_token_count_margin_ratio)
}

/// The last full request the provider counted (`CountAnchor`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountAnchor {
    pub model: String,
    pub measured: i64,
    pub message_digests: HashSet<Arc<str>>,
    pub frame_digest: String,
}

/// What one run has learned from counting (`ExactTokenCountCache`).
#[derive(Debug, Default)]
pub struct ExactTokenCountCache {
    entries: indexmap::IndexMap<String, i64>,
    pub anchor: Option<CountAnchor>,
    /// Before this instant counting is not attempted again.
    pub backoff_until: Option<Instant>,
}

impl ExactTokenCountCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&mut self, key: &str) -> Option<i64> {
        let index = self.entries.get_index_of(key)?;
        let last = self.entries.len() - 1;
        self.entries.move_index(index, last);
        self.entries.get(key).copied()
    }

    pub fn put(&mut self, key: &str, count: i64, max_entries: usize) {
        self.entries.shift_remove(key);
        self.entries.insert(key.to_string(), count);
        while self.entries.len() > max_entries {
            self.entries.shift_remove_index(0);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn sha256(text: &str) -> String {
    crate::runtime::context::compaction::sha256_hex(text.as_bytes())
}

/// Pydantic's `model_dump_json` of a JSON dump: compact, non-ASCII kept.
fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

struct DigestEntry {
    message: Weak<Message>,
    digest: Arc<str>,
}

struct DigestMemo {
    entries: HashMap<usize, DigestEntry>,
    order: VecDeque<usize>,
}

fn digest_memo() -> &'static LevelLock<DigestMemo> {
    static MEMO: OnceLock<LevelLock<DigestMemo>> = OnceLock::new();
    MEMO.get_or_init(|| {
        LevelLock::new(
            Level::Cell,
            DigestMemo {
                entries: HashMap::new(),
                order: VecDeque::new(),
            },
        )
    })
}

/// A digest of what one message renders to; the creation time renders to
/// nothing (`message_digest`).
pub fn message_digest_uncached(message: &Message) -> String {
    let mut dumped = serde_json::to_value(message).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut dumped {
        map.shift_remove("created_at");
    }
    sha256(&compact_json(&dumped))
}

/// [`message_digest_uncached`], remembered per message allocation.
pub fn message_digest(message: &Arc<Message>) -> Arc<str> {
    let key = Arc::as_ptr(message) as usize;
    let memo = digest_memo();
    if let Some(found) = memo.with(|m| {
        m.entries
            .get(&key)
            .filter(|e| Weak::as_ptr(&e.message) == Arc::as_ptr(message))
            .map(|e| e.digest.clone())
    }) {
        return found;
    }
    let digest: Arc<str> = Arc::from(message_digest_uncached(message));
    memo.with(|m| {
        if m.entries
            .insert(
                key,
                DigestEntry {
                    message: Arc::downgrade(message),
                    digest: digest.clone(),
                },
            )
            .is_none()
        {
            m.order.push_back(key);
        }
        while m.entries.len() > MAX_DIGEST_CACHE_ENTRIES {
            let Some(old) = m.order.pop_front() else {
                break;
            };
            m.entries.remove(&old);
        }
    });
    digest
}

/// A request's content, digested per message and for the frame (`RequestDigests`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestDigests {
    pub messages: Vec<Arc<str>>,
    pub frame: String,
}

impl RequestDigests {
    /// `key`: one digest of every message digest and the frame.
    pub fn key(&self) -> String {
        let mut joined = String::with_capacity(self.messages.len() * 65 + 64);
        for digest in &self.messages {
            joined.push_str(digest);
            joined.push('\n');
        }
        joined.push_str(&self.frame);
        sha256(&joined)
    }
}

/// The frame of a request: its dump without the messages and the
/// size-independent fields, the render-neutral `extra` keys left out.
fn frame_json(request: &OutboundRequest) -> String {
    let mut extra = request.extra.clone();
    for key in RENDER_NEUTRAL_EXTRA_KEYS {
        extra.shift_remove(key);
    }
    let mut frame = Map::new();
    frame.insert("model".into(), Value::String(request.model.clone()));
    frame.insert(
        "tools".into(),
        serde_json::to_value(request.tools.as_ref()).unwrap_or(Value::Null),
    );
    frame.insert("extra".into(), Value::Object(extra));
    debug_assert!(SIZE_INDEPENDENT_FIELDS.iter().all(|k| !frame.contains_key(*k)));
    compact_json(&Value::Object(frame))
}

/// Digest `request` once (`request_digests`).
pub fn request_digests(request: &OutboundRequest) -> RequestDigests {
    RequestDigests {
        messages: request.messages.iter().map(message_digest).collect(),
        frame: sha256(&frame_json(request)),
    }
}

/// Everything that decides the rendered size, in one digest (`request_content_key`).
pub fn request_content_key(request: &OutboundRequest) -> String {
    request_digests(request).key()
}

/// The provider's exact counter, as the caller binds it: the port call with
/// the witness and the timeout applied (`asyncio.wait_for(counter(request))`).
pub type CountCall<'c> = &'c mut (dyn FnMut(
    LLMRequest,
) -> futures::future::BoxFuture<'c, Result<Option<i64>, CountFailure>>
                + Send);

/// How a count failed: an exception of the provider or the timeout.
#[derive(Debug)]
pub enum CountFailure {
    /// `except Exception` takes it: the estimate is used.
    Failed(String),
    /// A cancellation or another `BaseException`: passes through.
    Raised(PortError),
}

/// Ask the provider what `request` renders to (`count_request_tokens_exactly`).
pub async fn count_request_tokens_exactly(
    request: &OutboundRequest,
    counter: Option<CountCall<'_>>,
    rc: &LoopConstants,
    mut cache: Option<&mut ExactTokenCountCache>,
    estimate: Option<i64>,
    digests: Option<&RequestDigests>,
) -> Result<Option<i64>, PortError> {
    if !rc.exact_token_count_enabled {
        return Ok(None);
    }
    let Some(counter) = counter else {
        return Ok(None);
    };
    if let Some(cache) = cache.as_deref()
        && cache.backoff_until.is_some_and(|until| Instant::now() < until)
    {
        return Ok(None);
    }
    let key = match digests {
        Some(d) => d.key(),
        None => request_digests(request).key(),
    };
    if let Some(cache) = cache.as_deref_mut()
        && let Some(cached) = cache.get(&key)
    {
        return Ok(Some(cached));
    }
    let measured = match counter(request.to_llm_request()).await {
        Ok(measured) => measured,
        Err(CountFailure::Raised(error)) => return Err(error),
        Err(CountFailure::Failed(error)) => {
            if let Some(cache) = cache.as_deref_mut() {
                cache.backoff_until = Some(
                    Instant::now()
                        + Duration::from_secs_f64(rc.exact_token_count_failure_backoff_seconds.max(0.0)),
                );
            }
            tracing::warn!(
                "exact request token count failed for model={}; using the estimate, and not \
                 counting again for {:.0}s (err={error})",
                request.model,
                rc.exact_token_count_failure_backoff_seconds
            );
            return Ok(None);
        }
    };
    let Some(measured) = measured else {
        return Ok(None);
    };
    if measured <= 0 {
        tracing::warn!(
            "exact request token count for model={} returned {measured}; using the estimate",
            request.model
        );
        return Ok(None);
    }
    if let Some(cache) = cache.as_deref_mut() {
        let max = usize::try_from(rc.exact_token_count_cache_max_entries).unwrap_or(0);
        cache.put(&key, measured, max);
    }
    if let Some(estimate) = estimate {
        tracing::warn!(
            "DIAG request_budget.exact_count model={} estimate={estimate} measured={measured} \
             drift_ratio={:.3}",
            request.model,
            if estimate > 0 { measured as f64 / estimate as f64 } else { 0.0 }
        );
    }
    Ok(Some(measured))
}

/// The largest undercount the counting margin is sized to catch (`worst_case_ratio`).
pub fn worst_case_ratio(rc: &LoopConstants) -> f64 {
    let margin = rc.exact_token_count_margin_ratio;
    if margin >= 1.0 { f64::INFINITY } else { 1.0 / (1.0 - margin) }
}

/// The heuristic's size of what the last count did not see (`unmeasured_raw_tokens`).
pub fn unmeasured_raw_tokens(
    request: &OutboundRequest,
    digests: &RequestDigests,
    anchor: &CountAnchor,
    rc: &LoopConstants,
    surface: SurfaceTokens<'_>,
) -> i64 {
    let unseen: Vec<Arc<Message>> = request
        .messages
        .iter()
        .zip(&digests.messages)
        .filter(|(_, d)| !anchor.message_digests.contains(*d))
        .map(|(m, _)| m.clone())
        .collect();
    let mut added = if unseen.is_empty() {
        0
    } else {
        estimate_history_tokens_uncalibrated(unseen.iter(), rc)
    };
    if digests.frame != anchor.frame_digest {
        added += surface(&request.tools, rc);
    }
    added
}

fn count_warranted(
    request: &OutboundRequest,
    digests: &RequestDigests,
    limit: i64,
    rc: &LoopConstants,
    cache: Option<&ExactTokenCountCache>,
    surface: SurfaceTokens<'_>,
) -> bool {
    let Some(anchor) = cache.and_then(|c| c.anchor.as_ref()) else {
        return true;
    };
    if anchor.model != request.model {
        return true;
    }
    let added = unmeasured_raw_tokens(request, digests, anchor, rc, surface);
    if added == 0 {
        return anchor.measured >= limit;
    }
    anchor.measured as f64 + added as f64 * worst_case_ratio(rc) >= limit as f64
}

/// A request fitted to the window and the sizes the fit used (`FittedRequest`).
#[derive(Clone, Debug, PartialEq)]
pub struct FittedRequest {
    pub request: OutboundRequest,
    pub raw_estimate: i64,
    pub estimate: i64,
    pub measured: Option<i64>,
}

/// [`fit_request_to_context`], sized by the provider near the edge
/// (`fit_request_to_context_measured`).
pub async fn fit_request_to_context_measured(
    request: OutboundRequest,
    rc: &LoopConstants,
    counter: Option<CountCall<'_>>,
    mut cache: Option<&mut ExactTokenCountCache>,
    on_measured: Option<&mut (dyn FnMut(i64) + Send)>,
    surface: SurfaceTokens<'_>,
) -> Result<FittedRequest, BudgetError> {
    let estimate = estimate_request_prompt_tokens(&request, rc, surface);
    let raw = py_round(estimate as f64 / rc.token_estimate_calibration);
    let mut measured = None;
    let clip_limit = rc.model_context_window - rc.request_context_safety_tokens - request.max_tokens;
    if near_limit(estimate, clip_limit, rc) {
        let digests = request_digests(&request);
        if count_warranted(&request, &digests, clip_limit, rc, cache.as_deref(), surface) {
            measured = count_request_tokens_exactly(
                &request,
                counter,
                rc,
                cache.as_deref_mut(),
                Some(estimate),
                Some(&digests),
            )
            .await?;
            if let (Some(count), Some(cache)) = (measured, cache.as_deref_mut()) {
                cache.anchor = Some(CountAnchor {
                    model: request.model.clone(),
                    measured: count,
                    message_digests: digests.messages.iter().cloned().collect(),
                    frame_digest: digests.frame.clone(),
                });
            }
        }
    }
    let fitted = match measured {
        None => fit_to_prompt_tokens(request, rc, estimate)?,
        Some(count) => {
            if let Some(callback) = on_measured {
                callback(count);
            }
            fit_to_prompt_tokens(request, rc, count).map_err(|_| {
                exceeded(format!(
                    "counted prompt fills the usable model context window ({count} tokens; \
                     context={}, safety={})",
                    rc.model_context_window, rc.request_context_safety_tokens
                ))
            })?
        }
    };
    Ok(FittedRequest {
        request: fitted,
        raw_estimate: raw,
        estimate,
        measured,
    })
}

/// Lower-case hex, for callers of this module.
pub fn hex_digest(bytes: &[u8]) -> String {
    hex(bytes)
}
