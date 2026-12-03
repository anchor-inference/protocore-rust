// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A reasoning-only watch estimates a long stream a handful of times: never per
//! delta, never over a text that grows with every delta. The pin's test counts
//! the calls of `_estimate_tokens` through a monkeypatch of the module; the
//! native watch calls the estimator directly, so this one reads the cost
//! instead: reading the stream costs a small multiple of one estimate of the
//! text it read, where an estimate per delta costs the number of deltas times
//! half of it.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::time::Instant;

use protocore::contracts::llm::{ProviderDelta, ProviderDeltaKind};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::ports::Ports;
use protocore::runtime::query::stream::ReasoningOnlyWatch;
use protocore::runtime::query_engine::{QueryEngine, QueryEngineConfig};
use protocore::runtime::token_counting::estimate_tokens;
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};

fn engine() -> QueryEngine {
    let ports = Ports::new(
        Arc::new(InMemoryLLMProvider::new()),
        Arc::new(ToolRegistry::new(LexiconChoice::Off, None)),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    QueryEngine::new(QueryEngineConfig::new("r", "t", "s", "m"), ports).unwrap()
}

fn thinking(content: &str) -> ProviderDelta {
    let mut delta = ProviderDelta::new(ProviderDeltaKind::Thinking);
    delta.content = Some(content.to_owned());
    delta
}

#[test]
fn a_long_stream_is_estimated_a_handful_of_times() {
    let engine = engine();
    let mut watch = ReasoningOnlyWatch::new(&engine, 3072, 8192);
    let started = Instant::now();
    let mut deltas = 0usize;
    while !watch.stops_at(&thinking("word ")) {
        deltas += 1;
    }
    let read = started.elapsed();
    assert!(deltas > 2_000, "the stream was cut after {deltas} deltas");
    assert!(watch.reached && watch.cut);

    let text = "word ".repeat(deltas + 1);
    let started = Instant::now();
    std::hint::black_box(estimate_tokens(&text, &LoopConstants::default()));
    let one = started.elapsed();
    // A few dozen estimates over a text no longer than the whole one cost a few
    // dozen of the whole one's; one per delta would cost a thousand.
    assert!(
        read < one * 300,
        "reading {deltas} deltas took {read:?}, one estimate of what was read takes {one:?}"
    );
}
