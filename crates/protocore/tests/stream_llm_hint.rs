// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `LLMRequest.close_finished_tool_calls_after`: a hint on how the stream
//! will be read, not what is asked. No digest of the request reads it, and a
//! count below zero is refused.

use protocore::contracts::llm::LLMRequest;
use protocore::contracts::observability::request_digest;
use protocore::contracts::types::{ContractModel, Message, MessageRole};
use protocore::runtime::request_budget::request_digests;

fn plain() -> LLMRequest {
    LLMRequest::new("m", vec![Message::text_message(MessageRole::User, "hi")])
}

#[test]
fn the_reading_hint_is_not_part_of_the_request() {
    let plain = plain();
    let mut hinted = plain.clone();
    hinted.close_finished_tool_calls_after = Some(4);
    assert_eq!(request_digest(&hinted), request_digest(&plain));
    assert_eq!(request_digests(&hinted), request_digests(&plain));
}

#[test]
fn a_negative_count_is_refused() {
    let mut request = plain();
    request.close_finished_tool_calls_after = Some(-1);
    let error = request.validate().expect_err("refused");
    assert_eq!(
        error,
        "close_finished_tool_calls_after: Input should be greater than or equal to 0"
    );
    request.close_finished_tool_calls_after = Some(0);
    assert!(request.validate().is_ok());
}

#[test]
fn the_hint_is_read_from_a_document() {
    let request: LLMRequest = serde_json::from_value(serde_json::json!({
        "model": "m", "messages": [], "close_finished_tool_calls_after": 2
    }))
    .expect("a request");
    assert_eq!(request.close_finished_tool_calls_after, Some(2));
}
