// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cost of one native text turn of a fresh engine with the real
//! snapshot seam (`EngineSnapshot`), against histories of 0, 1 000 and
//! 3 000 messages, without Python: the cold first snapshot of a fresh
//! engine is part of what is measured. Ignored by default; run it with
//! `cargo test --release -p protocore --test resume_turn_bench -- --ignored --nocapture`.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::time::Instant;

use harness::{collect, rig, start};
use protocore::contracts::llm::LLMStreamEvent;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query_engine::EngineSeams;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot};
use serde_json::json;

fn history(n: usize) -> HistorySnapshot {
    (0..n)
        .map(|i| {
            let role = if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
            let mut m = Message::text_message(role, format!("m{i} {}", "x".repeat(400)));
            m.metadata.insert("k".into(), json!(i));
            m.metadata.insert("nested".into(), json!({"a": [1, 2, 3]}));
            m
        })
        .collect()
}

fn text_stream(deltas: usize) -> Vec<LLMStreamEvent> {
    let ev = |name: &str, payload: serde_json::Value| LLMStreamEvent {
        name: name.into(),
        payload: payload.as_object().cloned().unwrap_or_default(),
    };
    let mut out = vec![
        ev("message_start", json!({})),
        ev("content_block_start", json!({"kind": "text"})),
    ];
    out.extend((0..deltas).map(|_| {
        ev(
            "content_block_delta",
            json!({"text": "tok ", "kind": "text"}),
        )
    }));
    out.push(ev("content_block_stop", json!({})));
    out.push(ev("message_stop", json!({"stop_reason": "end_turn"})));
    out
}

fn median(mut samples: Vec<f64>) -> (f64, f64) {
    samples.sort_by(f64::total_cmp);
    (
        samples[samples.len() / 2],
        samples[(samples.len() * 95 / 100).min(samples.len() - 1)],
    )
}

#[tokio::test]
#[ignore]
async fn fresh_engine_text_turn_with_the_real_snapshot() {
    for n in [0usize, 1000, 3000] {
        let mut turn = Vec::new();
        let mut cold = Vec::new();
        for i in 0..22 {
            let rig = rig();
            rig.engine.set_seams(EngineSeams {
                snapshot: Some(EngineSnapshot::shared()),
                ..EngineSeams::default()
            });
            rig.engine.set_history(history(n));
            let mut config = (*rig.engine.config()).clone();
            let mut update = serde_json::Map::new();
            update.insert("model_context_window".into(), json!(4_000_000));
            config.rc = Arc::new(LoopConstants::default().with_update(update).unwrap());
            rig.engine.set_config(config);
            if i % 2 == 1 {
                // The cold snapshot alone, on a fresh engine of the same shape.
                let t = Instant::now();
                std::hint::black_box(snapshot(&rig.engine).unwrap());
                cold.push(t.elapsed().as_secs_f64() * 1e3);
                continue;
            }
            rig.llm.queue_scripted_stream(text_stream(200));
            let t = Instant::now();
            let admitted = rig
                .engine
                .admit(Some(Message::text_message(MessageRole::User, "hello")))
                .unwrap();
            let (mut pull, task) = start(&rig.engine, admitted);
            let events = collect(&mut pull).await;
            task.await.unwrap().unwrap();
            turn.push(t.elapsed().as_secs_f64() * 1e3);
            assert_eq!(events.last().unwrap().kind.as_str(), "message_stop");
        }
        turn.remove(0);
        cold.remove(0);
        let (t50, t95) = median(turn);
        let (c50, c95) = median(cold);
        println!(
            "resume_turn_bench history={n} turn_median_ms={t50:.3} turn_p95_ms={t95:.3} \
             cold_snapshot_median_ms={c50:.3} cold_snapshot_p95_ms={c95:.3}"
        );
    }
}

#[test]
#[ignore]
fn cold_snapshot_parts() {
    use protocore::contracts::types::ContractModel;
    let h = history(3000);
    let time = |name: &str, f: &mut dyn FnMut()| {
        f();
        let mut s = Vec::new();
        for _ in 0..31 {
            let t = Instant::now();
            f();
            s.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let (m, p) = median(s);
        println!("resume_snapshot_part {name} median_ms={m:.3} p95_ms={p:.3}");
    };
    time("to_json x3000", &mut || {
        std::hint::black_box(h.iter().map(|m| m.to_json()).collect::<Vec<_>>());
    });
    let dumped: Vec<serde_json::Value> = h.iter().map(|m| m.to_json()).collect();
    time("clone x3000", &mut || {
        std::hint::black_box(dumped.clone());
    });
    time("drop x3000", &mut || {
        let c = dumped.clone();
        drop(std::hint::black_box(c));
    });
    let rig = rig();
    rig.engine.set_history(h.clone());
    time("snapshot uncached", &mut || {
        std::hint::black_box(snapshot(&rig.engine).unwrap());
    });
}
