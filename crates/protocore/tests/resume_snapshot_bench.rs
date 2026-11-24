// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A repeated `engine.snapshot()` over a history of 1000 and 3000 messages
//! (the shapes of `export/gate/golden_cases/resume_snapshot.py`'s long
//! history: text, tool calls, tool results, thinking, metadata). Ignored by
//! default; run in release:
//!
//!     cargo test --release -p protocore --test resume_snapshot_bench -- --ignored --nocapture

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::time::Instant;

use protocore::contracts::types::{ContractModel, Message};
use protocore::ports::Ports;
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query_engine::SnapshotSource;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot};
use protocore::runtime::query_engine::{QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Value, json};

const CREATED: &str = "2026-01-02T03:04:05.123456Z";
const RUNS: usize = 51;

fn message(i: usize) -> Message {
    let text = |t: String| json!({"kind": "text", "text": t});
    let value = match i % 5 {
        0 => json!({"role": "user", "created_at": CREATED,
            "content_blocks": [text(format!("question {i}: ünïcode ✓ \"quoted\""))]}),
        1 => json!({"role": "assistant", "created_at": CREATED, "content_blocks": [
            text(format!("let me look {i}")),
            {"kind": "tool_use", "tool_call_id": format!("toolu_{i:04}"), "name": "Read",
             "arguments_json": json!({"path": format!("/w/f{i}.txt"), "limit": i}).to_string()}]}),
        2 => json!({"role": "user", "created_at": CREATED, "content_blocks": [
            {"kind": "tool_result", "tool_call_id": format!("toolu_{:04}", i - 1),
             "content": format!("line {i}\n").repeat(3), "is_error": i.is_multiple_of(2)}]}),
        3 => {
            json!({"role": "assistant", "created_at": CREATED, "reasoning_content": format!("r{i}"),
            "content_blocks": [{"kind": "thinking", "text": format!("hmm {i}")}, text(format!("answer {i}"))]})
        }
        _ => {
            json!({"role": "user", "created_at": CREATED, "metadata": {"k": i, "nested": {"a": [1, 2.5]}},
            "content_blocks": [text(format!("follow-up {i}"))]})
        }
    };
    Message::from_json(value).unwrap()
}

fn engine(n: usize) -> QueryEngine {
    let ports = Ports::new(
        Arc::new(InMemoryLLMProvider::new()),
        Arc::new(ToolRegistry::new(LexiconChoice::Off, None)),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let engine = QueryEngine::new(QueryEngineConfig::new("r", "t", "s", "m"), ports).unwrap();
    let mut history = HistorySnapshot::new();
    for i in 0..n {
        history.push(message(i));
    }
    engine.set_history(history);
    engine
}

fn median(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    (v[v.len() / 2], v[(v.len() * 95 / 100).min(v.len() - 1)])
}

#[test]
#[ignore = "a measurement; run in release with --ignored"]
fn repeated_snapshot_over_a_long_history() {
    for n in [1000, 3000] {
        let engine = engine(n);
        let source = EngineSnapshot::new();
        let _ = snapshot(&engine).unwrap();
        let _ = source.snapshot(&engine).unwrap();
        let mut uncached = Vec::new();
        let mut build = Vec::new();
        let mut text = Vec::new();
        for _ in 0..RUNS {
            let t = Instant::now();
            let _ = snapshot(&engine).unwrap();
            uncached.push(t.elapsed().as_secs_f64() * 1e3);
            // A turn's next snapshot: one message more.
            let mut h = engine.history();
            h.push(message(n));
            engine.set_history(h.clone());
            let t = Instant::now();
            let snap = match source.snapshot(&engine).unwrap() {
                Value::Object(m) => m,
                _ => unreachable!(),
            };
            build.push(t.elapsed().as_secs_f64() * 1e3);
            let mut back = HistorySnapshot::new();
            for i in 0..n {
                back.push(h.get_shared(i).unwrap().clone());
            }
            engine.set_history(back);
            let t = Instant::now();
            let s = protocore::json_utils::marker::to_string(&Value::Object(snap)).unwrap();
            text.push(t.elapsed().as_secs_f64() * 1e3);
            assert!(s.len() > n);
        }
        let (u50, u95) = median(uncached);
        let (b50, b95) = median(build);
        let (t50, t95) = median(text);
        println!(
            "SNAPSHOT_BENCH n={n} runs={RUNS} uncached_ms_median={u50:.3} p95={u95:.3} cached_plus_one_ms_median={b50:.3} p95={b95:.3} to_json_text_ms_median={t50:.3} p95={t95:.3}"
        );
    }
}

/// The messages of the measurement are the ones the generator's long
/// history holds.
#[test]
fn the_bench_history_is_valid() {
    for i in 0..10 {
        let m = message(i);
        assert_eq!(
            Message::from_json(m.to_json()).unwrap().to_json(),
            m.to_json()
        );
    }
}
