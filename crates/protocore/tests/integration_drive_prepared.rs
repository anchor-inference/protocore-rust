// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_query(engine)` (`query.py:2249`): a turn its caller prepared, driven
//! without admission, without the turn-start and turn-end snapshots and
//! without binding the drive; the per-turn state is put back at the call.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::atomic::Ordering;

use harness::{collect, kinds, rig};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::loop_state::LoopState;

#[tokio::test]
async fn a_prepared_turn_runs_without_snapshots_and_with_its_state_reset() {
    let rig = rig();
    rig.llm
        .queue_response("hi there", StopReason::EndTurn, 3, 4);
    // What a caller prepares: the message in the history, the state set.
    rig.engine.with_state_host(|s| {
        s.history.push(std::sync::Arc::new(Message::text_message(
            MessageRole::User,
            "hello",
        )));
        s.per_turn.post_tool_empty_nudge_count = 3;
        s.terminal_only_active = true;
    });
    let (drive, mut pull) = NativeDrive::open();
    let cx = rig.engine.call_cx(drive, DriveId::next());
    let fut = rig.engine.drive_prepared(cx);
    // Reset at the call, before the future is polled.
    rig.engine.with_state_host(|s| {
        assert_eq!(s.per_turn.post_tool_empty_nudge_count, 0);
        assert!(!s.terminal_only_active);
    });
    let task = tokio::spawn(fut);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(kinds(&events)[0], "state_changed");
    assert_eq!(kinds(&events).last(), Some(&"message_stop"));
    assert_eq!(rig.engine.state(), LoopState::Completed);
    assert_eq!(rig.engine.history().len(), 2);
    // No turn-start or turn-end snapshot, no admission (turn count kept).
    assert_eq!(rig.snapshots.taken.load(Ordering::SeqCst), 0);
    assert_eq!(rig.engine.turn_count(), 0);
    assert!(!rig.engine.drive_active());
}
