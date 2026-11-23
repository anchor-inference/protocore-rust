// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What `remask_surplus_tokens` leaves in the process-wide estimator: the
//! masked forms it builds only to weigh them are not remembered there, so
//! they never push out an entry of a message that stays in a history. One
//! test in its own binary, since the estimator is shared by the process.

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole, SESSION_SEED_MASKED_FORM_METADATA_KEY};
use protocore::runtime::context::compaction::estimate::estimate_message_tokens_uncached;
use protocore::runtime::context::compaction::{
    estimate_history_tokens, estimate_message_tokens, py_round, remask_surplus_tokens,
    shared_estimator,
};
use serde_json::json;

fn tagged(full: &str, masked: &str) -> Arc<Message> {
    let mut message = Message::text_message(MessageRole::Assistant, full);
    let mut form =
        serde_json::to_value(Message::text_message(MessageRole::Assistant, masked)).unwrap();
    let object = form.as_object_mut().unwrap();
    object.remove("metadata");
    object.remove("created_at");
    message.metadata.insert(
        SESSION_SEED_MASKED_FORM_METADATA_KEY.into(),
        json!({"drop": false, "message": form}),
    );
    Arc::new(message)
}

#[test]
fn the_surplus_weighs_masked_forms_without_remembering_them() {
    let rc = LoopConstants::default();
    let history: Vec<Arc<Message>> = (0..8)
        .map(|i| tagged(&format!("answer {i} ").repeat(400), &format!("answer {i}")))
        .collect();
    // The history's own messages are remembered first.
    estimate_history_tokens(&history, &rc);
    let remembered = shared_estimator().len();
    assert!(remembered >= history.len());

    let surplus = remask_surplus_tokens(&history, &rc).unwrap();
    assert_eq!(shared_estimator().len(), remembered);

    // The sum is the one the estimator gives for each pair.
    let expected: i64 = history
        .iter()
        .map(|m| {
            let masked = Message::text_message(
                MessageRole::Assistant,
                m.text().split(' ').take(2).collect::<Vec<_>>().join(" "),
            );
            estimate_message_tokens(m, &rc)
                - py_round(
                    estimate_message_tokens_uncached(&masked, &rc) as f64
                        * rc.token_estimate_calibration,
                )
        })
        .sum();
    assert_eq!(surplus, expected.max(0));
    assert!(surplus > 0);
}
