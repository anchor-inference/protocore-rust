// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Steer and follow-up queues, the live model and thinking choice, and the
//! helper that hands a cancelled run's queued text back to its composer.

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::runtime_constants::RuntimeConstants;

pub const KIND_STEER: &str = "steer";
pub const KIND_FOLLOW_UP: &str = "follow_up";

pub const MODE_ONE_AT_A_TIME: &str = "one-at-a-time";
pub const MODE_ALL: &str = "all";

/// One pending steer or follow-up item.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedPrompt {
    pub id: String,
    pub kind: String,
    pub text: String,
    pub attachments: Vec<Value>,
}

impl QueuedPrompt {
    /// The fields in declaration order, which is the order a dump prints them.
    pub fn to_map(&self) -> IndexMap<String, Value> {
        let mut out = IndexMap::new();
        out.insert("id".into(), Value::from(self.id.clone()));
        out.insert("kind".into(), Value::from(self.kind.clone()));
        out.insert("text".into(), Value::from(self.text.clone()));
        out.insert("attachments".into(), Value::Array(self.attachments.clone()));
        out
    }

    pub fn from_value(raw: &Value) -> Result<Self, String> {
        let id = raw
            .get("id")
            .ok_or_else(|| String::from("id"))?
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| raw["id"].to_string());
        let kind = raw
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| String::from("kind"))?
            .to_string();
        let text = raw
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let attachments = match raw.get("attachments") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        Ok(Self {
            id,
            kind,
            text,
            attachments,
        })
    }
}

/// What an append must refuse before the item joins the queue.
pub fn refuse_enqueue(
    queue_len: usize,
    text: &str,
    rc: &RuntimeConstants,
) -> Result<(), String> {
    if !rc.steer_follow_up_enabled {
        return Err("steer_follow_up_disabled".into());
    }
    if text.chars().count() as i64 > rc.max_queued_chars {
        return Err("queued_item_too_long".into());
    }
    if queue_len as i64 >= rc.max_queued_items {
        return Err("queue_full".into());
    }
    Ok(())
}

/// How many of the queued items this turn takes.
pub fn placed_count(queue_len: usize, mode: &str) -> usize {
    if queue_len == 0 {
        return 0;
    }
    if mode == MODE_ALL { queue_len } else { 1 }
}

/// The body one user message carries for the placed items.
pub fn placed_body(texts: &[String]) -> Option<String> {
    let kept: Vec<&str> = texts
        .iter()
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
        .collect();
    if kept.is_empty() {
        return None;
    }
    Some(kept.join("\n\n"))
}

/// Refuse a live control choice that would turn thinking off in deep mode.
pub fn validate_thinking_for_mode(run_mode: &str, thinking_enabled: bool) -> Result<(), String> {
    if run_mode != "direct" && run_mode != "deep" {
        return Err("invalid_run_mode".into());
    }
    if run_mode == "deep" && !thinking_enabled {
        return Err("deep_requires_thinking".into());
    }
    Ok(())
}

/// The key one lane's lease is held under.
pub fn lease_key(scope_id: &str, session_id: &str, lane: &str) -> String {
    format!("pc:lease:{scope_id}:{session_id}:{lane}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_append_refuses_a_disabled_queue_an_overlong_item_and_a_full_queue() {
        let mut rc = RuntimeConstants::default();
        rc.steer_follow_up_enabled = false;
        assert_eq!(
            refuse_enqueue(0, "hi", &rc),
            Err("steer_follow_up_disabled".into())
        );
        rc.steer_follow_up_enabled = true;
        rc.max_queued_chars = 2;
        rc.max_queued_items = 1;
        assert_eq!(
            refuse_enqueue(0, "long", &rc),
            Err("queued_item_too_long".into())
        );
        assert_eq!(refuse_enqueue(1, "hi", &rc), Err("queue_full".into()));
        assert!(refuse_enqueue(0, "hi", &rc).is_ok());
    }

    #[test]
    fn a_turn_takes_one_item_or_the_whole_queue() {
        assert_eq!(placed_count(0, MODE_ALL), 0);
        assert_eq!(placed_count(3, MODE_ALL), 3);
        assert_eq!(placed_count(3, MODE_ONE_AT_A_TIME), 1);
    }

    #[test]
    fn the_placed_items_join_into_one_body() {
        assert_eq!(placed_body(&[]), None);
        assert_eq!(placed_body(&["  ".to_string()]), None);
        assert_eq!(
            placed_body(&[" a ".to_string(), "b".to_string()]),
            Some("a\n\nb".to_string())
        );
    }

    #[test]
    fn deep_may_not_turn_thinking_off() {
        assert_eq!(
            validate_thinking_for_mode("sideways", true),
            Err("invalid_run_mode".into())
        );
        assert_eq!(
            validate_thinking_for_mode("deep", false),
            Err("deep_requires_thinking".into())
        );
        assert!(validate_thinking_for_mode("deep", true).is_ok());
        assert!(validate_thinking_for_mode("direct", false).is_ok());
    }

    #[test]
    fn a_lease_key_names_the_scope_the_session_and_the_lane() {
        assert_eq!(lease_key("s", "sess", "main"), "pc:lease:s:sess:main");
    }

    #[test]
    fn a_queued_item_round_trips_through_its_dump() {
        let item = QueuedPrompt {
            id: "q1".into(),
            kind: KIND_STEER.into(),
            text: "focus".into(),
            attachments: Vec::new(),
        };
        let dumped = serde_json::to_value(item.to_map()).expect("dump");
        assert_eq!(QueuedPrompt::from_value(&dumped), Ok(item));
        let keys: Vec<String> = serde_json::from_value::<IndexMap<String, Value>>(dumped)
            .expect("map")
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, vec!["id", "kind", "text", "attachments"]);
    }
}
