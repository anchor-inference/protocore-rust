// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `QueryEngine::history_dropped` moves when a replacement of the history
//! leaves out a message it held, and only then: what a holder of objects for
//! the messages (the binding's `engine.history`) reads to let go of the
//! objects of messages gone, once, without a pass over the history while
//! the turn only appends.

#[path = "integration/harness.rs"]
pub mod harness;

use harness::rig;
use protocore::contracts::types::{Message, MessageRole};

fn text(t: &str) -> Message {
    Message::text_message(MessageRole::User, t)
}

#[test]
fn only_a_replacement_that_leaves_a_message_out_moves_it() {
    let engine = rig().engine;
    engine.set_history(engine.history().pushed(text("a")).pushed(text("b")));
    let start = engine.history_dropped();
    // Extended: every message is still there.
    engine.set_history(engine.history().pushed(text("c")));
    assert_eq!(engine.history_dropped(), start);
    // The same list again.
    engine.set_history(engine.history());
    assert_eq!(engine.history_dropped(), start);
    // Cut: a message gone.
    let kept: protocore::ports::history::HistorySnapshot =
        engine.history().iter_shared().skip(1).cloned().collect();
    engine.set_history(kept);
    let cut = engine.history_dropped();
    assert_ne!(cut, start);
    // One message replaced by another in its place.
    let mut swapped = protocore::ports::history::HistorySnapshot::new();
    swapped.push(text("x"));
    for message in engine.history().iter_shared().skip(1) {
        swapped.push(message.clone());
    }
    engine.set_history(swapped);
    assert_ne!(engine.history_dropped(), cut);
}

#[test]
fn two_engines_never_share_a_number() {
    let (one, two) = (rig().engine, rig().engine);
    one.set_history(one.history().pushed(text("a")));
    two.set_history(two.history().pushed(text("a")));
    one.set_history(Default::default());
    two.set_history(Default::default());
    assert_ne!(one.history_dropped(), two.history_dropped());
}
