// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The per-tool soft cap of a run (`tool_dispatch.py:343-461`): the counter
//! a host declares on a child run's state, the advisory warning it gives
//! once a tool reaches its cap, and the annotation of the result the model
//! reads. Warn-only: it never changes whether the call succeeded.
//!
//! The counts and warnings live on the run's state
//! (`RunScopedData::tool_call_soft_cap_state`); one `with` of that state
//! counts a call, so two calls of one run never count the same slot. The
//! reference takes `cap_state.lock` (or the run's shared tool lock, or a
//! fresh `asyncio.Lock()` when neither can be awaited, which it then stores
//! as `cap_state.lock`) around the same step; the crate stores the same
//! lock (a fresh one is made by the host's side, [`ToolCallSoftCapState::lock_minted`])
//! and counts under the state's own lock instead of awaiting the host's
//! lock object.
//!
//! [`ToolCallSoftCapState::lock_minted`]: crate::contracts::run_state::ToolCallSoftCapState::lock_minted

use serde_json::{Map, Value};

use crate::contracts::run_state::RunScopedState;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::tool_dispatch::{
    TOOL_CALL_SOFT_CAP_METADATA_KEY, TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY,
    coerce_non_negative_int,
};

/// `_record_tool_call_soft_cap_warning(ctx=ctx, tool_name=...)`: count the
/// call and answer the warning when the count reached the cap.
pub fn record_tool_call_soft_cap_warning(
    state: &RunScopedState,
    tool_name: &str,
) -> Option<Map<String, Value>> {
    state.with(|data| {
        let limit = coerce_non_negative_int(
            data.tool_call_soft_caps
                .get(tool_name)
                .map(|v| Value::from(*v))
                .as_ref(),
        )?;
        if limit == 0 {
            return None;
        }
        // `lock = cap_state.lock or state.tool_shared_state_lock`; one that
        // is missing or cannot be awaited is `asyncio.Lock()`, minted by the
        // host's side; `cap_state.lock = lock`.
        let cap = &mut data.tool_call_soft_cap_state;
        if cap.lock.is_none() {
            cap.lock = data.tool_shared_state_lock.clone();
        }
        if cap.lock.is_none() || cap.lock_unusable {
            cap.lock = None;
            cap.lock_unusable = false;
            cap.lock_minted = true;
        }
        let counts = &mut data.tool_call_soft_cap_state.counts;
        let count =
            coerce_non_negative_int(counts.get(tool_name).map(|v| Value::from(*v)).as_ref())
                .unwrap_or(0)
                + 1;
        counts.insert(tool_name.to_owned(), count);
        if count < limit {
            return None;
        }
        let status = if count == limit {
            "reached"
        } else {
            "exceeded"
        };
        let message = if status == "reached" {
            format!(
                "Warning: {tool_name} call soft cap {limit} reached (call {count}). Continue only \
                 if necessary; expected work quality may decline after this point."
            )
        } else {
            format!(
                "Warning: {tool_name} call soft cap {limit} exceeded (call {count}). The tool \
                 still ran; expected work quality may decline."
            )
        };
        let mut warning = Map::new();
        warning.insert("tool_name".into(), Value::from(tool_name));
        warning.insert("limit".into(), Value::from(limit));
        warning.insert("count".into(), Value::from(count));
        warning.insert("status".into(), Value::from(status));
        warning.insert("message".into(), Value::from(message));
        data.tool_call_soft_cap_state.warnings.push(warning.clone());
        Some(warning)
    })
}

/// `_append_soft_cap_warning_to_content(content, warning)`.
pub fn append_soft_cap_warning_to_content(content: &str, warning: &Map<String, Value>) -> String {
    let message = match warning.get("message") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => crate::json_utils::marker::text(other),
    };
    let message = crate::runtime::text_analysis::pystr::strip(&message);
    if message.is_empty() {
        return content.to_owned();
    }
    let separator = if content.is_empty() { "" } else { "\n\n" };
    format!("{content}{separator}[Tool call soft-cap warning]\n{message}")
}

/// `_merge_soft_cap_warning_metadata(metadata, warning)`.
pub fn merge_soft_cap_warning_metadata(
    metadata: Option<&Map<String, Value>>,
    warning: &Map<String, Value>,
) -> Map<String, Value> {
    let mut merged = metadata.cloned().unwrap_or_default();
    let warning = Value::Object(warning.clone());
    merged.insert(TOOL_CALL_SOFT_CAP_METADATA_KEY.into(), warning.clone());
    let warnings = match merged.get(TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY) {
        Some(Value::Array(raw)) => {
            let mut all = raw.clone();
            all.push(warning);
            all
        }
        _ => vec![warning],
    };
    merged.insert(
        TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY.into(),
        Value::Array(warnings),
    );
    merged
}

/// `_annotate_tool_result_event(event, warning=, content=, metadata=)`.
pub fn annotate_tool_result_event(
    mut event: TurnEvent,
    warning: &Map<String, Value>,
    content: &str,
    metadata: &Map<String, Value>,
) -> TurnEvent {
    if event.kind != EventType::ToolResult {
        return event;
    }
    let payload = &mut event.payload;
    match payload.get_mut("content_blocks") {
        Some(Value::Array(blocks)) if !blocks.is_empty() => {
            if let Some(Value::Object(block)) = blocks.iter_mut().find(|block| {
                matches!(block, Value::Object(b) if b.get("type").and_then(Value::as_str) == Some("text"))
            }) {
                block.insert("text".into(), Value::from(content));
            }
        }
        _ => {
            let mut block = Map::new();
            block.insert("type".into(), Value::from("text"));
            block.insert("text".into(), Value::from(content));
            payload.insert(
                "content_blocks".into(),
                Value::Array(vec![Value::Object(block)]),
            );
        }
    }
    payload.insert("metadata".into(), Value::Object(metadata.clone()));
    if let Some(Value::Object(error)) = payload.get_mut("error") {
        error.insert("soft_cap_warning".into(), Value::Object(warning.clone()));
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_cap(limit: i64) -> RunScopedState {
        let state = RunScopedState::default();
        state.with(|d| {
            d.tool_call_soft_caps.insert("Read".into(), limit);
        });
        state
    }

    #[test]
    fn the_warning_comes_at_the_cap_and_after_it() {
        let state = state_with_cap(2);
        assert!(record_tool_call_soft_cap_warning(&state, "Read").is_none());
        let reached = record_tool_call_soft_cap_warning(&state, "Read").expect("reached");
        assert_eq!(reached["status"], "reached");
        assert_eq!(reached["count"], 2);
        let exceeded = record_tool_call_soft_cap_warning(&state, "Read").expect("exceeded");
        assert_eq!(exceeded["status"], "exceeded");
        state.with(|d| {
            assert_eq!(d.tool_call_soft_cap_state.counts["Read"], 3);
            assert_eq!(d.tool_call_soft_cap_state.warnings.len(), 2);
        });
    }

    #[test]
    fn a_count_without_a_lock_it_can_take_mints_one() {
        let state = state_with_cap(5);
        record_tool_call_soft_cap_warning(&state, "Read");
        state.with(|d| {
            assert!(d.tool_call_soft_cap_state.lock.is_none());
            assert!(d.tool_call_soft_cap_state.lock_minted);
        });
        // A lock of the host's that cannot be awaited is replaced too.
        let state = state_with_cap(5);
        state.with(|d| {
            d.tool_call_soft_cap_state.lock = Some(crate::ports::HostValue::new(7_i64));
            d.tool_call_soft_cap_state.lock_unusable = true;
        });
        record_tool_call_soft_cap_warning(&state, "Read");
        state.with(|d| {
            assert!(d.tool_call_soft_cap_state.lock.is_none());
            assert!(d.tool_call_soft_cap_state.lock_minted);
            assert!(!d.tool_call_soft_cap_state.lock_unusable);
        });
        // No count, no lock.
        let state = state_with_cap(0);
        record_tool_call_soft_cap_warning(&state, "Read");
        state.with(|d| assert!(!d.tool_call_soft_cap_state.lock_minted));
    }

    #[test]
    fn a_cap_of_zero_or_no_cap_counts_nothing() {
        let state = state_with_cap(0);
        assert!(record_tool_call_soft_cap_warning(&state, "Read").is_none());
        assert!(record_tool_call_soft_cap_warning(&state, "Write").is_none());
        state.with(|d| assert!(d.tool_call_soft_cap_state.counts.is_empty()));
    }

    #[test]
    fn the_annotation_appends_and_merges_as_the_reference_does() {
        let mut warning = Map::new();
        warning.insert("message".into(), Value::from("  careful  "));
        assert_eq!(
            append_soft_cap_warning_to_content("out", &warning),
            "out\n\n[Tool call soft-cap warning]\ncareful"
        );
        assert_eq!(
            append_soft_cap_warning_to_content("", &warning),
            "[Tool call soft-cap warning]\ncareful"
        );
        let merged = merge_soft_cap_warning_metadata(None, &warning);
        let again = merge_soft_cap_warning_metadata(Some(&merged), &warning);
        assert_eq!(
            again[TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
    }
}
