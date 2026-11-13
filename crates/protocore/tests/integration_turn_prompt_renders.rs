// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The bundled placeholder of the outbound pairing repair is rendered only
//! when a call has no result: a text turn builds no template environment,
//! and a turn over an orphaned call gets the template's text, as the pin's
//! eager render gives it. One test in its own binary, because the bundled
//! provider is process-wide.

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{collect, rig, start};
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, ToolResultBlock, ToolUseBlock,
};
use protocore::ports::history::HistorySnapshot;
use protocore::prompts::{bundled_prompt_provider, bundled_prompt_provider_built};
use protocore::tests_support::adapters::RecordedCall;

/// The placeholder results of a request: the content of every `is_error`
/// result the repair stood in for a missing one.
fn placeholders(call: &RecordedCall) -> Vec<String> {
    let RecordedCall::Native(request) = call else {
        panic!("a native request");
    };
    request
        .messages
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult(ToolResultBlock {
                content,
                is_error: true,
                ..
            }) => Some(content.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn only_a_turn_with_an_orphaned_call_renders_the_pairing_placeholder() {
    // A text turn: every call (there is none) has its result.
    let r = rig();
    r.llm.queue_response("hi", StopReason::EndTurn, 0, 0);
    let admitted = r
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&r.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(r.llm.call_count(), 1);
    assert!(placeholders(&r.llm.calls()[0]).is_empty());
    assert!(
        !bundled_prompt_provider_built(),
        "a text turn built the template environment"
    );

    // A history whose call never got its result.
    let r = rig();
    let call = ContentBlock::ToolUse(ToolUseBlock {
        tool_call_id: "orphan".into(),
        name: "Read".into(),
        arguments_json: "{}".into(),
    });
    let mut history = HistorySnapshot::default();
    history.push(Message::text_message(MessageRole::User, "earlier"));
    history.push(Message::new(MessageRole::Assistant, vec![call]));
    r.engine.set_history(history);
    r.llm.queue_response("hi", StopReason::EndTurn, 0, 0);
    let admitted = r
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&r.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert!(bundled_prompt_provider_built());
    let expected = bundled_prompt_provider()
        .render("tool_result_pairing_repair", None)
        .unwrap();
    assert_eq!(expected, "[Tool result missing due to internal error]");
    assert_eq!(placeholders(&r.llm.calls()[0]), [expected]);
}
