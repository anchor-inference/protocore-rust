// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A snapshot read back: the schema migration over any JSON document, and a
//! resume of a fresh engine from a real snapshot with fields the input
//! replaces. A snapshot comes from a store the process does not control
//! (another process, another build, a hand edit); a resume may refuse it by
//! name, never panic or overflow the stack.

#![no_main]

#[path = "../../crates/protocore/tests/integration/harness.rs"]
#[allow(dead_code, unused_imports)]
mod harness;

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use protocore::contracts::snapshot::migrate_snapshot;
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use serde_json::{Map, Value};

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
    })
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    snapshot_with(&cx, engine).expect("a snapshot")
}

/// The snapshot of an engine that ran one turn.
fn base() -> &'static Map<String, Value> {
    static BASE: OnceLock<Map<String, Value>> = OnceLock::new();
    BASE.get_or_init(|| {
        runtime().block_on(async {
            let source = harness::rig();
            source.llm.queue_response("done", StopReason::EndTurn, 1, 1);
            let admitted = source
                .engine
                .admit(Some(Message::text_message(MessageRole::User, "hello")))
                .expect("admitted");
            let (mut pull, task) = harness::start(&source.engine, admitted);
            harness::collect(&mut pull).await;
            task.await.expect("joined").expect("the turn");
            snapshot_of(&source.engine)
        })
    })
}

async fn resume(snapshot: &Map<String, Value>) {
    let fresh = harness::rig();
    let (drive, _pull) = NativeDrive::open();
    let cx = fresh.engine.call_cx(drive, DriveId::next());
    let _ = resume_from_snapshot(&fresh.engine, &cx, snapshot).await;
}

fuzz_target!(|data: &[u8]| {
    let Some((&control, body)) = data.split_first() else {
        return;
    };
    let Ok(mut input) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    // A snapshot a host hands in as objects is let in up to
    // `MAX_DATA_NESTING_DEPTH`, past the JSON reader's 128 levels; the high
    // bits nest the input to about there.
    if control & 0x80 != 0 {
        for _ in 0..usize::from((control & 0x70) >> 4) * 10 {
            let mut wrapper = Map::new();
            wrapper.insert("a".into(), input);
            input = Value::Object(wrapper);
        }
    }
    let base = base();
    runtime().block_on(async {
        // The document as a whole snapshot.
        if let Ok(Value::Object(migrated)) = migrate_snapshot(input.clone()) {
            resume(&migrated).await;
        }
        // A real snapshot with the input in one of its fields, or with the
        // input's fields laid over it.
        let mut patched = base.clone();
        match input {
            Value::Object(fields) if control & 1 == 0 => {
                for (key, value) in fields {
                    patched.insert(key, value);
                }
            }
            other => {
                let keys: Vec<String> = patched.keys().cloned().collect();
                let key = &keys[usize::from(control >> 1) % keys.len()];
                patched.insert(key.clone(), other);
            }
        }
        if let Ok(Value::Object(migrated)) = migrate_snapshot(Value::Object(patched)) {
            resume(&migrated).await;
        }
    });
});
