// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_result_entry_cap.py @ 5e0f073.
//!
//! Cutting a fresh tool result down to the per-result limit where it enters
//! the run: the whole value goes to the blob store first, and the text the
//! model is shown becomes its head (and, with a tail share, its end) and a
//! line naming the stored value.
//!
//! The work is split around the one await of the reference (`blob_store.put`)
//! so a host whose store is a Python object awaits it on its own loop:
//! [`entry_cap_plan`] decides, [`blob_put_request`] says what to store,
//! [`finish_cap`] cuts the text once the reference is known.
//! [`cap_fresh_result`] is the three over the [`BlobStore`] port.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::runtime_constants::LoopConstants;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::stores::BlobStore;
use crate::runtime::context::budgets::derive_budgets;
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::tool_dispatch::DispatchOutcome;

/// Metadata key set on a result that was cut on entry.
pub const TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY: &str = "protocore.tool_result_cut_on_entry";

/// The logger of the reference module.
pub const LOGGER: &str = "protocore.runtime.tool_result_entry_cap";

/// The content type the whole value is stored with.
pub const STORED_CONTENT_TYPE: &str = "text/plain; charset=utf-8";
/// The `label` metadata of the stored value.
pub const STORED_LABEL: &str = "tool_result";
/// The `stage` metadata of the stored value.
pub const STORED_STAGE: &str = "entry";

/// What `cap_fresh_result` decided before any await.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntryCapPlan {
    /// The per-result limit less the reserve, at least 1.
    pub limit: i64,
    /// The estimate of the whole text.
    pub original_tokens: i64,
}

/// `None` when the outcome passes unchanged: parked for approval, a question
/// to the user, empty, or within the limit.
pub fn entry_cap_plan(
    outcome: &DispatchOutcome,
    rc: &LoopConstants,
    reserve_tokens: i64,
) -> Option<EntryCapPlan> {
    if outcome.approval_required
        || outcome.ask_user_required
        || outcome.external_call_required
        || outcome.content.is_empty()
    {
        return None;
    }
    let limit =
        (derive_budgets(rc).tool_result_truncation_threshold - reserve_tokens.max(0)).max(1);
    let original_tokens = estimate_tokens(&outcome.content, rc);
    if original_tokens <= limit {
        return None;
    }
    Some(EntryCapPlan {
        limit,
        original_tokens,
    })
}

/// What to `put` into the blob store: the bytes, the content type and the
/// metadata; `None` when the tool already named where the value lives.
pub fn blob_put_request(outcome: &DispatchOutcome) -> Option<(Vec<u8>, Map<String, Value>)> {
    if outcome.canonical_ref.is_some() {
        return None;
    }
    let value = match outcome.canonical_content.as_deref() {
        Some(canonical) if !canonical.is_empty() => canonical,
        _ => outcome.content.as_str(),
    };
    let bytes = value.as_bytes().to_vec();
    let digest = Sha256::digest(&bytes);
    let mut metadata = Map::new();
    metadata.insert(
        "tool_call_id".into(),
        Value::from(outcome.tool_call.id.clone()),
    );
    metadata.insert("label".into(), Value::from(STORED_LABEL));
    metadata.insert("stage".into(), Value::from(STORED_STAGE));
    metadata.insert(
        "sha256".into(),
        Value::from(
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        ),
    );
    Some((bytes, metadata))
}

/// The pointer that replaces a capped result: its size, the limit, how much was kept and where the
/// rest is.
pub fn pointer(original_tokens: i64, limit: i64, kept_chars: usize, reference: &str) -> String {
    format!(
        "\n[Output truncated where it entered the run: {original_tokens} tokens is over \
         the per-result limit of {limit}, so only the first {kept_chars} characters are \
         shown. The whole result is stored as {reference}.]"
    )
}

/// The line standing where the middle of a head-and-tail cut was.
pub fn middle_marker(
    original_tokens: i64,
    limit: i64,
    omitted_chars: usize,
    reference: &str,
) -> String {
    format!(
        "\n\n[Output cut where it entered the run: {original_tokens} tokens is over \
         the per-result limit of {limit}, so {omitted_chars} characters are omitted \
         here, between the head and the end. The whole result is stored as {reference}.]\n\n"
    )
}

/// Code point boundaries of a text: offset of every char and the end.
pub struct Chars<'a> {
    text: &'a str,
    offsets: Option<Vec<usize>>,
}

impl<'a> Chars<'a> {
    /// The boundaries of `text`.
    pub fn new(text: &'a str) -> Self {
        let offsets = if text.is_ascii() {
            None
        } else {
            let mut all: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
            all.push(text.len());
            Some(all)
        };
        Self { text, offsets }
    }

    /// Code points.
    pub fn len(&self) -> usize {
        self.offsets
            .as_ref()
            .map_or(self.text.len(), |o| o.len() - 1)
    }

    /// The byte offset of code point `chars`.
    pub fn offset(&self, chars: usize) -> usize {
        self.offsets.as_ref().map_or(chars, |o| o[chars])
    }

    /// Whether the text is empty.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The first `chars` code points.
    pub fn head(&self, chars: usize) -> &'a str {
        &self.text[..self.offset(chars)]
    }

    /// The last `chars` code points.
    pub fn tail(&self, chars: usize) -> &'a str {
        &self.text[self.offset(self.len() - chars)..]
    }
}

/// `_head_within`: the longest prefix whose estimate fits `budget`.
pub fn head_within<'a>(chars: &Chars<'a>, budget: i64, rc: &LoopConstants) -> usize {
    if budget <= 0 {
        return 0;
    }
    let (mut low, mut high) = (0usize, chars.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        if estimate_tokens(chars.head(mid), rc) <= budget {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

/// `_tail_within`: the longest suffix whose estimate fits `budget`.
pub fn tail_within(chars: &Chars<'_>, budget: i64, rc: &LoopConstants) -> usize {
    if budget <= 0 {
        return 0;
    }
    let (mut low, mut high) = (0usize, chars.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        if estimate_tokens(chars.tail(mid), rc) <= budget {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

/// The cut outcome, given where the whole value is stored.
pub fn finish_cap(
    outcome: &DispatchOutcome,
    plan: &EntryCapPlan,
    reference: &str,
    rc: &LoopConstants,
) -> DispatchOutcome {
    let EntryCapPlan {
        limit,
        original_tokens,
    } = *plan;
    let content = outcome.content.as_str();
    let chars = Chars::new(content);
    let total = chars.len();
    let tail_share = rc.tool_result_entry_cap_tail_share;
    let (text, head_len, tail_len);
    if tail_share > 0.0 {
        let marker_budget =
            estimate_tokens(&middle_marker(original_tokens, limit, total, reference), rc);
        let mut kept_budget = limit - marker_budget;
        loop {
            // `int(kept_budget * tail_share)` truncates toward zero.
            let tail_budget = (kept_budget as f64 * tail_share).trunc() as i64;
            let head = head_within(&chars, kept_budget - tail_budget, rc);
            let rest = Chars::new(&content[chars.offset(head)..]);
            let tail = tail_within(&rest, tail_budget, rc);
            let tail_text = if tail > 0 { rest.tail(tail) } else { "" };
            let candidate = format!(
                "{}{}{}",
                chars.head(head),
                middle_marker(original_tokens, limit, total - head - tail, reference),
                tail_text
            );
            let overshoot = estimate_tokens(&candidate, rc) - limit;
            if overshoot <= 0 || kept_budget <= 0 {
                text = candidate;
                head_len = head;
                tail_len = tail;
                break;
            }
            kept_budget -= overshoot;
        }
    } else {
        let pointer_budget =
            estimate_tokens(&pointer(original_tokens, limit, total, reference), rc);
        let head = head_within(&chars, limit - pointer_budget, rc);
        text = format!(
            "{}{}",
            chars.head(head),
            pointer(original_tokens, limit, head, reference)
        );
        head_len = head;
        tail_len = 0;
    }
    tracing::warn!(
        target: LOGGER,
        "DIAG tool_result.cut_on_entry tool={} call={} tokens={} limit={} kept_chars={} \
         kept_tail_chars={} ref={}",
        outcome.tool_call.name,
        outcome.tool_call.id,
        original_tokens,
        limit,
        head_len + tail_len,
        tail_len,
        reference,
    );
    let mut out = outcome.clone();
    out.content = text;
    out.canonical_content = None;
    out.canonical_ref = Some(reference.to_string());
    let mut metadata = outcome.metadata.clone().unwrap_or_default();
    metadata.insert(
        TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY.into(),
        cut_record(original_tokens, limit, head_len + tail_len, tail_len),
    );
    out.metadata = Some(metadata);
    out
}

/// The value of [`TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY`].
pub fn cut_record(
    original_tokens: i64,
    limit: i64,
    kept_chars: usize,
    kept_tail_chars: usize,
) -> Value {
    let mut record = Map::new();
    record.insert("original_tokens".into(), Value::from(original_tokens));
    record.insert("limit".into(), Value::from(limit));
    record.insert("kept_chars".into(), Value::from(kept_chars));
    record.insert("kept_tail_chars".into(), Value::from(kept_tail_chars));
    Value::Object(record)
}

/// `await cap_fresh_result(outcome, *, rc, blob_store, tenant_id,
/// reserve_tokens=0)`: `None` when the outcome is returned unchanged.
pub async fn cap_fresh_result(
    cx: &CallCx,
    outcome: &DispatchOutcome,
    rc: &LoopConstants,
    blob_store: &dyn BlobStore,
    tenant_id: &str,
    reserve_tokens: i64,
) -> Result<Option<DispatchOutcome>, PortError> {
    let Some(plan) = entry_cap_plan(outcome, rc, reserve_tokens) else {
        return Ok(None);
    };
    let reference = match blob_put_request(outcome) {
        None => outcome.canonical_ref.clone().unwrap_or_default(),
        Some((bytes, metadata)) => {
            blob_store
                .put(cx, tenant_id, bytes, STORED_CONTENT_TYPE, Some(metadata))
                .await?
                .reference
        }
    };
    Ok(Some(finish_cap(outcome, &plan, &reference, rc)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::ToolCall;

    fn rc(threshold_ratio: f64, tail: f64) -> LoopConstants {
        LoopConstants {
            model_context_window: 10_000,
            tool_result_truncation_ratio: threshold_ratio,
            tool_result_entry_cap_tail_share: tail,
            ..LoopConstants::default()
        }
    }

    #[test]
    fn a_small_result_passes() {
        let outcome = DispatchOutcome::new(ToolCall::new("t", Map::new()), true, "short", false);
        assert!(entry_cap_plan(&outcome, &rc(0.5, 0.0), 0).is_none());
    }

    #[test]
    fn a_large_result_is_cut_within_the_limit() {
        for tail in [0.0, 0.3] {
            let rc = rc(0.01, tail);
            let body: String = (0..5000).map(|i| format!("line {i}\n")).collect();
            let outcome = DispatchOutcome::new(ToolCall::new("t", Map::new()), true, body, false);
            let plan = entry_cap_plan(&outcome, &rc, 0).expect("over the limit");
            let cut = finish_cap(&outcome, &plan, "blob://r", &rc);
            assert!(
                estimate_tokens(&cut.content, &rc) <= plan.limit,
                "tail={tail}"
            );
            assert_eq!(cut.canonical_ref.as_deref(), Some("blob://r"));
            assert!(
                cut.metadata
                    .unwrap()
                    .contains_key(TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY)
            );
        }
    }
}
