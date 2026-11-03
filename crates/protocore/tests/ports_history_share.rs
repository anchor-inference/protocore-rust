// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The history a port hands out is shared: a read is a few reference counts,
//! an append makes a new version without copying the messages, and a reader
//! keeps the version it read.
//!
//! `cargo test --release -p protocore --test ports_history_share -- --ignored --nocapture`
//! prints what a read and a run of appends cost over 1 000 and 4 000
//! messages, for this list and for the types the port had before.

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
        first.ptr_eq(&second),
        "two reads of one history share one list"
    );
    assert!(std::ptr::eq(&first[0], &second[0]), "and the same messages");

    // `h = engine.history; engine.history = h + [next]`: `h` is still the
    // old list, and the new one shares its messages.
    let replaced = first.pushed(Message::text_message(MessageRole::User, "next"));
    engine.write(replaced);
    assert_eq!(first.len(), 3);
    assert_eq!(engine.read().len(), 4);
    assert!(!first.ptr_eq(&engine.read()));
    assert!(std::ptr::eq(&first[2], &engine.read()[2]));
}

#[test]
fn an_append_through_the_port_shape_keeps_every_earlier_read() {
    let engine = Engine {
        history: LevelLock::new(Level::Engine, HistorySnapshot::new()),
    };
    let mut reads = Vec::new();
    for i in 0..200 {
        reads.push(engine.read());
        let mut history = engine.read();
        history.push(Message::text_message(MessageRole::User, format!("m{i}")));
        engine.write(history);
    }
    for (n, read) in reads.iter().enumerate() {
        assert_eq!(read.len(), n);
    }
    let last = engine.read();
    assert_eq!(last.len(), 200);
    for read in &reads {
        for (index, message) in read.iter().enumerate() {
            assert!(std::ptr::eq(message, &last[index]));
        }
    }
}

fn per_op(ops: u32, mut op: impl FnMut() -> usize) -> f64 {
    let start = Instant::now();
    let mut seen = 0usize;
    for _ in 0..ops {
        seen = seen.wrapping_add(std::hint::black_box(op()));
    }
    std::hint::black_box(seen);
    start.elapsed().as_secs_f64() * 1e9 / f64::from(ops)
}

/// Milliseconds for `n` appends, each a read, an append and a write of the
/// engine's list, as a turn appends through the port.
fn run_of_appends<T: Clone>(
    n: usize,
    empty: T,
    message: impl Fn(usize) -> Message,
    append: impl Fn(&T, Message) -> T,
) -> f64 {
    let engine = LevelLock::new(Level::Engine, empty);
    let start = Instant::now();
    for i in 0..n {
        let current = engine.with(|held| held.clone());
        let next = append(&current, message(i));
        engine.with(|held| *held = next);
    }
    std::hint::black_box(engine.with(|held| held.clone()));
    start.elapsed().as_secs_f64() * 1e3
}

#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn what_a_read_and_an_append_cost() {
    let template = conversation(1);
    let message = |i: usize| {
        let mut message = template[0].clone();
        message.metadata.insert("turn".into(), json!(i));
        message
    };
    for n in [1_000usize, 4_000] {
        let messages = conversation(n);
        // Reads: take the engine's list, then walk every message of it.
        let plain: Arc<[Message]> = messages.clone().into();
        let arcs: Arc<[Arc<Message>]> = messages.iter().cloned().map(Arc::new).collect();
        let persistent: HistorySnapshot = messages.clone().into();
        let owned = LevelLock::new(Level::Engine, messages);
        let plain_lock = LevelLock::new(Level::Engine, plain);
        let arcs_lock = LevelLock::new(Level::Engine, arcs);
        let persistent_lock = LevelLock::new(Level::Engine, persistent);
        let read_vec = per_op(50, || owned.with(|held| held.clone()).len());
        let read_plain = per_op(200_000, || plain_lock.with(|held| held.clone()).len());
        let read_arcs = per_op(200_000, || arcs_lock.with(|held| held.clone()).len());
        let read_persistent = per_op(200_000, || persistent_lock.with(|held| held.clone()).len());
        let walk = |count: usize| count;
        let walk_plain = per_op(2_000, || {
            walk(
                plain_lock
                    .with(|held| held.clone())
                    .iter()
                    .filter(|m| m.metadata.len() > 1)
                    .count(),
            )
        });
        let walk_persistent = per_op(2_000, || {
            walk(
                persistent_lock
                    .with(|held| held.clone())
                    .iter()
                    .filter(|m| m.metadata.len() > 1)
                    .count(),
            )
        });
        println!(
            "read, {n} messages: Vec copy {:.1} us | Arc<[Message]> {:.1} ns | Arc<[Arc<Message>]> {:.1} ns | \
             HistorySnapshot {:.1} ns; read and walk: Arc<[Message]> {:.1} us | HistorySnapshot {:.1} us",
            read_vec / 1e3,
            read_plain,
            read_arcs,
            read_persistent,
            walk_plain / 1e3,
            walk_persistent / 1e3
        );
        // Appends: a run that grows the history from nothing to `n`.
        let in_place = {
            let start = Instant::now();
            let mut list = Vec::new();
            for i in 0..n {
                list.push(message(i));
            }
            std::hint::black_box(&list);
            start.elapsed().as_secs_f64() * 1e3
        };
        let plain_run =
            run_of_appends(n, Arc::<[Message]>::from(Vec::new()), message, |list, m| {
                let mut copied = list.to_vec();
                copied.push(m);
                copied.into()
            });
        let arcs_run = run_of_appends(
            n,
            Arc::<[Arc<Message>]>::from(Vec::new()),
            message,
            |list, m| {
                let mut copied = list.to_vec();
                copied.push(Arc::new(m));
                copied.into()
            },
        );
        let persistent_run =
            run_of_appends(n, HistorySnapshot::new(), message, |list, m| list.pushed(m));
        println!(
            "run of {n} appends: Vec::push in place {in_place:.2} ms | Arc<[Message]> {plain_run:.1} ms | \
             Arc<[Arc<Message>]> {arcs_run:.1} ms | HistorySnapshot {persistent_run:.2} ms"
        );
    }
}
