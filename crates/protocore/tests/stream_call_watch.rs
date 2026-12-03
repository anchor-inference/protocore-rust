// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The call watch is on every stream with the default constants, so a delta
//! that no tool call owns goes through it as it is: nothing is allocated for
//! it, and a fragment of a call's arguments copies no id.

#[path = "integration/harness.rs"]
pub mod harness;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Arc;

use protocore::contracts::llm::{ProviderDelta, ProviderDeltaKind};
use protocore::ports::Ports;
use protocore::runtime::query::stream::StreamCallWatch;
use protocore::runtime::query_engine::{QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every call is the system allocator's; the count is the thread's own.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> usize {
    ALLOCATIONS.with(Cell::get)
}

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

fn text(content: &str) -> ProviderDelta {
    let mut delta = ProviderDelta::new(ProviderDeltaKind::Text);
    delta.content = Some(content.to_owned());
    delta
}

fn call_frame(kind: ProviderDeltaKind, id: &str) -> ProviderDelta {
    let mut delta = ProviderDelta::new(kind);
    delta.tool_call_id = Some(id.to_owned());
    delta.tool_name = Some("Note".to_owned());
    delta.tool_input_delta = Some("{}".to_owned());
    delta
}

#[test]
fn a_delta_no_call_owns_goes_through_without_an_allocation() {
    let mut watch = StreamCallWatch::new(&engine(), 24, None);
    let mut shown: VecDeque<ProviderDelta> = VecDeque::with_capacity(4);
    let deltas: Vec<ProviderDelta> = (0..1000).map(|_| text("word ")).collect();
    let before = allocations();
    for delta in deltas {
        watch.pass_into(delta, &mut shown);
        let out = shown.pop_front().expect("the delta goes on");
        std::hint::black_box(&out);
        std::mem::forget(out);
    }
    assert_eq!(allocations() - before, 0);
}

#[test]
fn a_fragment_of_a_call_within_the_room_copies_no_id() {
    let mut watch = StreamCallWatch::new(&engine(), 24, None);
    let mut shown: VecDeque<ProviderDelta> = VecDeque::with_capacity(4);
    watch.pass_into(
        call_frame(ProviderDeltaKind::ToolUseStart, "c0"),
        &mut shown,
    );
    shown.clear();
    let fragments: Vec<ProviderDelta> = (0..1000)
        .map(|_| call_frame(ProviderDeltaKind::ToolUseInput, "c0"))
        .collect();
    let before = allocations();
    for delta in fragments {
        watch.pass_into(delta, &mut shown);
        std::mem::forget(shown.pop_front().expect("the fragment goes on"));
    }
    assert_eq!(allocations() - before, 0);
}

#[test]
fn the_calls_past_the_room_are_held_and_released_whole_in_order() {
    let mut watch = StreamCallWatch::new(&engine(), 1, None);
    let mut shown: VecDeque<ProviderDelta> = VecDeque::new();
    for id in ["a", "b", "c"] {
        watch.pass_into(call_frame(ProviderDeltaKind::ToolUseStart, id), &mut shown);
        watch.pass_into(call_frame(ProviderDeltaKind::ToolUseInput, id), &mut shown);
    }
    // The room and one more are shown; the third call is held back.
    let shown_ids: Vec<_> = shown
        .iter()
        .filter_map(|d| d.tool_call_id.clone())
        .collect();
    assert_eq!(shown_ids, ["a", "a", "b", "b"]);
    shown.clear();
    watch.pass_into(call_frame(ProviderDeltaKind::ToolUseStop, "c"), &mut shown);
    let released: Vec<_> = shown
        .iter()
        .map(|d| (d.kind, d.tool_call_id.clone().unwrap()))
        .collect();
    assert_eq!(
        released,
        [
            (ProviderDeltaKind::ToolUseStart, "c".to_owned()),
            (ProviderDeltaKind::ToolUseInput, "c".to_owned()),
            (ProviderDeltaKind::ToolUseStop, "c".to_owned()),
        ]
    );
}

#[test]
fn the_room_of_a_message_has_no_upper_bound() {
    // The room and one more is not counted past what a count can be.
    let mut watch = StreamCallWatch::new(&engine(), i64::MAX, None);
    let mut shown: VecDeque<ProviderDelta> = VecDeque::new();
    watch.pass_into(call_frame(ProviderDeltaKind::ToolUseStart, "a"), &mut shown);
    assert_eq!(shown.len(), 1);
}

/// `cargo test --release --test stream_call_watch -- --ignored --nocapture`:
/// the deltas a second the watch passes, the shape the turn first had (a
/// `Vec` for each delta, an id copied for each fragment) against the shape it has.
#[test]
#[ignore = "a measurement, not a check"]
fn throughput_of_the_watch() {
    const N: usize = 2_000_000;
    let engine = engine();
    let mut report = Vec::new();
    for (label, make) in [
        ("text delta", text as fn(&str) -> ProviderDelta),
        ("argument fragment", |_| {
            call_frame(ProviderDeltaKind::ToolUseInput, "c0")
        }),
    ] {
        let mut watch = StreamCallWatch::new(&engine, 24, None);
        let mut shown: VecDeque<ProviderDelta> = VecDeque::new();
        watch.pass_into(
            call_frame(ProviderDeltaKind::ToolUseStart, "c0"),
            &mut shown,
        );
        shown.clear();
        let deltas: Vec<ProviderDelta> = (0..N).map(|_| make("word ")).collect();
        let began = std::time::Instant::now();
        for delta in deltas {
            let has_id = delta
                .tool_call_id
                .as_deref()
                .is_some_and(|id| !id.is_empty());
            if has_id {
                watch.pass_into(delta, &mut shown);
            } else {
                shown.push_back(delta);
            }
            std::hint::black_box(shown.pop_front());
        }
        let now = N as f64 / began.elapsed().as_secs_f64();

        let mut watch = StreamCallWatch::new(&engine, 24, None);
        let mut shown: VecDeque<ProviderDelta> = VecDeque::new();
        watch.pass(call_frame(ProviderDeltaKind::ToolUseStart, "c0"));
        let deltas: Vec<ProviderDelta> = (0..N).map(|_| make("word ")).collect();
        let began = std::time::Instant::now();
        for delta in deltas {
            // What the turn first did: a `Vec` for each delta, and the id copied.
            let _id = delta.tool_call_id.clone();
            shown.extend(watch.pass(delta));
            std::hint::black_box(shown.pop_front());
        }
        let before = N as f64 / began.elapsed().as_secs_f64();
        report.push(format!(
            "{label}: {before:.0} -> {now:.0} deltas/s ({:.2}x)",
            now / before
        ));
    }
    println!("{}", report.join("\n"));
}
