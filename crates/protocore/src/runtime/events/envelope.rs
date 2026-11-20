// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `TurnEvent` — the per-turn streaming envelope.
//!
//! Translation of protocore/runtime/events/envelope.py @ 0e80b0c. A frozen
//! record: the discriminator (`EventType`) and a payload object, with an id
//! and a server timestamp filled in when they are not given. The durable
//! record it becomes on the event stream is `contracts.types.Event`
//! ([`TurnEvent::to_event`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::types::EventType;
use crate::contracts::types::{Event, Timestamp};

/// The envelope's schema version when none is given.
pub const DEFAULT_SCHEMA_VERSION: i64 = 1;

/// Milliseconds since the epoch, now, as the reference's `_utcnow_ms`.
pub fn utcnow_ms() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
    }
}

/// A fresh random id, as the reference's `str(uuid.uuid4())`.
pub fn new_event_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn default_schema_version() -> i64 {
    DEFAULT_SCHEMA_VERSION
}

/// Per-turn streaming envelope produced by the turn driver. Immutable once
/// yielded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TurnEvent {
    /// The event's id.
    #[serde(default = "new_event_id")]
    pub id: String,
    /// What kind of event it is.
    #[serde(rename = "type")]
    pub kind: EventType,
    /// The run it belongs to.
    pub run_id: String,
    /// Its payload.
    #[serde(default)]
    pub payload: Map<String, Value>,
    /// The version of the envelope's schema.
    #[serde(default = "default_schema_version")]
    pub schema_version: i64,
    /// When the server made it, in epoch milliseconds.
    #[serde(default = "utcnow_ms")]
    pub server_ts_ms: i64,
}

impl TurnEvent {
    /// An envelope with a fresh id, the default schema version and the
    /// current server time.
    pub fn new(kind: EventType, run_id: impl Into<String>, payload: Map<String, Value>) -> Self {
        Self {
            id: new_event_id(),
            kind,
            run_id: run_id.into(),
            payload,
            schema_version: DEFAULT_SCHEMA_VERSION,
            server_ts_ms: utcnow_ms(),
        }
    }

    /// The payload of the durable record: this payload with the schema
    /// version and the server time added under their names unless the
    /// payload already carries them (`dict.setdefault` in the reference).
    pub fn durable_payload(&self) -> Map<String, Value> {
        let mut payload = self.payload.clone();
        payload
            .entry("schema_version")
            .or_insert(Value::from(self.schema_version));
        payload
            .entry("server_ts_ms")
            .or_insert(Value::from(self.server_ts_ms));
        payload
    }

    /// The durable record's `name`: the discriminator's wire value.
    pub fn durable_name(&self) -> &'static str {
        self.kind.as_str()
    }

    /// The durable record published on the event stream: this id and run id,
    /// the type's value as the name, the durable payload, created now.
    pub fn to_event(&self) -> Event {
        Event {
            id: self.id.clone(),
            run_id: self.run_id.clone(),
            name: self.durable_name().to_string(),
            payload: self.durable_payload(),
            created_at: Timestamp::now_utc(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fill_what_is_not_given() {
        let event: TurnEvent =
            serde_json::from_value(serde_json::json!({"type": "message_start", "run_id": "r"}))
                .unwrap();
        assert_eq!(event.kind, EventType::MessageStart);
        assert_eq!(event.schema_version, 1);
        assert_eq!(event.id.len(), 36);
        assert!(event.server_ts_ms > 1_600_000_000_000);
        assert!(event.payload.is_empty());
        let other: TurnEvent =
            serde_json::from_value(serde_json::json!({"type": "message_start", "run_id": "r"}))
                .unwrap();
        assert_ne!(event.id, other.id);
    }

    #[test]
    fn the_durable_payload_keeps_what_the_payload_says() {
        let mut payload = Map::new();
        payload.insert("schema_version".into(), Value::from(9));
        payload.insert("text".into(), Value::from("hi"));
        let event = TurnEvent::new(EventType::ContentBlockDelta, "r", payload);
        let durable = event.durable_payload();
        assert_eq!(durable["schema_version"], Value::from(9));
        assert_eq!(durable["server_ts_ms"], Value::from(event.server_ts_ms));
        assert_eq!(
            durable.keys().collect::<Vec<_>>(),
            ["schema_version", "text", "server_ts_ms"]
        );
        assert_eq!(event.durable_name(), "content_block_delta");
        let durable = event.to_event();
        assert_eq!(
            (
                durable.id.as_str(),
                durable.run_id.as_str(),
                durable.name.as_str()
            ),
            (event.id.as_str(), "r", "content_block_delta")
        );
        assert_eq!(durable.payload, event.durable_payload());
        assert_eq!(
            serde_json::to_value(&event).unwrap()["type"],
            Value::from("content_block_delta")
        );
    }
}
