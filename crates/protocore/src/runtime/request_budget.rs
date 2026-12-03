// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/request_budget.py @ 0e80b0c.
//!
//! Hard context-window budgeting of an assembled request. The estimate is
//! local and free; a provider that can count the rendered request is asked
//! only near a limit, and its count is kept per request content.
//!
//! The functions read an [`LLMRequest`], whose messages are the
//! history's shared messages, so sizing a request walks it once and copies
//! nothing. Per-message digests are remembered per message allocation, as
//! the estimates are.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::contracts::llm::{LLMRequest, LlmError};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{Message, MessageRole, ToolDefinition};
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortError;
use crate::runtime::context::compaction::hex;
use crate::runtime::context::compaction::{estimate_history_tokens_uncalibrated, py_round};
use crate::runtime::tool_surface::{read_tool_surface, tool_surface_tokens};

/// How far ahead a backoff the constants put past what an `Instant` holds
/// is kept: a century, which is never in a process's life.
const NEVER_AGAIN: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// Request fields a request's size does not depend on.
const SIZE_INDEPENDENT_FIELDS: [&str; 4] = [
    "max_tokens",
    "temperature",
    "observability",
    "close_finished_tool_calls_after",
];

/// `extra` keys that move between iterations without changing the render.
const RENDER_NEUTRAL_EXTRA_KEYS: [&str; 3] = [
    "cache_breakpoints",
    "forced_tool_choice",
    "tool_choice_required",
];

/// How many message digests a process remembers.
const MAX_DIGEST_CACHE_ENTRIES: usize = 8192;

/// The token weight of a request's tool definitions
/// (`tool_surface_tokens(read_tool_surface(request.tools), rc)`).
pub fn request_surface_tokens(tools: &[ToolDefinition], rc: &LoopConstants) -> i64 {
    tool_surface_tokens(&read_tool_surface(tools), rc)
}

/// A refusal of the budget: `LLMContextWindowExceeded`, or a port's error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BudgetError {
    /// The request does not fit the context window.
    #[error("{0}")]
    ContextWindowExceeded(Box<LlmError>),
    /// A port failed while the request was sized.
    #[error(transparent)]
    Port(#[from] PortError),
}

fn exceeded(message: String) -> BudgetError {
    BudgetError::ContextWindowExceeded(Box::new(LlmError::context_window_exceeded(
        message, None, None, None,
    )))
}

/// The complete request before adaptive calibration
/// (`estimate_request_prompt_tokens_uncalibrated`).
pub fn estimate_request_prompt_tokens_uncalibrated(
    request: &LLMRequest,
    rc: &LoopConstants,
) -> i64 {
    estimate_history_tokens_uncalibrated(request.messages.iter(), rc)
        + request_surface_tokens(&request.tools, rc)
}

/// System messages and tool definitions (`estimate_request_overhead_tokens_uncalibrated`).
pub fn estimate_request_overhead_tokens_uncalibrated(
    request: &LLMRequest,
    rc: &LoopConstants,
) -> i64 {
    let system: Vec<Arc<Message>> = request
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::System)
        .cloned()
        .collect();
    estimate_history_tokens_uncalibrated(system.iter(), rc)
        + request_surface_tokens(&request.tools, rc)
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
pub fn estimate_request_prompt_tokens(request: &LLMRequest, rc: &LoopConstants) -> i64 {
    py_round(
        estimate_request_prompt_tokens_uncalibrated(request, rc) as f64
            * rc.token_estimate_calibration,
    )
}

/// [`estimate_request_prompt_tokens`] of a request whose messages were sized
/// already, `messages_uncalibrated` being their uncalibrated estimate (the
/// second number of `estimate_history_tokens_both`): a caller that sizes
/// the history for itself and then fits the request walks the history once.
pub fn estimate_request_prompt_tokens_from(
    request: &LLMRequest,
    rc: &LoopConstants,
    messages_uncalibrated: i64,
) -> i64 {
    py_round(
        (messages_uncalibrated + request_surface_tokens(&request.tools, rc)) as f64
            * rc.token_estimate_calibration,
    )
}

/// Clip one request so prompt and output fit the window (`fit_request_to_context`).
pub fn fit_request_to_context(
    request: LLMRequest,
    rc: &LoopConstants,
) -> Result<LLMRequest, BudgetError> {
    let prompt_tokens = estimate_request_prompt_tokens(&request, rc);
    fit_to_prompt_tokens(request, rc, prompt_tokens)
}

/// [`fit_request_to_context`] for a prompt already sized: the seam a caller
/// (or a test standing in for one that patches the estimate) fits through.
pub fn fit_request_to_prompt_tokens(
    request: LLMRequest,
    rc: &LoopConstants,
    prompt_tokens: i64,
) -> Result<LLMRequest, BudgetError> {
    fit_to_prompt_tokens(request, rc, prompt_tokens)
}

fn fit_to_prompt_tokens(
    mut request: LLMRequest,
    rc: &LoopConstants,
    prompt_tokens: i64,
) -> Result<LLMRequest, BudgetError> {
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
#[non_exhaustive]
pub struct CountAnchor {
    /// The model that counted.
    pub model: String,
    /// What the provider said that request rendered to.
    pub measured: i64,
    /// The content digest of every message that request carried.
    pub message_digests: HashSet<Arc<str>>,
    /// The digest of everything else that decides its size: model, tools, extra.
    pub frame_digest: String,
}

/// What one run has learned from counting (`ExactTokenCountCache`).
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ExactTokenCountCache {
    entries: indexmap::IndexMap<String, i64>,
    /// The last request counted, when one was.
    pub anchor: Option<Arc<CountAnchor>>,
    /// Before this instant counting is not attempted again.
    pub backoff_until: Option<Instant>,
}

impl ExactTokenCountCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// The count remembered under `key`.
    pub fn get(&mut self, key: &str) -> Option<i64> {
        let index = self.entries.get_index_of(key)?;
        let last = self.entries.len() - 1;
        self.entries.move_index(index, last);
        self.entries.get(key).copied()
    }

    /// Remember `count` under `key`, forgetting the oldest entries past `max_entries`.
    pub fn put(&mut self, key: &str, count: i64, max_entries: usize) {
        self.entries.shift_remove(key);
        self.entries.insert(key.to_string(), count);
        while self.entries.len() > max_entries {
            self.entries.shift_remove_index(0);
        }
    }

    /// How many counts it remembers.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it remembers none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn sha256(text: &str) -> String {
    crate::runtime::context::compaction::sha256_hex(text.as_bytes())
}

/// Pydantic's `model_dump_json` of a JSON dump: compact, non-ASCII kept.
fn compact_json(value: &Value) -> String {
    crate::json_utils::marker::document_to_string(value).unwrap_or_default()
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
    sha256(&message_json_without_created_at(message))
}

/// `message.model_dump_json(exclude={"created_at"})`.
pub fn message_json_without_created_at(message: &Message) -> String {
    let mut dumped = serde_json::to_value(message).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut dumped {
        map.shift_remove("created_at");
    }
    compact_json(&dumped)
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
#[non_exhaustive]
pub struct RequestDigests {
    /// The digest of each message.
    pub messages: Vec<Arc<str>>,
    /// The digest of everything else (system prompt, tools, settings).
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
fn frame_json(request: &LLMRequest) -> String {
    let mut extra = request.extra.clone();
    for key in RENDER_NEUTRAL_EXTRA_KEYS {
        extra.shift_remove(key);
    }
    let mut frame = Map::new();
    frame.insert("model".into(), Value::String(request.model.clone()));
    frame.insert(
        "tools".into(),
        serde_json::to_value(&request.tools).unwrap_or(Value::Null),
    );
    frame.insert("extra".into(), Value::Object(extra));
    debug_assert!(
        SIZE_INDEPENDENT_FIELDS
            .iter()
            .all(|k| !frame.contains_key(*k))
    );
    compact_json(&Value::Object(frame))
}

/// Digest `request` once (`request_digests`).
pub fn request_digests(request: &LLMRequest) -> RequestDigests {
    RequestDigests {
        messages: request.messages.iter().map(message_digest).collect(),
        frame: sha256(&frame_json(request)),
    }
}

/// Everything that decides the rendered size, in one digest (`request_content_key`).
pub fn request_content_key(request: &LLMRequest) -> String {
    request_digests(request).key()
}

/// The provider's exact counter, as the caller binds it: the port call with
/// the witness and the timeout applied (`asyncio.wait_for(counter(request))`).
pub type CountCall<'c> = &'c mut (
            dyn FnMut(
    LLMRequest,
) -> futures::future::BoxFuture<'c, Result<Option<i64>, CountFailure>>
                + Send
        );

/// How a count failed: an exception of the provider or the timeout.
#[derive(Debug)]
#[non_exhaustive]
pub enum CountFailure {
    /// `except Exception` takes it: the estimate is used.
    Failed(String),
    /// A cancellation or another `BaseException`: passes through.
    Raised(PortError),
}

/// Ask the provider what `request` renders to (`count_request_tokens_exactly`).
pub async fn count_request_tokens_exactly(
    request: &LLMRequest,
    counter: Option<CountCall<'_>>,
    rc: &LoopConstants,
    cache: Option<&LevelLock<ExactTokenCountCache>>,
    estimate: Option<i64>,
    digests: Option<&RequestDigests>,
) -> Result<Option<i64>, PortError> {
    if !rc.exact_token_count_enabled {
        return Ok(None);
    }
    let Some(counter) = counter else {
        return Ok(None);
    };
    if let Some(cache) = cache
        && cache.with(|c| c.backoff_until.is_some_and(|until| Instant::now() < until))
    {
        return Ok(None);
    }
    let key = match digests {
        Some(d) => d.key(),
        None => request_digests(request).key(),
    };
    if let Some(cache) = cache
        && let Some(cached) = cache.with(|c| c.get(&key))
    {
        return Ok(Some(cached));
    }
    let measured = match counter(request.clone()).await {
        Ok(measured) => measured,
        Err(CountFailure::Raised(error)) => return Err(error),
        Err(CountFailure::Failed(error)) => {
            if let Some(cache) = cache {
                // A backoff past what an `Instant` holds is one that never
                // ends: no deadline is kept and no count is tried again.
                let now = Instant::now();
                let until = now
                    .checked_add(crate::exec::clock::seconds(
                        rc.exact_token_count_failure_backoff_seconds,
                    ))
                    .unwrap_or_else(|| now + NEVER_AGAIN);
                cache.with(|c| c.backoff_until = Some(until));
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
    if let Some(cache) = cache {
        let max = usize::try_from(rc.exact_token_count_cache_max_entries).unwrap_or(0);
        cache.with(|c| c.put(&key, measured, max));
    }
    if let Some(estimate) = estimate {
        tracing::warn!(
            "DIAG request_budget.exact_count model={} estimate={estimate} measured={measured} \
             drift_ratio={:.3}",
            request.model,
            if estimate > 0 {
                measured as f64 / estimate as f64
            } else {
                0.0
            }
        );
    }
    Ok(Some(measured))
}

/// The largest undercount the counting margin is sized to catch (`worst_case_ratio`).
pub fn worst_case_ratio(rc: &LoopConstants) -> f64 {
    let margin = rc.exact_token_count_margin_ratio;
    if margin >= 1.0 {
        f64::INFINITY
    } else {
        1.0 / (1.0 - margin)
    }
}

/// The heuristic's size of what the last count did not see (`unmeasured_raw_tokens`).
pub fn unmeasured_raw_tokens(
    request: &LLMRequest,
    digests: &RequestDigests,
    anchor: &CountAnchor,
    rc: &LoopConstants,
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
        added += request_surface_tokens(&request.tools, rc);
    }
    added
}

fn count_warranted(
    request: &LLMRequest,
    digests: &RequestDigests,
    limit: i64,
    rc: &LoopConstants,
    anchor: Option<&CountAnchor>,
) -> bool {
    let Some(anchor) = anchor else {
        return true;
    };
    if anchor.model != request.model {
        return true;
    }
    let added = unmeasured_raw_tokens(request, digests, anchor, rc);
    if added == 0 {
        return anchor.measured >= limit;
    }
    anchor.measured as f64 + added as f64 * worst_case_ratio(rc) >= limit as f64
}

/// A request fitted to the window and the sizes the fit used (`FittedRequest`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FittedRequest {
    /// The request, fitted.
    pub request: LLMRequest,
    /// The heuristic's own count of the request, before calibration.
    pub raw_estimate: i64,
    /// The calibrated estimate.
    pub estimate: i64,
    /// What the provider said the request renders to, when it was asked.
    pub measured: Option<i64>,
}

/// [`fit_request_to_context`], sized by the provider near the edge
/// (`fit_request_to_context_measured`).
pub async fn fit_request_to_context_measured(
    request: LLMRequest,
    rc: &LoopConstants,
    counter: Option<CountCall<'_>>,
    cache: Option<&LevelLock<ExactTokenCountCache>>,
    on_measured: Option<&mut (dyn FnMut(i64) + Send)>,
) -> Result<FittedRequest, BudgetError> {
    let estimate = estimate_request_prompt_tokens(&request, rc);
    fit_request_to_context_measured_from(request, rc, estimate, counter, cache, on_measured).await
}

/// [`fit_request_to_context_measured`] on an `estimate` the caller made
/// (`estimate_request_prompt_tokens` as the module holds it, which a host
/// may have replaced).
pub async fn fit_request_to_context_measured_from(
    request: LLMRequest,
    rc: &LoopConstants,
    estimate: i64,
    counter: Option<CountCall<'_>>,
    cache: Option<&LevelLock<ExactTokenCountCache>>,
    on_measured: Option<&mut (dyn FnMut(i64) + Send)>,
) -> Result<FittedRequest, BudgetError> {
    let raw = py_round(estimate as f64 / rc.token_estimate_calibration);
    let mut measured = None;
    let clip_limit =
        rc.model_context_window - rc.request_context_safety_tokens - request.max_tokens;
    if near_limit(estimate, clip_limit, rc) {
        let digests = request_digests(&request);
        // The anchor is read out of the cache and the cache let go: what the
        // count awaits next is the host's, and the host may look at the cache.
        let anchor = cache.and_then(|c| c.with(|c| c.anchor.clone()));
        if count_warranted(&request, &digests, clip_limit, rc, anchor.as_deref()) {
            measured = count_request_tokens_exactly(
                &request,
                counter,
                rc,
                cache,
                Some(estimate),
                Some(&digests),
            )
            .await?;
            if let (Some(count), Some(cache)) = (measured, cache) {
                let anchor = CountAnchor {
                    model: request.model.clone(),
                    measured: count,
                    message_digests: digests.messages.iter().cloned().collect(),
                    frame_digest: digests.frame.clone(),
                };
                cache.with(|c| c.anchor = Some(Arc::new(anchor)));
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
