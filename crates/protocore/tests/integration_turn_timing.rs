// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cost of one native text turn against histories of 0, 1 000 and
//! 3 000 messages, without Python. Ignored by default; run it with
//! `cargo test --release -p protocore --test integration_turn_timing -- --ignored --nocapture`.

#[path = "integration/harness.rs"]
pub mod harness;

use std::time::Instant;

use harness::{collect, rig, start};
use std::sync::Arc;

use protocore::contracts::llm::LLMStreamEvent;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::history::HistorySnapshot;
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

/// The bench's `_text_stream`: `deltas` text deltas of `"tok "`.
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

#[tokio::test]
#[ignore]
async fn text_turn_timing() {
    for n in [0usize, 1000, 3000] {
        let mut samples = Vec::new();
        for _ in 0..21 {
            let rig = rig();
            rig.engine.set_history(history(n));
            let mut config = (*rig.engine.config()).clone();
            let mut update = serde_json::Map::new();
            update.insert("model_context_window".into(), json!(4_000_000));
            config.rc = Arc::new(LoopConstants::default().with_update(update).unwrap());
            rig.engine.set_config(config);
            rig.llm.queue_scripted_stream(text_stream(200));
            let t = Instant::now();
            let admitted = rig
                .engine
                .admit(Some(Message::text_message(MessageRole::User, "hello")))
                .unwrap();
            let (mut pull, task) = start(&rig.engine, admitted);
            let events = collect(&mut pull).await;
            task.await.unwrap().unwrap();
            samples.push(t.elapsed().as_secs_f64() * 1e3);
            assert_eq!(events.last().unwrap().kind.as_str(), "message_stop");
        }
        samples.remove(0);
        samples.sort_by(f64::total_cmp);
        println!(
            "native_text_turn history={n} median_ms={:.3} p95_ms={:.3}",
            samples[samples.len() / 2],
            samples[samples.len() * 95 / 100]
        );
    }
}

#[test]
#[ignore]
fn text_turn_parts_timing() {
    use protocore::runtime::query::HistoryEstimate;
    use protocore::runtime::query::request::shared_messages;
    let rig = rig();
    let h = history(3000);
    rig.engine.set_history(h.clone());
    let rc = rig.engine.rc();
    let time = |name: &str, f: &mut dyn FnMut()| {
        f();
        let t = Instant::now();
        for _ in 0..100 {
            f();
        }
        println!(
            "part {name} us={:.1}",
            t.elapsed().as_secs_f64() * 1e6 / 100.0
        );
    };
    time("shared_messages", &mut || {
        std::hint::black_box(shared_messages(&h));
    });
    let shared = shared_messages(&h);
    time("estimate", &mut || {
        std::hint::black_box(HistoryEstimate::of(&shared, &rc));
    });
    time("has_final_answer", &mut || {
        std::hint::black_box(rig.engine.has_final_answer());
    });
    time("latest_user", &mut || {
        std::hint::black_box(rig.engine.latest_user_message());
    });
    time("iter", &mut || {
        std::hint::black_box(h.iter().filter(|m| m.content_blocks.is_empty()).count());
    });
    time("needs_compaction", &mut || {
        std::hint::black_box(rig.engine.needs_compaction_estimate());
    });
}
