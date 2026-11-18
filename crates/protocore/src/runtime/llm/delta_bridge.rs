// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/llm/delta_bridge.py @ 5e0f073.
//!
//! Between the Anthropic-style [`LLMStreamEvent`] and the loop's
//! [`ProviderDelta`] (`stream_events_to_provider_deltas`, one event at a
//! time here: [`provider_delta_of`]), and from a delta to the turn events it
//! emits ([`delta_to_turn_events`]).

use serde_json::{Map, Value, json};

use crate::contracts::llm::{FinishReason, LLMStreamEvent, ProviderDelta, ProviderDeltaKind};
use crate::contracts::types::is_truthy;
use crate::runtime::events::{EventType, TurnEvent};

/// The event names the translation acts on (`delta_bridge.py:43-114`); every
/// other name is dropped.
pub const MESSAGE_START: &str = "message_start";
/// The event that opens a content block.
pub const CONTENT_BLOCK_START: &str = "content_block_start";
/// The event of more text of a block.
pub const CONTENT_BLOCK_DELTA: &str = "content_block_delta";
/// The event that closes a block.
pub const CONTENT_BLOCK_STOP: &str = "content_block_stop";
/// The event that opens a tool call.
pub const TOOL_USE_START: &str = "tool_use_start";
/// The event of more of a call's arguments.
pub const TOOL_USE_INPUT_DELTA: &str = "tool_use_input_delta";
/// The event that closes a call.
pub const TOOL_USE_STOP: &str = "tool_use_stop";
/// The event of token usage.
pub const USAGE: &str = "usage";
/// The event that ends the message.
pub const MESSAGE_STOP: &str = "message_stop";

/// The kind a `content_block_delta` names for reasoning text.
pub const THINKING_KIND: &str = "thinking";

/// The [`ProviderDeltaKind`] an event of `name` becomes, `None` for the
/// names that yield nothing (`message_start`, `content_block_start`, the
/// unknown ones). A `content_block_delta` is `text` here; its `kind` in the
/// payload may make it `thinking`.
pub fn delta_kind_of(name: &str) -> Option<ProviderDeltaKind> {
    match name {
        CONTENT_BLOCK_DELTA | CONTENT_BLOCK_STOP => Some(ProviderDeltaKind::Text),
        TOOL_USE_START => Some(ProviderDeltaKind::ToolUseStart),
        TOOL_USE_INPUT_DELTA => Some(ProviderDeltaKind::ToolUseInput),
        TOOL_USE_STOP => Some(ProviderDeltaKind::ToolUseStop),
        USAGE => Some(ProviderDeltaKind::Usage),
        MESSAGE_STOP => Some(ProviderDeltaKind::Finish),
        _ => None,
    }
}

/// `_normalise_finish_reason` (`delta_bridge.py:121`) of `str(value).lower()`.
pub fn normalise_finish_reason(lowered: &str) -> FinishReason {
    match lowered {
        "stop" | "end_turn" => FinishReason::Stop,
        "tool_use" | "tool_call" => FinishReason::ToolUse,
        "length" | "max_tokens" | "max_output_tokens" => FinishReason::Length,
        "content_filter" | "filter" => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    }
}

/// `str(value).lower()` of a JSON value, as far as
/// [`normalise_finish_reason`] can tell its result apart: only a string can
/// lower to one of its names.
pub fn finish_reason_of_value(value: &Value) -> FinishReason {
    match value {
        Value::String(s) => normalise_finish_reason(&s.to_lowercase()),
        _ => FinishReason::Stop,
    }
}

/// A payload value `ProviderDelta` refuses, named by its field.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("1 validation error for ProviderDelta\n{field}\n  {expected}")]
#[non_exhaustive]
pub struct DeltaValueError {
    /// The field whose value was refused.
    pub field: &'static str,
    /// What it should have been.
    pub expected: &'static str,
}

const STR_EXPECTED: &str = "Input should be a valid string";
const DICT_EXPECTED: &str = "Input should be a valid dictionary";

fn opt_str(
    payload: &Map<String, Value>,
    key: &str,
    field: &'static str,
) -> Result<Option<String>, DeltaValueError> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(DeltaValueError {
            field,
            expected: STR_EXPECTED,
        }),
    }
}

/// The `ProviderDelta` one event becomes in `stream_events_to_provider_deltas`
/// (`delta_bridge.py:32`), `None` for the events it skips.
pub fn provider_delta_of(event: &LLMStreamEvent) -> Result<Option<ProviderDelta>, DeltaValueError> {
    let payload = &event.payload;
    let Some(kind) = delta_kind_of(&event.name) else {
        return Ok(None);
    };
    let delta = match event.name.as_str() {
        CONTENT_BLOCK_DELTA => {
            // `payload.get("text", "")`; a `None` there is refused by the model.
            let text = match payload.get("text") {
                None => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => {
                    return Err(DeltaValueError {
                        field: "content",
                        expected: STR_EXPECTED,
                    });
                }
            };
            let thinking =
                matches!(payload.get("kind"), Some(Value::String(k)) if k == THINKING_KIND);
            let mut d = ProviderDelta::new(if thinking {
                ProviderDeltaKind::Thinking
            } else {
                ProviderDeltaKind::Text
            });
            d.content = Some(text);
            d
        }
        CONTENT_BLOCK_STOP => {
            let mut d = ProviderDelta::new(kind);
            d.content = Some(String::new());
            d.is_block_end = true;
            d
        }
        TOOL_USE_START => {
            let mut d = ProviderDelta::new(kind);
            d.tool_call_id = opt_str(payload, "tool_call_id", "tool_call_id")?;
            d.tool_name = opt_str(payload, "tool_name", "tool_name")?;
            d
        }
        TOOL_USE_INPUT_DELTA => {
            let mut d = ProviderDelta::new(kind);
            d.tool_call_id = opt_str(payload, "tool_call_id", "tool_call_id")?;
            d.tool_input_delta = opt_str(payload, "partial_input_json", "tool_input_delta")?;
            d
        }
        TOOL_USE_STOP => {
            let mut d = ProviderDelta::new(kind);
            d.tool_call_id = opt_str(payload, "tool_call_id", "tool_call_id")?;
            d.tool_input_final = match payload.get("final_input") {
                None | Some(Value::Null) => None,
                Some(Value::Object(m)) => Some(m.clone()),
                Some(_) => {
                    return Err(DeltaValueError {
                        field: "tool_input_final",
                        expected: DICT_EXPECTED,
                    });
                }
            };
            d.is_block_end = true;
            d.truncated_by_output_cap = payload
                .get("truncated_by_output_cap")
                .is_some_and(is_truthy);
            d.args_partial_truncated = payload.get("args_partial_truncated").is_some_and(is_truthy);
            d
        }
        USAGE => {
            let mut d = ProviderDelta::new(kind);
            d.usage = Some(payload.clone());
            d
        }
        MESSAGE_STOP => {
            let mut d = ProviderDelta::new(kind);
            d.finish_reason = Some(
                payload
                    .get("stop_reason")
                    .map_or(FinishReason::Stop, finish_reason_of_value),
            );
            d
        }
        _ => return Ok(None),
    };
    Ok(Some(delta))
}

fn block_event(
    kind: EventType,
    run_id: &str,
    turn_id: &str,
    block_idx: i64,
    rest: Value,
) -> TurnEvent {
    let mut payload = Map::new();
    payload.insert("turn_id".into(), Value::from(turn_id));
    payload.insert("block_idx".into(), Value::from(block_idx));
    if let Value::Object(more) = rest {
        payload.extend(more);
    }
    TurnEvent::new(kind, run_id, payload)
}

/// `delta_to_turn_events(delta, run_id=, turn_id=, block_idx=)`
/// (`delta_bridge.py:135`): the turn events of one delta; `finish` and
/// `usage` are the loop's and give none.
pub fn delta_to_turn_events(
    delta: &ProviderDelta,
    run_id: &str,
    turn_id: &str,
    block_idx: i64,
) -> Vec<TurnEvent> {
    let text_delta = |delta_type: &str| -> Vec<TurnEvent> {
        match delta.content.as_deref() {
            Some(text) if !text.is_empty() => vec![block_event(
                EventType::ContentBlockDelta,
                run_id,
                turn_id,
                block_idx,
                json!({"delta": {"type": delta_type, "text": text}}),
            )],
            _ => Vec::new(),
        }
    };
    match delta.kind {
        ProviderDeltaKind::Text => text_delta("text_delta"),
        ProviderDeltaKind::Thinking => text_delta("thinking_delta"),
        ProviderDeltaKind::ToolUseStart => vec![block_event(
            EventType::ToolUseStart,
            run_id,
            turn_id,
            block_idx,
            json!({"tool_call_id": delta.tool_call_id, "tool_name": delta.tool_name}),
        )],
        ProviderDeltaKind::ToolUseInput => vec![block_event(
            EventType::ToolUseInputDelta,
            run_id,
            turn_id,
            block_idx,
            json!({
                "tool_call_id": delta.tool_call_id,
                "partial_input_json": delta.tool_input_delta.clone().unwrap_or_default(),
            }),
        )],
        ProviderDeltaKind::ToolUseStop => {
            // `delta.tool_input_final or {}`: an empty mapping is `{}` too.
            let final_input = delta.tool_input_final.clone().unwrap_or_default();
            vec![block_event(
                EventType::ToolUseStop,
                run_id,
                turn_id,
                block_idx,
                json!({"tool_call_id": delta.tool_call_id, "final_input": final_input}),
            )]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str, payload: Value) -> LLMStreamEvent {
        LLMStreamEvent {
            name: name.into(),
            payload: payload.as_object().cloned().unwrap_or_default(),
        }
    }

    #[test]
    fn finish_reason_lowered_and_defaulted() {
        let d = provider_delta_of(&event("message_stop", json!({"stop_reason": "MAX_TOKENS"})))
            .unwrap()
            .unwrap();
        assert_eq!(d.finish_reason, Some(FinishReason::Length));
        let d = provider_delta_of(&event("message_stop", json!({"stop_reason": null})))
            .unwrap()
            .unwrap();
        assert_eq!(d.finish_reason, Some(FinishReason::Stop));
    }

    #[test]
    fn skipped_events() {
        for name in ["message_start", "content_block_start", "ping"] {
            assert_eq!(provider_delta_of(&event(name, json!({}))).unwrap(), None);
        }
    }

    #[test]
    fn thinking_and_stop_flags() {
        let d = provider_delta_of(&event(
            "content_block_delta",
            json!({"text": "hm", "kind": "thinking"}),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(d.kind, ProviderDeltaKind::Thinking);
        let d = provider_delta_of(&event(
            "tool_use_stop",
            json!({"tool_call_id": "t", "final_input": {}, "args_partial_truncated": 1}),
        ))
        .unwrap()
        .unwrap();
        assert!(d.args_partial_truncated && !d.truncated_by_output_cap && d.is_block_end);
    }

    #[test]
    fn turn_events_of_deltas() {
        let mut d = ProviderDelta::new(ProviderDeltaKind::Text);
        d.content = Some(String::new());
        assert!(delta_to_turn_events(&d, "r", "t", 0).is_empty());
        let mut d = ProviderDelta::new(ProviderDeltaKind::ToolUseStop);
        d.tool_call_id = Some("c".into());
        let events = delta_to_turn_events(&d, "r", "t", 2);
        assert_eq!(events[0].kind, EventType::ToolUseStop);
        assert_eq!(events[0].payload["final_input"], json!({}));
        assert_eq!(events[0].payload["block_idx"], json!(2));
    }
}
