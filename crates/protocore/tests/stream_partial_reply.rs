// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A request whose history ends on a reply a dropped stream cut short is
//! closed with a user note of that request only (the reference's
//! `tests/scenarios/test_partial_reply_resume.py`): the note carries the
//! `partial_reply_resume` marker, is counted among the volatile suffix
//! messages and never reaches the history; a history that ends anywhere else
//! is left as it is. The retry of a run whose stream dropped mid-reply is the
//! reference's scenario, run on the wheel by the gate.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::rig;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_PARTIAL_REPLY_RESUME, TextBlock,
};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::query::stream::close_on_partial_reply;
use serde_json::{Value, json};

fn text(role: MessageRole, body: &str) -> Message {
    Message::new(role, vec![ContentBlock::Text(TextBlock::new(body))])
}

fn cut(body: &str) -> Message {
    let mut message = text(MessageRole::Assistant, body);
    message.metadata.insert(
        PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY.into(),
        Value::Bool(true),
    );
    message
}

fn is_note(message: &Message) -> bool {
    message.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
        == Some(&json!(SYNTHETIC_RECOVERY_PARTIAL_REPLY_RESUME))
}

#[test]
fn only_a_cut_reply_is_closed() {
    let rig = rig();
    let (drive, _pull) = NativeDrive::open();
    let cx = rig.engine.call_cx(drive, DriveId::next());
    let close = |messages: Vec<Message>| {
        let messages: Vec<Arc<Message>> = messages.into_iter().map(Arc::new).collect();
        close_on_partial_reply(&rig.engine, &cx, messages).unwrap()
    };
    let user = text(MessageRole::User, "ask");
    let finished = text(MessageRole::Assistant, "done");
    assert_eq!(close(vec![]).1, 0);
    assert_eq!(close(vec![user.clone(), finished]).1, 0);
    assert_eq!(close(vec![cut("half"), user.clone()]).1, 0);
    let (closed, added) = close(vec![user, cut("half")]);
    assert_eq!(added, 1);
    assert_eq!(closed.len(), 3);
    let note = &closed[2];
    assert_eq!(note.role, MessageRole::User);
    assert!(is_note(note));
    assert!(note.text().contains("cut off"), "{}", note.text());
}
