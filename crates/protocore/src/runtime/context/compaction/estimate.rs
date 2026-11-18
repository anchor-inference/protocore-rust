// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Token estimates of messages and histories, remembered per message
//! (`compaction.py:244-551`).
//!
//! A message behind an `Arc` is immutable, so its estimate is remembered
//! under the address of its allocation together with a weak reference to it:
//! the weak reference keeps the allocation's address from being reused while
//! the entry exists, so an address seen again is the same message, and an
//! estimator never keeps a history alive. The tunable ratios are part of the
//! key; the calibration factor is applied where the number is handed out.
//! Entries are evicted least recently used first, past
//! `MAX_TOKEN_ESTIMATE_CACHE_ENTRIES`. Every operation is O(1) amortised per
//! message; a history estimate is one pass over the history.
//!
//! A history longer than the bound would miss on every message: a pass from
//! the oldest to the newest evicts each entry just before the next pass asks
//! for it. So beside the bounded entries an estimator keeps the estimate of
//! every message that is still alive (a weak reference again, and nothing of
//! a dead message but its record, which a sweep drops once dead records
//! outnumber the live ones): an unchanged message is never walked twice
//! while it lives, which is what the reference's estimator promises
//! ("remembered for as long as the message lives"), at any history length.
//! The bound keeps its meaning for [`TokenEstimator::len`]; an estimator
//! bounded to no entries at all remembers nothing.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock, Weak};

use serde_json::Value;

use crate::constants::MAX_TOKEN_ESTIMATE_CACHE_ENTRIES;
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{ContentBlock, Message, message_image_refs};
use crate::exec::lock::{Level, LevelLock};
use crate::json_utils::{DumpOptions, dumps_serde};
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::tool_image_retention::evicted_image_tokens;

use super::block_text_for_estimation;

/// `json.dumps(value, sort_keys=True, default=str)`.
pub(crate) fn dumps_sorted(value: &Value) -> String {
    dumps_serde(
        value,
        DumpOptions {
            sort_keys: true,
            ..DumpOptions::default()
        },
    )
}

/// Python's `round(x)` of a float to an int: half to even.
pub fn py_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// The text used for estimation and summarising (`_message_text_for_estimation`).
pub fn message_text_for_estimation(message: &Message) -> String {
    let mut parts: Vec<std::borrow::Cow<'_, str>> = message
        .content_blocks
        .iter()
        .map(block_text_for_estimation)
        .collect();
    if let Some(reasoning) = message
        .reasoning_content
        .as_deref()
        .filter(|r| !r.is_empty())
    {
        parts.push(std::borrow::Cow::Borrowed(reasoning));
    }
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| p.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The RC values a per-message estimate depends on (`_token_estimate_signature`).
type Signature = [u64; 6];

fn signature(rc: &LoopConstants) -> Signature {
    [
        rc.token_count_chars_per_token_latin.to_bits(),
        rc.token_count_chars_per_token_cyrillic.to_bits(),
        rc.token_count_chars_per_token_cyrillic_json_escape
            .to_bits(),
        rc.token_count_chars_per_token_cjk.to_bits(),
        rc.token_count_chars_per_token_json_struct.to_bits(),
        rc.token_count_image_tokens as u64,
    ]
}

/// What replaying a message's opaque reasoning records costs (`_reasoning_items_tokens`).
pub fn reasoning_items_tokens(message: &Message, rc: &LoopConstants) -> i64 {
    let Some(items) = &message.reasoning_items else {
        return 0;
    };
    items
        .iter()
        .map(|item| match item.get("tokens") {
            Some(Value::Number(n)) if n.as_i64().is_some_and(|v| v >= 0) => n.as_i64().unwrap_or(0),
            Some(Value::Number(n)) if n.is_u64() => n.as_u64().map_or(0, |v| v as i64),
            _ => estimate_tokens(&dumps_sorted(&Value::Object(item.clone())), rc),
        })
        .sum()
}

/// The heuristic's own count of one message, before calibration
/// (`_estimate_message_tokens_uncached`).
pub fn estimate_message_tokens_uncached(message: &Message, rc: &LoopConstants) -> i64 {
    let mut total = message_image_refs(message).len() as i64 * rc.token_count_image_tokens;
    for block in &message.content_blocks {
        if matches!(block, ContentBlock::ImageRef(_)) {
            continue;
        }
        if let ContentBlock::ToolResult(result) = block {
            total += result.images.len() as i64 * rc.token_count_image_tokens;
        }
        total += estimate_tokens(&block_text_for_estimation(block), rc);
    }
    if let Some(reasoning) = message
        .reasoning_content
        .as_deref()
        .filter(|r| !r.is_empty())
    {
        total += estimate_tokens(reasoning, rc);
    }
    total + reasoning_items_tokens(message, rc)
}

struct Entry {
    message: Weak<Message>,
    signature: Signature,
    tokens: i64,
    stamp: u64,
}

/// Per-message token estimates, remembered for as long as the message lives
/// (`TokenEstimator`).
pub struct TokenEstimator {
    inner: LevelLock<Cache>,
}

/// The estimate of a live message, outside the bound.
struct Live {
    message: Weak<Message>,
    signature: Signature,
    tokens: i64,
}

struct Cache {
    max_entries: usize,
    entries: HashMap<usize, Entry>,
    /// Recency order with lazy deletion: `(key, stamp)`, stale when the
    /// entry's stamp moved on.
    order: VecDeque<(usize, u64)>,
    clock: u64,
    /// Every message estimated and still alive, by allocation.
    live: HashMap<usize, Live>,
    /// How many records `live` held after its last sweep.
    live_after_sweep: usize,
}

impl Cache {
    fn estimate(&mut self, message: &Arc<Message>, rc: &LoopConstants, sig: Signature) -> i64 {
        let key = Arc::as_ptr(message) as usize;
        if let Some(live) = self.live.get(&key)
            && live.signature == sig
            && Weak::as_ptr(&live.message) == Arc::as_ptr(message)
        {
            let tokens = live.tokens;
            if let Some(entry) = self.entries.get_mut(&key)
                && entry.signature == sig
            {
                // A bounded entry too: it is used, so it is the newest.
                self.clock += 1;
                entry.stamp = self.clock;
                self.order.push_back((key, self.clock));
                self.compact();
            }
            return tokens;
        }
        let tokens = self.estimate_bounded(message, rc, sig, key);
        if self.max_entries > 0 {
            self.remember_live(message, sig, key, tokens);
        }
        tokens
    }

    fn remember_live(&mut self, message: &Arc<Message>, sig: Signature, key: usize, tokens: i64) {
        self.live.insert(
            key,
            Live {
                message: Arc::downgrade(message),
                signature: sig,
                tokens,
            },
        );
        if self.live.len() > 2 * self.live_after_sweep + self.max_entries {
            self.live.retain(|_, live| live.message.strong_count() > 0);
            self.live_after_sweep = self.live.len();
        }
    }

    fn estimate_bounded(
        &mut self,
        message: &Arc<Message>,
        rc: &LoopConstants,
        sig: Signature,
        key: usize,
    ) -> i64 {
        self.clock += 1;
        let stamp = self.clock;
        if let Some(entry) = self.entries.get_mut(&key)
            && entry.signature == sig
            && Weak::as_ptr(&entry.message) == Arc::as_ptr(message)
        {
            entry.stamp = stamp;
            let tokens = entry.tokens;
            self.order.push_back((key, stamp));
            self.compact();
            return tokens;
        }
        let tokens = estimate_message_tokens_uncached(message, rc);
        self.entries.insert(
            key,
            Entry {
                message: Arc::downgrade(message),
                signature: sig,
                tokens,
                stamp,
            },
        );
        self.order.push_back((key, stamp));
        while self.entries.len() > self.max_entries {
            let Some((old, old_stamp)) = self.order.pop_front() else {
                break;
            };
            if self.entries.get(&old).is_some_and(|e| e.stamp == old_stamp) {
                self.entries.remove(&old);
            }
        }
        self.compact();
        tokens
    }

    /// Drops stale order records once they outnumber the live ones.
    fn compact(&mut self) {
        if self.order.len() <= 2 * self.entries.len() + self.max_entries {
            return;
        }
        let entries = &self.entries;
        self.order
            .retain(|(key, stamp)| entries.get(key).is_some_and(|e| e.stamp == *stamp));
    }
}

impl Default for TokenEstimator {
    fn default() -> Self {
        Self::new(MAX_TOKEN_ESTIMATE_CACHE_ENTRIES)
    }
}

impl TokenEstimator {
    /// An estimator remembering at most `max_entries` messages.
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: LevelLock::new(
                Level::Cell,
                Cache {
                    max_entries,
                    entries: HashMap::new(),
                    order: VecDeque::new(),
                    clock: 0,
                    live: HashMap::new(),
                    live_after_sweep: 0,
                },
            ),
        }
    }

    /// Token weight of one message, calibrated (`estimate_message`).
    pub fn estimate_message(&self, message: &Arc<Message>, rc: &LoopConstants) -> i64 {
        let sig = signature(rc);
        let raw = self.inner.with(|c| c.estimate(message, rc, sig));
        py_round(raw as f64 * rc.token_estimate_calibration)
    }

    /// Token weight of a sequence, paying only for messages not yet seen
    /// (`estimate_history`).
    pub fn estimate_history<'a, I>(&self, history: I, rc: &LoopConstants) -> i64
    where
        I: IntoIterator<Item = &'a Arc<Message>> + Clone,
    {
        let sig = signature(rc);
        let calibration = rc.token_estimate_calibration;
        let sum: i64 = self.inner.with(|c| {
            history
                .clone()
                .into_iter()
                .map(|m| py_round(c.estimate(m, rc, sig) as f64 * calibration))
                .sum()
        });
        let evicted = evicted_image_tokens(history.into_iter().map(|m| m.as_ref()), rc);
        sum - py_round(evicted as f64 * calibration)
    }

    /// [`estimate_history`](Self::estimate_history) and
    /// [`estimate_history_uncalibrated`](Self::estimate_history_uncalibrated)
    /// of one history in one pass: `(calibrated, uncalibrated)`.
    pub fn estimate_history_both<'a, I>(&self, history: I, rc: &LoopConstants) -> (i64, i64)
    where
        I: IntoIterator<Item = &'a Arc<Message>> + Clone,
    {
        let sig = signature(rc);
        let calibration = rc.token_estimate_calibration;
        let (calibrated, raw) = self.inner.with(|c| {
            history
                .clone()
                .into_iter()
                .fold((0i64, 0i64), |(calibrated, raw), m| {
                    let tokens = c.estimate(m, rc, sig);
                    (
                        calibrated + py_round(tokens as f64 * calibration),
                        raw + tokens,
                    )
                })
        });
        let evicted = evicted_image_tokens(history.into_iter().map(|m| m.as_ref()), rc);
        (
            calibrated - py_round(evicted as f64 * calibration),
            raw - evicted,
        )
    }

    /// The same sum in the heuristic's own tokens (`estimate_history_uncalibrated`).
    pub fn estimate_history_uncalibrated<'a, I>(&self, history: I, rc: &LoopConstants) -> i64
    where
        I: IntoIterator<Item = &'a Arc<Message>> + Clone,
    {
        let sig = signature(rc);
        let sum: i64 = self.inner.with(|c| {
            history
                .clone()
                .into_iter()
                .map(|m| c.estimate(m, rc, sig))
                .sum()
        });
        sum - evicted_image_tokens(history.into_iter().map(|m| m.as_ref()), rc)
    }

    /// Forget every remembered estimate (`clear`).
    pub fn clear(&self) {
        self.inner.with(|c| {
            c.entries.clear();
            c.order.clear();
            c.live.clear();
            c.live_after_sweep = 0;
        });
    }

    /// How many estimates are remembered (`__len__`).
    pub fn len(&self) -> usize {
        self.inner.with(|c| c.entries.len())
    }

    /// Whether it remembers no message.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The process-wide estimator (`_shared_estimator`).
pub fn shared_estimator() -> &'static TokenEstimator {
    static SHARED: OnceLock<TokenEstimator> = OnceLock::new();
    SHARED.get_or_init(TokenEstimator::default)
}

/// `estimate_message_tokens`: from the process-wide estimator.
pub fn estimate_message_tokens(message: &Arc<Message>, rc: &LoopConstants) -> i64 {
    shared_estimator().estimate_message(message, rc)
}

/// `estimate_history_tokens`: from the process-wide estimator.
pub fn estimate_history_tokens<'a, I>(history: I, rc: &LoopConstants) -> i64
where
    I: IntoIterator<Item = &'a Arc<Message>> + Clone,
{
    shared_estimator().estimate_history(history, rc)
}

/// `estimate_history_tokens` and `estimate_history_tokens_uncalibrated` of
/// one history in one pass, from the process-wide estimator:
/// `(calibrated, uncalibrated)`.
pub fn estimate_history_tokens_both<'a, I>(history: I, rc: &LoopConstants) -> (i64, i64)
where
    I: IntoIterator<Item = &'a Arc<Message>> + Clone,
{
    shared_estimator().estimate_history_both(history, rc)
}

/// `estimate_history_tokens_uncalibrated`: from the process-wide estimator.
pub fn estimate_history_tokens_uncalibrated<'a, I>(history: I, rc: &LoopConstants) -> i64
where
    I: IntoIterator<Item = &'a Arc<Message>> + Clone,
{
    shared_estimator().estimate_history_uncalibrated(history, rc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::MessageRole;

    #[test]
    fn remembers_by_allocation_and_evicts_oldest() {
        let rc = LoopConstants::default();
        let estimator = TokenEstimator::new(2);
        let a = Arc::new(Message::text_message(MessageRole::User, "alpha beta"));
        let b = Arc::new(Message::text_message(MessageRole::User, "gamma"));
        let c = Arc::new(Message::text_message(MessageRole::User, "delta"));
        let ea = estimator.estimate_message(&a, &rc);
        estimator.estimate_message(&b, &rc);
        estimator.estimate_message(&a, &rc);
        estimator.estimate_message(&c, &rc);
        assert_eq!(estimator.len(), 2);
        assert_eq!(estimator.estimate_message(&a, &rc), ea);
        for _ in 0..1000 {
            estimator.estimate_message(&a, &rc);
        }
        assert!(estimator.inner.with(|c| c.order.len()) < 20);
        drop(b);
        assert_eq!(py_round(2.5), 2);
        assert_eq!(py_round(3.5), 4);
    }

    #[test]
    fn a_history_longer_than_the_bound_is_walked_once_while_it_lives() {
        let rc = LoopConstants::default();
        let bound = 4;
        let estimator = TokenEstimator::new(bound);
        let history: Vec<Arc<Message>> = (0..bound * 3)
            .map(|i| {
                Arc::new(Message::text_message(
                    MessageRole::User,
                    format!("m{i} words"),
                ))
            })
            .collect();
        let first = estimator.estimate_history(history.iter(), &rc);
        let walked = |e: &TokenEstimator| e.inner.with(|c| c.live.len());
        assert_eq!(walked(&estimator), history.len());
        // The bound is the bound: the oldest entries were evicted.
        assert_eq!(estimator.len(), bound);
        // A second pass answers every message from its live record: none is
        // estimated again, so no bounded entry is made for it.
        let stamps = estimator.inner.with(|c| c.clock);
        assert_eq!(estimator.estimate_history(history.iter(), &rc), first);
        assert_eq!(estimator.inner.with(|c| c.clock), stamps + bound as u64);
        let (calibrated, raw) = estimator.estimate_history_both(history.iter(), &rc);
        assert_eq!(calibrated, first);
        assert_eq!(
            raw,
            estimator.estimate_history_uncalibrated(history.iter(), &rc)
        );
        // A dead message's record is swept, not kept.
        drop(history);
        for i in 0..64 {
            let m = Arc::new(Message::text_message(MessageRole::User, format!("x{i}")));
            estimator.estimate_message(&m, &rc);
        }
        assert!(walked(&estimator) <= 2 + bound + 1);
        // Bounded to nothing, an estimator remembers nothing.
        let none = TokenEstimator::new(0);
        let m = Arc::new(Message::text_message(MessageRole::User, "solo"));
        none.estimate_message(&m, &rc);
        assert_eq!(walked(&none), 0);
        estimator.clear();
        assert_eq!(walked(&estimator), 0);
    }
}
