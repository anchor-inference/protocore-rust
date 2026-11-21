// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A placement out of the live-control queues runs through the engine's
//! queue reader (`QueryEngine::read_queues_with`): what the reader puts into
//! a queue right before the placement - the host's own list of it, as the
//! binding reads it under the GIL - is what the placement takes, and a
//! reader that cannot run the placement leaves it to run without it.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness::rig;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::runtime::live_control::QueueEntry;
use protocore::runtime::query::resume::{inject_steer_into_history, restore_queued_items};
use protocore::runtime::query_engine::QueryEngine;
use serde_json::{Map, Value, json};

fn entry(id: &str, text: &str) -> QueueEntry {
    let Value::Object(map) = json!({"id": id, "kind": "steer", "text": text, "attachments": []})
    else {
        unreachable!()
    };
    QueueEntry::Dict(map)
}

fn ids(entries: &[QueueEntry]) -> Vec<String> {
    entries.iter().map(QueueEntry::item_id).collect()
}

fn engine() -> QueryEngine {
    let rig = rig();
    let mut config = (*rig.engine.config()).clone();
    config.rc = Arc::new(LoopConstants {
        steer_follow_up_enabled: true,
        ..LoopConstants::default()
    });
    rig.engine.set_config(config);
    rig.engine
}

/// A reader that puts `late` into the steer queue before it runs the
/// placement, as a host thread's append is put in from the host's list.
fn reading(engine: &QueryEngine, late: QueueEntry) -> Arc<AtomicUsize> {
    let reads = Arc::new(AtomicUsize::new(0));
    let state = engine.clone();
    let counted = reads.clone();
    let late = Arc::new(late);
    engine.read_queues_with(Arc::new(move |job| {
        counted.fetch_add(1, Ordering::SeqCst);
        state.with_state_host(|s| s.live_queues.steer.push((*late).clone()));
        job();
    }));
    reads
}

#[test]
fn the_placement_takes_what_the_reader_put_in_right_before_it() {
    let engine = engine();
    engine.with_state_host(|s| s.live_queues.steer = vec![entry("s0", "first")]);
    let reads = reading(&engine, entry("s1", "from a thread"));
    let event = inject_steer_into_history(&engine)
        .unwrap()
        .expect("a placement");
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    // One at a time: s0 placed, s1 - appended before the placement read the
    // queue - left queued, as on the reference.
    assert_eq!(event.payload["placed"], json!(["s0"]));
    assert_eq!(event.payload["remaining"], json!(1));
    assert_eq!(
        engine.with_state_host(|s| ids(&s.live_queues.steer)),
        ["s1"]
    );
}

#[test]
fn restoring_the_queues_takes_what_the_reader_put_in_right_before_it() {
    let engine = engine();
    engine.with_state_host(|s| s.live_queues.steer = vec![entry("s0", "first")]);
    let reads = reading(&engine, entry("s1", "from a thread"));
    let restored = restore_queued_items(&engine).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let restored: Vec<&Map<String, Value>> = restored
        .items
        .iter()
        .map(|item| item.as_object().unwrap())
        .collect();
    assert_eq!(
        restored
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["s0", "s1"]
    );
    assert!(engine.with_state_host(|s| s.live_queues.steer.is_empty()));
}

#[test]
fn a_reader_that_drops_the_placement_leaves_it_to_run_without_it() {
    let engine = engine();
    engine.with_state_host(|s| s.live_queues.steer = vec![entry("s0", "first")]);
    engine.read_queues_with(Arc::new(drop));
    let event = inject_steer_into_history(&engine)
        .unwrap()
        .expect("a placement");
    assert_eq!(event.payload["placed"], json!(["s0"]));
    assert!(engine.with_state_host(|s| s.live_queues.steer.is_empty()));
}
