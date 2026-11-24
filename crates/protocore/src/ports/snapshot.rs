// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A run's snapshot whose history is held as the engine's shared history
//! and dumped only when somebody reads it.
//!
//! `engine.snapshot()` is a flat JSON mapping whose `history` is
//! `[m.model_dump(mode="json") for m in self.history]`: one JSON tree per
//! message, on every snapshot. A [`SharedSnapshot`] keeps every other field
//! as it is and the history as a [`HistorySnapshot`] (reference counts, no
//! copy) beside a [`HistoryDump`] that turns it into those trees when the
//! mapping is wanted ([`SharedSnapshot::materialize`]); until then the
//! payload's `history` key holds `null`, so the key keeps its place.
//!
//! A `state_snapshot` event travels the same way ([`SnapshotEvent`]): an
//! event stream that keeps events in memory may hold it as it is and dump
//! the history on the first read, and every other stream is handed the
//! materialized [`Event`] ([`super::drive::EventStream::emit_snapshot`]'s
//! default), byte for byte the event a fully built snapshot gives.

use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value};

use super::contract::{Event, Message};
use super::history::HistorySnapshot;
use crate::contracts::types::ContractModel;

/// The key of the snapshot's history (`query_engine.py:3209`).
pub const SNAPSHOT_HISTORY_KEY: &str = "history";

/// The key of a `state_snapshot` event's payload that carries the snapshot
/// (`query_engine.py:4311`).
pub const EVENT_SNAPSHOT_KEY: &str = "snapshot";

/// `[m.model_dump(mode="json") for m in history]`, possibly from a cache
/// of the dumps of messages seen before.
pub trait HistoryDump: Send + Sync {
    /// The dumps of `history`'s messages, in order.
    fn dump(&self, history: &HistorySnapshot) -> Vec<Value>;
}

/// A dump without a cache.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlainDump;

impl HistoryDump for PlainDump {
    fn dump(&self, history: &HistorySnapshot) -> Vec<Value> {
        history.iter().map(Message::to_json).collect()
    }
}

/// A snapshot payload, its history possibly not dumped yet.
#[derive(Clone)]
pub struct SharedSnapshot {
    payload: Map<String, Value>,
    history: Option<(HistorySnapshot, Arc<dyn HistoryDump>)>,
}

impl std::fmt::Debug for SharedSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedSnapshot")
            .field("keys", &self.payload.len())
            .field(
                "deferred_history",
                &self.history.as_ref().map(|(h, _)| h.len()),
            )
            .finish()
    }
}

impl SharedSnapshot {
    /// A payload built whole.
    pub fn ready(payload: Map<String, Value>) -> Self {
        Self {
            payload,
            history: None,
        }
    }

    /// A payload whose [`SNAPSHOT_HISTORY_KEY`] is a placeholder, and the
    /// history it stands for. The key is inserted (as `null`) when missing,
    /// so it is where the caller put it when it is not.
    pub fn deferred(
        mut payload: Map<String, Value>,
        history: HistorySnapshot,
        dump: Arc<dyn HistoryDump>,
    ) -> Self {
        payload.entry(SNAPSHOT_HISTORY_KEY).or_insert(Value::Null);
        Self {
            payload,
            history: Some((history, dump)),
        }
    }

    /// Whether the history still waits to be dumped.
    pub fn is_deferred(&self) -> bool {
        self.history.is_some()
    }

    /// The payload as it was given, and the history its
    /// [`SNAPSHOT_HISTORY_KEY`] stands for when that is not dumped yet: for
    /// a reader that makes the snapshot something other than JSON values
    /// and takes the messages as they are shared.
    pub fn parts(&self) -> (&Map<String, Value>, Option<&HistorySnapshot>) {
        (&self.payload, self.history.as_ref().map(|(h, _)| h))
    }

    /// The payload as `snapshot()` returns it.
    pub fn materialize(&self) -> Map<String, Value> {
        let mut payload = self.payload.clone();
        if let Some((history, dump)) = &self.history {
            payload.insert(
                SNAPSHOT_HISTORY_KEY.to_owned(),
                Value::Array(dump.dump(history)),
            );
        }
        payload
    }

    /// [`materialize`](Self::materialize), consuming the snapshot.
    pub fn into_map(self) -> Map<String, Value> {
        match self.history {
            None => self.payload,
            Some((history, dump)) => {
                let mut payload = self.payload;
                payload.insert(
                    SNAPSHOT_HISTORY_KEY.to_owned(),
                    Value::Array(dump.dump(&history)),
                );
                payload
            }
        }
    }
}

/// A `state_snapshot` event whose snapshot may not be dumped yet: `event`
/// has every field, its payload's [`EVENT_SNAPSHOT_KEY`] a placeholder for
/// `snapshot`. The materialized event is kept once built.
pub struct SnapshotEvent {
    event: Event,
    snapshot: SharedSnapshot,
    built: OnceLock<Event>,
}

impl std::fmt::Debug for SnapshotEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotEvent")
            .field("id", &self.event.id)
            .field("snapshot", &self.snapshot)
            .finish()
    }
}

impl SnapshotEvent {
    /// `event` with `snapshot` at [`EVENT_SNAPSHOT_KEY`] of its payload
    /// (inserted as a placeholder when missing).
    pub fn new(mut event: Event, snapshot: SharedSnapshot) -> Self {
        event
            .payload
            .entry(EVENT_SNAPSHOT_KEY)
            .or_insert(Value::Null);
        Self {
            event,
            snapshot,
            built: OnceLock::new(),
        }
    }

    /// The event's id, run id and payload fields other than the snapshot,
    /// readable without dumping anything.
    pub fn header(&self) -> &Event {
        &self.event
    }

    /// The event as `emit(Event(...))` would have carried it.
    pub fn materialize(&self) -> Event {
        self.built
            .get_or_init(|| {
                let mut event = self.event.clone();
                event.payload.insert(
                    EVENT_SNAPSHOT_KEY.to_owned(),
                    Value::Object(self.snapshot.materialize()),
                );
                event
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::MessageRole;
    use crate::contracts::types::Timestamp;

    fn history() -> HistorySnapshot {
        ["a", "b"]
            .into_iter()
            .map(|t| Message::text_message(MessageRole::User, t))
            .collect()
    }

    #[test]
    fn a_deferred_history_lands_where_the_placeholder_stood() {
        let mut payload = Map::new();
        payload.insert("schema_version".into(), Value::from(11));
        payload.insert(SNAPSHOT_HISTORY_KEY.into(), Value::Null);
        payload.insert("state".into(), Value::from("pending"));
        let h = history();
        let shared = SharedSnapshot::deferred(payload.clone(), h.clone(), Arc::new(PlainDump));
        let built = shared.materialize();
        let keys: Vec<&String> = built.keys().collect();
        assert_eq!(keys, ["schema_version", "history", "state"]);
        let mut whole = payload;
        whole.insert(
            SNAPSHOT_HISTORY_KEY.into(),
            Value::Array(h.iter().map(Message::to_json).collect()),
        );
        assert_eq!(built, whole);
        assert_eq!(shared.into_map(), whole);
    }

    #[test]
    fn the_event_materializes_once_and_as_a_whole_event_would() {
        let mut payload = Map::new();
        payload.insert("tenant_id".into(), Value::from("t"));
        let event = Event {
            id: "e".into(),
            run_id: "r".into(),
            name: "state_snapshot".into(),
            payload,
            created_at: Timestamp::now_utc(),
        };
        let snapshot = SharedSnapshot::deferred(Map::new(), history(), Arc::new(PlainDump));
        let deferred = SnapshotEvent::new(event.clone(), snapshot.clone());
        let mut whole = event;
        whole.payload.insert(
            EVENT_SNAPSHOT_KEY.into(),
            Value::Object(snapshot.materialize()),
        );
        assert_eq!(
            crate::json_utils::marker::to_string(&deferred.materialize()).unwrap(),
            crate::json_utils::marker::to_string(&whole).unwrap()
        );
        assert_eq!(deferred.header().id, "e");
    }
}
