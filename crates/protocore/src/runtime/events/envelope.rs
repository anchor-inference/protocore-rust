// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `TurnEvent` — the per-turn streaming envelope.
//!
//! A frozen record carrying a discriminator ([`EventType`]) and a typed
//! payload map. The schema version moves when the wire format breaks.
//!
//! Distinct from [`crate::contracts::types::Event`], the durable row a host
//! persists: `TurnEvent` is the in-flight, in-loop primitive the executor
//! converts to an `Event` before emitting it.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::types::Event;
use crate::runtime::events::types::EventType;

/// Milliseconds since the epoch, the stamp a client sorts a stream by.
pub fn utcnow_ms() -> i64 {
    crate::contracts::types::utc_now().timestamp_millis()
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn default_schema_version() -> i64 {
    1
}

/// Per-turn streaming envelope produced by one turn of the loop.
///
/// The payload shape is discriminated by `type`. A caller treats an envelope
/// as immutable once yielded — the loop owns its lifetime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnEvent {
    #[serde(default = "new_id")]
    pub id: String,
    #[serde(rename = "type")]
    pub kind: EventType,
    pub run_id: String,
    #[serde(default)]
    pub payload: Map<String, Value>,
    #[serde(default = "default_schema_version")]
    pub schema_version: i64,
    #[serde(default = "utcnow_ms")]
    pub server_ts_ms: i64,
}

impl TurnEvent {
    /// Build an envelope with a fresh id and stamp.
    pub fn new(kind: EventType, run_id: impl Into<String>, payload: Map<String, Value>) -> Self {
        Self {
            id: new_id(),
            kind,
            run_id: run_id.into(),
            payload,
            schema_version: default_schema_version(),
            server_ts_ms: utcnow_ms(),
        }
    }

    /// Convert to the durable [`Event`] record.
    ///
    /// The payload is preserved verbatim; the envelope-level `id` and
    /// `run_id` flow to the durable record's own top-level fields. The
    /// discriminator and schema version are surfaced inside the payload so a
    /// consumer can route without inspecting the envelope.
    pub fn to_event(&self) -> Event {
        let mut durable_payload: Map<String, Value> = self.payload.clone();
        durable_payload
            .entry("schema_version".to_string())
            .or_insert_with(|| Value::from(self.schema_version));
        durable_payload
            .entry("server_ts_ms".to_string())
            .or_insert_with(|| Value::from(self.server_ts_ms));
        Event {
            id: self.id.clone(),
            run_id: self.run_id.clone(),
            name: self.kind.as_str().to_string(),
            payload: durable_payload.into_iter().collect::<HashMap<_, _>>(),
            created_at: crate::contracts::types::utc_now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_event_carries_the_discriminator_as_the_record_name() {
        let event = TurnEvent::new(EventType::CompactionStarted, "run-1", Map::new());
        let durable = event.to_event();
        assert_eq!(durable.name, "compaction_started");
        assert_eq!(durable.run_id, "run-1");
        assert_eq!(durable.id, event.id);
    }

    #[test]
    fn to_event_surfaces_version_and_stamp_without_overwriting_them() {
        let mut payload = Map::new();
        payload.insert("schema_version".into(), Value::from(9));
        let event = TurnEvent::new(EventType::Heartbeat, "run-2", payload);
        let durable = event.to_event();
        assert_eq!(durable.payload["schema_version"], Value::from(9));
        assert_eq!(
            durable.payload["server_ts_ms"],
            Value::from(event.server_ts_ms)
        );
    }
}
