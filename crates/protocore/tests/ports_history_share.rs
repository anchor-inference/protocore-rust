// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The history a port hands out is shared: a read is a reference count, a
//! write replaces the list, and a reader keeps the list it read.
//!
//! `cargo test --release -p protocore --test ports_history_share -- --ignored --nocapture`
//! prints what one read costs over 1 000 and 3 000 messages, shared and copied.

use std::sync::Arc;
use std::time::Instant;

use protocore::contracts::types::{Message, MessageRole};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::engine_view::HistorySnapshot;
use serde_json::{Value, json};

/// The engine's side of the port: the current list behind a lock, as the
/// engine keeps it.
struct Engine {
    history: LevelLock<HistorySnapshot>,
}

impl Engine {
    fn read(&self) -> HistorySnapshot {
        self.history.with(|history| history.clone())
    }

    fn write(&self, history: HistorySnapshot) {
        self.history.with(|held| *held = history);
    }
}

/// A conversation of `n` messages the size a long run has: a paragraph of
/// text and a few metadata keys each.
fn conversation(n: usize) -> Vec<Message> {
    (0..n)
        .map(|i| {
            let role = if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
            let mut message =
                Message::text_message(role, format!("message {i}: {}", "lorem ipsum ".repeat(40)));
            message.metadata.insert("turn".into(), json!(i));
            message
                .metadata
                .insert("origin".into(), Value::from("conversation"));
            message.metadata.insert(
                "tool_calls".into(),
                json!([{"id": format!("call-{i}"), "name": "read"}]),
            );
            message
        })
        .collect()
}

#[test]
fn a_read_shares_the_list_and_a_write_replaces_it() {
    let engine = Engine {
        history: LevelLock::new(Level::Engine, conversation(3).into()),
    };
    let first = engine.read();
    let second = engine.read();
    assert!(
        Arc::ptr_eq(&first, &second),
        "two reads of one history share one list"
    );
    assert!(std::ptr::eq(&first[0], &second[0]), "and the same messages");

    // `h = engine.history; engine.history = new`: `h` is still the old list.
    let mut replaced = first.to_vec();
    replaced.push(Message::text_message(MessageRole::User, "next"));
    engine.write(replaced.into());
    assert_eq!(first.len(), 3);
    assert_eq!(engine.read().len(), 4);
    assert!(!Arc::ptr_eq(&first, &engine.read()));
}

fn per_read(reads: u32, mut read: impl FnMut() -> usize) -> f64 {
    let start = Instant::now();
    let mut seen = 0usize;
    for _ in 0..reads {
        seen = seen.wrapping_add(std::hint::black_box(read()));
    }
    std::hint::black_box(seen);
    start.elapsed().as_secs_f64() * 1e9 / f64::from(reads)
}

#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn what_a_read_costs_shared_and_copied() {
    for n in [1_000usize, 3_000] {
        let messages = conversation(n);
        let shared: HistorySnapshot = messages.clone().into();
        let owned = LevelLock::new(Level::Engine, messages);
        let engine = Engine {
            history: LevelLock::new(Level::Engine, shared),
        };
        // Before: the port returned `Vec<Message>`, a copy of every message.
        let copied = per_read(50, || owned.with(|messages| messages.clone()).len());
        // Now: the port returns the engine's `Arc<[Message]>`.
        let arc = per_read(200_000, || engine.read().len());
        println!(
            "history read, {n} messages: copied {:.1} us, shared {:.1} ns ({:.0}x)",
            copied / 1e3,
            arc,
            copied / arc
        );
    }
}
