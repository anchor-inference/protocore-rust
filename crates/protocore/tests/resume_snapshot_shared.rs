// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A `state_snapshot` event whose history travels shared reaches every
//! event stream as the event a whole snapshot gives, byte for byte: a stream
//! that only has `emit` (the default `emit_snapshot`), and the in-memory
//! stream that keeps it as it came and dumps the history on the first read.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig, start};
use protocore::contracts::snapshot::python_compact_json;
use protocore::contracts::types::{Event, Message, MessageRole, Timestamp};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::{CallCx, DriveId, EventStream, NativeDrive, PortStream};
use protocore::ports::snapshot::SnapshotEvent;
use protocore::ports::{PortError, PortFuture, ready};
use protocore::runtime::query_engine::EngineSeams;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::tests_support::adapters::InMemoryEventStream;
use serde_json::{Value, json};

/// A host stream: `emit` only, the event recorded as it is handed over.
struct Recording(LevelLock<Vec<Event>>);

impl Default for Recording {
    fn default() -> Self {
        Self(LevelLock::new(Level::Cell, Vec::new()))
    }
}

impl EventStream for Recording {
    fn emit<'a>(&'a self, _cx: &CallCx, event: Event) -> PortFuture<'a, ()> {
        self.0.with(|events| events.push(event));
        ready(Ok(()))
    }
    fn subscribe(
        &self,
        _cx: &CallCx,
        _run_id: &str,
        _tenant_id: &str,
        _from: Option<&str>,
    ) -> Result<Box<dyn PortStream<Event>>, PortError> {
        unreachable!("not read in this test")
    }
    fn trim<'a>(&'a self, _cx: &CallCx, _r: &str, _t: &str, _m: i64) -> PortFuture<'a, ()> {
        ready(Ok(()))
    }
}

fn header(engine: &protocore::runtime::query_engine::QueryEngine, payload: Value) -> Event {
    Event {
        id: "evt-1".into(),
        run_id: engine.config().run_id.clone(),
        name: "state_snapshot".into(),
        payload: engine.snapshot_payload(payload),
        created_at: Timestamp::parse_str("2026-11-10T00:00:00Z").unwrap(),
    }
}

#[tokio::test]
async fn every_stream_gets_the_event_a_whole_snapshot_gives() {
    let rig = rig();
    rig.engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    let history: protocore::ports::history::HistorySnapshot = (0..60)
        .map(|i| {
            let mut m = Message::text_message(MessageRole::User, format!("m{i} ünïcode"));
            m.metadata.insert("k".into(), json!({"i": i}));
            m
        })
        .collect();
    rig.engine.set_history(history);
    let (drive, _pull) = NativeDrive::open();
    let cx = rig.engine.call_cx(drive, DriveId::next());

    let whole = header(
        &rig.engine,
        Value::Object(snapshot_with(&cx, &rig.engine).unwrap()),
    );
    let shared = rig
        .engine
        .seams()
        .snapshot
        .clone()
        .unwrap()
        .snapshot_shared(&cx, &rig.engine)
        .unwrap();
    assert!(shared.is_deferred());
    let deferred = || SnapshotEvent::new(header(&rig.engine, Value::Null), shared.clone());
    let expected = python_compact_json(&serde_json::to_value(&whole).unwrap());
    let text = |event: &Event| python_compact_json(&serde_json::to_value(event).unwrap());

    let host = Arc::new(Recording::default());
    host.emit_snapshot(&cx, deferred()).await.unwrap();
    assert_eq!(host.0.with(|events| text(&events[0])), expected);

    let memory = InMemoryEventStream::new();
    memory.emit_snapshot(&cx, deferred()).await.unwrap();
    let stored = memory.stream_for(&rig.engine.config().tenant_id, "r");
    assert_eq!(stored.len(), 1);
    assert_eq!(text(&stored[0]), expected);
    // A replay from the subscription reads the same event.
    let (backlog, _, _) = memory.open_subscription("r", &rig.engine.config().tenant_id, None);
    assert_eq!(text(&backlog[0]), expected);
}

#[tokio::test]
async fn the_turn_persists_snapshots_its_stream_reads_back_whole() {
    let rig = rig();
    rig.engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    rig.llm
        .queue_response("hi", protocore::contracts::types::StopReason::EndTurn, 0, 0);
    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let _ = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let snapshots: Vec<Event> = rig
        .events
        .stream_for(&rig.engine.config().tenant_id, "r")
        .into_iter()
        .filter(|e| e.name == "state_snapshot")
        .collect();
    assert_eq!(
        snapshots.len(),
        2,
        "the turn-start and the closing snapshot"
    );
    let first = snapshots[0].payload["snapshot"]["history"]
        .as_array()
        .unwrap();
    let last = snapshots[1].payload["snapshot"]["history"]
        .as_array()
        .unwrap();
    assert_eq!(
        first.len(),
        1,
        "the history as it stood when the first was taken"
    );
    assert_eq!(last.len(), 2);
}
