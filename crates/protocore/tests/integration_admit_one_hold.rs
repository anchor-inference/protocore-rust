// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A run admitted with a tool message appends it and counts the turn in one
//! hold of the state.
//!
//! The reference appends the caller's message, folds a tool result into the
//! run's precondition progress and counts the turn without an `await`
//! between them: nothing sees the message in the history at the old count.
//! The native admission folds first (the fold takes the engine's slots and
//! reads the history, locks of the state's level) and then appends, counts
//! and resets the turn's state under one hold. A thread that reads the state
//! all the while - as work a turn left on a worker does - never finds the
//! history one message ahead of the count.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use harness::rig;
use protocore::contracts::types::{ContentBlock, Message, MessageRole, ToolResultBlock};

#[test]
fn a_reader_never_sees_the_tool_message_before_its_turn_is_counted() {
    let engine = rig().engine;
    let (len0, count0) = engine.with_state_host(|s| (s.history.len() as i64, s.turn_count));
    let stop = Arc::new(AtomicBool::new(false));
    let seen_ahead = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let reader = {
        let engine = engine.clone();
        let (stop, seen_ahead, reads) = (stop.clone(), seen_ahead.clone(), reads.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let (len, count) =
                    engine.with_state_host(|s| (s.history.len() as i64, s.turn_count));
                if len - len0 != count - count0 {
                    seen_ahead.fetch_add(1, Ordering::Relaxed);
                }
                reads.fetch_add(1, Ordering::Relaxed);
            }
        })
    };
    for round in 0..3000 {
        let id = format!("c{round}");
        let message = Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new(id, "ok"))],
        );
        drop(engine.admit(Some(message)).expect("admitted"));
    }
    stop.store(true, Ordering::Release);
    reader.join().expect("the reader");
    let (len, count) = engine.with_state_host(|s| (s.history.len() as i64, s.turn_count));
    assert_eq!((len - len0, count - count0), (3000, 3000));
    assert!(reads.load(Ordering::Relaxed) > 0);
    assert_eq!(
        seen_ahead.load(Ordering::Relaxed),
        0,
        "the history was read one message ahead of the turn count"
    );
}
