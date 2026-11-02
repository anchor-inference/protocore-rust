// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Between the provider's stream events and the loop's deltas.
//!
//! The turn loop is wired against [`ProviderDelta`], while a provider
//! declares a stream of [`LLMStreamEvent`]. An adapter that already emits
//! deltas is used as it stands; one that emits stream events is translated
//! here, so the loop consumes either without knowing which it got.
//!
//! The other direction — a delta to the envelopes a reader sees — is the
//! emission the turn loop drives, and is equally pure: nothing here touches
//! the engine, and the caller passes the block index it currently holds.

use serde_json::{Map, Value};

use crate::contracts::llm::{LLMStreamEvent, ProviderDelta, ProviderDeltaKind};
use crate::runtime::events::{EventType, TurnEvent};

/// Read a payload field as text, absent or otherwise.
fn text_field(payload: &indexmap::IndexMap<String, Value>, key: &str) -> Option<String> {
    payload.get(key).and_then(|v| match v {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    })
}

/// Read a payload field the way a truthiness test reads it.
fn flag_field(payload: &indexmap::IndexMap<String, Value>, key: &str) -> bool {
    match payload.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Map a provider's own stop reason onto the four the loop knows.
///
/// Anything unrecognised passes through as an ordinary stop rather than
/// failing: a provider that invents a reason should end the turn, not the run.
pub fn normalise_finish_reason(value: &Value) -> &'static str {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    match text.to_lowercase().as_str() {
        "stop" | "end_turn" => "stop",
        "tool_use" | "tool_call" => "tool_use",
        "length" | "max_tokens" | "max_output_tokens" => "length",
        "content_filter" | "filter" => "content_filter",
        _ => "stop",
    }
}

/// Translate one stream event into the delta it carries, if it carries one.
///
/// A message start and a content-block start say nothing at this layer — the
/// loop emits its own start from its own state, and the block's kind arrives
/// with the first delta — and an event this layer does not know is dropped,
/// because it is telemetry rather than content.
pub fn event_to_provider_delta(event: &LLMStreamEvent) -> Option<ProviderDelta> {
    let payload = &event.payload;
    match event.name.as_str() {
        "message_start" | "content_block_start" => None,
        "content_block_delta" => {
            let text = text_field(payload, "text").unwrap_or_default();
            let kind = text_field(payload, "kind").unwrap_or_else(|| "text".to_string());
            Some(ProviderDelta {
                kind: if kind == "thinking" {
                    ProviderDeltaKind::Thinking
                } else {
                    ProviderDeltaKind::Text
                },
                content: Some(text),
                ..ProviderDelta::default()
            })
        }
        "content_block_stop" => Some(ProviderDelta {
            kind: ProviderDeltaKind::Text,
            content: Some(String::new()),
            is_block_end: true,
            ..ProviderDelta::default()
        }),
        "tool_use_start" => Some(ProviderDelta {
            kind: ProviderDeltaKind::ToolUseStart,
            tool_call_id: text_field(payload, "tool_call_id"),
            tool_name: text_field(payload, "tool_name"),
            ..ProviderDelta::default()
        }),
        "tool_use_input_delta" => Some(ProviderDelta {
            kind: ProviderDeltaKind::ToolUseInput,
            tool_call_id: text_field(payload, "tool_call_id"),
            tool_input_delta: text_field(payload, "partial_input_json"),
            ..ProviderDelta::default()
        }),
        // The two truncation flags an adapter attached to the stop event are
        // carried through deliberately. One drives the mid-call re-stream and
        // the other the synthetic-error result; dropping either here would
        // quietly cost every adapter on this pathway its recovery.
        "tool_use_stop" => Some(ProviderDelta {
            kind: ProviderDeltaKind::ToolUseStop,
            tool_call_id: text_field(payload, "tool_call_id"),
            tool_input_final: payload.get("final_input").and_then(|v| match v {
                Value::Object(map) => {
                    Some(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                }
                _ => None,
            }),
            is_block_end: true,
            truncated_by_output_cap: flag_field(payload, "truncated_by_output_cap"),
            args_partial_truncated: flag_field(payload, "args_partial_truncated"),
            ..ProviderDelta::default()
        }),
        "usage" => Some(ProviderDelta {
            kind: ProviderDeltaKind::Usage,
            usage: Some(payload.clone()),
            ..ProviderDelta::default()
        }),
        "message_stop" => Some(ProviderDelta {
            kind: ProviderDeltaKind::Finish,
            finish_reason: Some(
                normalise_finish_reason(payload.get("stop_reason").unwrap_or(&Value::Null))
                    .to_string(),
            ),
            ..ProviderDelta::default()
        }),
        _ => None,
    }
}

/// Translate one delta into the envelopes a reader sees, if any.
///
/// Pure: the caller passes the block index it currently holds, and nothing
/// here writes to the engine. A finish or a usage delta produces nothing,
/// because both are loop-level and are handled where the loop handles them.
pub fn delta_to_turn_events(
    delta: &ProviderDelta,
    run_id: &str,
    turn_id: &str,
    block_idx: i64,
) -> Vec<TurnEvent> {
    let mut events: Vec<TurnEvent> = Vec::new();
    let head = |payload: &mut Map<String, Value>| {
        payload.insert("turn_id".to_string(), Value::from(turn_id));
        payload.insert("block_idx".to_string(), Value::from(block_idx));
    };
    match delta.kind {
        ProviderDeltaKind::Text | ProviderDeltaKind::Thinking => {
            let Some(content) = delta.content.as_deref().filter(|c| !c.is_empty()) else {
                return events;
            };
            let delta_type = if delta.kind == ProviderDeltaKind::Thinking {
                "thinking_delta"
            } else {
                "text_delta"
            };
            let mut payload = Map::new();
            head(&mut payload);
            let mut inner = Map::new();
            inner.insert("type".to_string(), Value::from(delta_type));
            inner.insert("text".to_string(), Value::from(content));
            payload.insert("delta".to_string(), Value::Object(inner));
            events.push(TurnEvent::new(
                EventType::ContentBlockDelta,
                run_id,
                payload,
            ));
        }
        ProviderDeltaKind::ToolUseStart => {
            let mut payload = Map::new();
            head(&mut payload);
            payload.insert(
                "tool_call_id".to_string(),
                delta
                    .tool_call_id
                    .clone()
                    .map(Value::from)
                    .unwrap_or(Value::Null),
            );
            payload.insert(
                "tool_name".to_string(),
                delta
                    .tool_name
                    .clone()
                    .map(Value::from)
                    .unwrap_or(Value::Null),
            );
            events.push(TurnEvent::new(EventType::ToolUseStart, run_id, payload));
        }
        ProviderDeltaKind::ToolUseInput => {
            let mut payload = Map::new();
            head(&mut payload);
            payload.insert(
                "tool_call_id".to_string(),
                delta
                    .tool_call_id
                    .clone()
                    .map(Value::from)
                    .unwrap_or(Value::Null),
            );
            payload.insert(
                "partial_input_json".to_string(),
                Value::from(delta.tool_input_delta.clone().unwrap_or_default()),
            );
            events.push(TurnEvent::new(
                EventType::ToolUseInputDelta,
                run_id,
                payload,
            ));
        }
        ProviderDeltaKind::ToolUseStop => {
            let mut payload = Map::new();
            head(&mut payload);
            payload.insert(
                "tool_call_id".to_string(),
                delta
                    .tool_call_id
                    .clone()
                    .map(Value::from)
                    .unwrap_or(Value::Null),
            );
            let final_input = delta
                .tool_input_final
                .as_ref()
                .map(|map| Value::Object(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()))
                .unwrap_or_else(|| Value::Object(Map::new()));
            payload.insert("final_input".to_string(), final_input);
            events.push(TurnEvent::new(EventType::ToolUseStop, run_id, payload));
        }
        ProviderDeltaKind::Progress | ProviderDeltaKind::Finish | ProviderDeltaKind::Usage => {}
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn event(name: &str, payload: Vec<(&str, Value)>) -> LLMStreamEvent {
        let mut map: IndexMap<String, Value> = IndexMap::new();
        for (key, value) in payload {
            map.insert(key.to_string(), value);
        }
        LLMStreamEvent {
            name: name.to_string(),
            payload: map,
        }
    }

    #[test]
    fn the_boundary_events_carry_no_delta() {
        assert!(event_to_provider_delta(&event("message_start", vec![])).is_none());
        assert!(event_to_provider_delta(&event("content_block_start", vec![])).is_none());
        assert!(event_to_provider_delta(&event("something_else", vec![])).is_none());
    }

    #[test]
    fn a_thinking_block_delta_reads_as_thinking() {
        let delta = event_to_provider_delta(&event(
            "content_block_delta",
            vec![
                ("text", Value::from("hm")),
                ("kind", Value::from("thinking")),
            ],
        ))
        .expect("a delta");
        assert_eq!(delta.kind, ProviderDeltaKind::Thinking);
        assert_eq!(delta.content.as_deref(), Some("hm"));
    }

    #[test]
    fn a_block_stop_ends_the_block_with_no_text() {
        let delta = event_to_provider_delta(&event("content_block_stop", vec![])).expect("a delta");
        assert_eq!(delta.kind, ProviderDeltaKind::Text);
        assert!(delta.is_block_end);
        assert_eq!(delta.content.as_deref(), Some(""));
    }

    #[test]
    fn a_tool_stop_carries_both_truncation_flags_through() {
        let delta = event_to_provider_delta(&event(
            "tool_use_stop",
            vec![
                ("tool_call_id", Value::from("c1")),
                ("truncated_by_output_cap", Value::Bool(true)),
                ("args_partial_truncated", Value::Bool(true)),
            ],
        ))
        .expect("a delta");
        assert!(delta.truncated_by_output_cap);
        assert!(delta.args_partial_truncated);
        assert!(delta.is_block_end);
    }

    #[test]
    fn a_stop_reason_maps_onto_the_four_the_loop_knows() {
        assert_eq!(normalise_finish_reason(&Value::from("end_turn")), "stop");
        assert_eq!(
            normalise_finish_reason(&Value::from("tool_call")),
            "tool_use"
        );
        assert_eq!(
            normalise_finish_reason(&Value::from("max_tokens")),
            "length"
        );
        assert_eq!(
            normalise_finish_reason(&Value::from("filter")),
            "content_filter"
        );
        assert_eq!(normalise_finish_reason(&Value::from("who knows")), "stop");
    }

    #[test]
    fn a_message_stop_without_a_reason_finishes_as_a_stop() {
        let delta = event_to_provider_delta(&event("message_stop", vec![])).expect("a delta");
        assert_eq!(delta.kind, ProviderDeltaKind::Finish);
        assert_eq!(delta.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn an_empty_text_delta_produces_no_envelope() {
        let delta = ProviderDelta {
            kind: ProviderDeltaKind::Text,
            content: Some(String::new()),
            ..ProviderDelta::default()
        };
        assert!(delta_to_turn_events(&delta, "r", "t", 0).is_empty());
    }

    #[test]
    fn a_text_delta_becomes_one_content_block_delta() {
        let delta = ProviderDelta {
            kind: ProviderDeltaKind::Text,
            content: Some("hello".to_string()),
            ..ProviderDelta::default()
        };
        let events = delta_to_turn_events(&delta, "r", "t", 3);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventType::ContentBlockDelta);
        assert_eq!(events[0].payload["block_idx"], Value::from(3));
        assert_eq!(
            events[0].payload["delta"]["type"],
            Value::from("text_delta")
        );
    }

    #[test]
    fn a_tool_stop_without_a_final_input_writes_an_empty_mapping() {
        let delta = ProviderDelta {
            kind: ProviderDeltaKind::ToolUseStop,
            tool_call_id: Some("c1".to_string()),
            ..ProviderDelta::default()
        };
        let events = delta_to_turn_events(&delta, "r", "t", 1);
        assert_eq!(events[0].payload["final_input"], Value::Object(Map::new()));
    }

    #[test]
    fn the_loop_level_deltas_produce_nothing() {
        for kind in [ProviderDeltaKind::Finish, ProviderDeltaKind::Usage] {
            let delta = ProviderDelta {
                kind,
                ..ProviderDelta::default()
            };
            assert!(delta_to_turn_events(&delta, "r", "t", 0).is_empty());
        }
    }
}
