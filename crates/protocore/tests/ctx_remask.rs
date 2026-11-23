// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The seeded-turn re-mask (`remask_seeded_turns` and its helpers) and the
//! way tier 1 and its gate take it: a seed's newest turn, carried uncut and
//! tagged with the form the next seed carries it in, gives way first, oldest
//! first and only as far as the target needs, and a message the masked turn
//! leaves out moves the protected tail up with it.

#[path = "ctx/mod.rs"]
mod ctx;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, SESSION_SEED_MASKED_FORM_METADATA_KEY, ThinkingBlock,
    ToolResultBlock, ToolUseBlock,
};
use protocore::runtime::context::compaction::{
    self as cp, CompactionError, Tier1Options, estimate_message_tokens,
};
use protocore::tests_support::adapters::{InMemoryBlobStore, InMemoryLLMProvider};
use serde_json::{Value, json};

fn rc() -> LoopConstants {
    LoopConstants::default()
}

fn text(role: MessageRole, body: impl Into<String>) -> Message {
    Message::text_message(role, body)
}

/// `message` dumped as the seed dumps a masked form: JSON, without
/// metadata and timestamp.
fn dumped(message: &Message) -> Value {
    let mut value = serde_json::to_value(message).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("metadata");
    object.remove("created_at");
    value
}

/// `full` tagged with `masked` as its masked form (`None`: the masked turn
/// leaves it out).
fn tagged(mut full: Message, masked: Option<&Message>) -> Message {
    let form = match masked {
        Some(m) => json!({"drop": false, "message": dumped(m)}),
        None => json!({"drop": true, "message": null}),
    };
    full.metadata
        .insert(SESSION_SEED_MASKED_FORM_METADATA_KEY.into(), form);
    full
}

fn tool_result(id: &str, body: &str) -> Message {
    Message::new(
        MessageRole::Tool,
        vec![ContentBlock::ToolResult(ToolResultBlock::new(id, body))],
    )
}

fn tool_call(id: &str) -> Message {
    Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.into(),
            name: "Search".into(),
            arguments_json: "{}".into(),
        })],
    )
}

/// A seed's newest full turn: a question, a reasoning-only message (dropped
/// when masked), a call, a large result (masked to a line) and an answer.
fn seeded_turn() -> Vec<Message> {
    let reasoning = Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::Thinking(ThinkingBlock {
            text: "thinking ".repeat(400),
        })],
    );
    let result = tool_result("s1", &"result line\n".repeat(2_000));
    vec![
        tagged(
            text(MessageRole::User, "question 1"),
            Some(&text(MessageRole::User, "question 1")),
        ),
        tagged(reasoning, None),
        tagged(tool_call("s1"), Some(&tool_call("s1"))),
        tagged(result, Some(&tool_result("s1", "[masked: 2000 lines]"))),
        tagged(
            text(MessageRole::Assistant, "answer 1"),
            Some(&text(MessageRole::Assistant, "answer 1")),
        ),
    ]
}

fn shared(messages: Vec<Message>) -> Vec<Arc<Message>> {
    messages.into_iter().map(Arc::new).collect()
}

fn tokens(history: &[Arc<Message>], rc: &LoopConstants) -> i64 {
    history.iter().map(|m| estimate_message_tokens(m, rc)).sum()
}

#[test]
fn a_seeded_full_message_is_one_whose_tag_is_an_object() {
    let plain = text(MessageRole::User, "x");
    assert!(!cp::is_seeded_full(&plain));
    let full = tagged(text(MessageRole::User, "x"), Some(&plain));
    assert!(cp::is_seeded_full(&full));
    let mut not_an_object = text(MessageRole::User, "x");
    not_an_object
        .metadata
        .insert(SESSION_SEED_MASKED_FORM_METADATA_KEY.into(), json!("form"));
    assert!(!cp::is_seeded_full(&not_an_object));
    assert!(!cp::has_seeded_full(&shared(vec![plain, not_an_object])));
    assert!(cp::has_seeded_full(&shared(vec![full])));
}

#[test]
fn the_masked_form_keeps_the_timestamp_and_the_metadata_without_the_tag() {
    let mut full = tagged(
        text(MessageRole::User, "long ".repeat(100)),
        Some(&text(MessageRole::User, "short")),
    );
    full.metadata.insert("other".into(), json!(7));
    let masked = cp::masked_form(&full).unwrap().unwrap();
    assert_eq!(masked.text(), "short");
    assert_eq!(masked.created_at, full.created_at);
    assert_eq!(masked.metadata.get("other"), Some(&json!(7)));
    assert!(
        !masked
            .metadata
            .contains_key(SESSION_SEED_MASKED_FORM_METADATA_KEY)
    );

    let dropped = tagged(text(MessageRole::Assistant, "r"), None);
    assert!(cp::masked_form(&dropped).unwrap().is_none());

    // A form whose message is not an object leaves the message as it is,
    // without the tag; so does a tag that is not an object.
    let mut odd = text(MessageRole::User, "as is");
    odd.metadata.insert(
        SESSION_SEED_MASKED_FORM_METADATA_KEY.into(),
        json!({"drop": false, "message": "nope"}),
    );
    let kept = cp::masked_form(&odd).unwrap().unwrap();
    assert_eq!(kept.text(), "as is");
    assert!(kept.metadata.is_empty());
    odd.metadata
        .insert(SESSION_SEED_MASKED_FORM_METADATA_KEY.into(), json!(1));
    assert_eq!(cp::masked_form(&odd).unwrap().unwrap().text(), "as is");
}

#[test]
fn a_form_that_does_not_validate_is_an_error_after_the_older_messages() {
    let mut bad = text(MessageRole::User, "bad");
    bad.metadata.insert(
        SESSION_SEED_MASKED_FORM_METADATA_KEY.into(),
        json!({"drop": false, "message": {"role": "nobody"}}),
    );
    let first = tagged(
        text(MessageRole::User, "long ".repeat(200)),
        Some(&text(MessageRole::User, "short")),
    );
    let mut history = shared(vec![first, bad]);
    let error = cp::remask_seeded_turns(&mut history, &rc(), None).unwrap_err();
    assert_eq!(error.document["role"], json!("nobody"));
    assert_eq!(history[0].text(), "short");
    assert!(cp::is_seeded_full(&history[1]));
}

#[test]
fn the_remask_frees_the_full_minus_masked_size_and_drops_what_the_form_leaves_out() {
    let rc = rc();
    let mut history = shared(seeded_turn());
    history.push(Arc::new(text(MessageRole::User, "the new task")));
    let before = tokens(&history, &rc);
    let surplus = cp::remask_surplus_tokens(&history, &rc).unwrap();
    let result = cp::remask_seeded_turns(&mut history, &rc, None).unwrap();
    assert_eq!(result.tokens_freed, surplus);
    assert_eq!(result.messages_removed, 1);
    assert_eq!(result.messages_modified, 5);
    assert_eq!(result.tagged_left, 0);
    assert_eq!(history.len(), 5);
    assert_eq!(tokens(&history, &rc), before - surplus);
    assert!(!cp::has_seeded_full(&history));
    assert_eq!(cp::remask_surplus_tokens(&history, &rc).unwrap(), 0);
}

#[test]
fn the_remask_gives_back_only_what_is_needed_oldest_first() {
    let rc = rc();
    let mut history = shared(seeded_turn());
    // The reasoning-only message alone frees well over one token.
    let result = cp::remask_seeded_turns(&mut history, &rc, Some(1)).unwrap();
    assert!(result.tokens_freed >= 1);
    assert_eq!(result.messages_modified, 2);
    assert_eq!(result.messages_removed, 1);
    assert_eq!(result.tagged_left, 3);
    // The question went first (no saving), then the reasoning; the large
    // result keeps its detail.
    assert!(!cp::is_seeded_full(&history[0]));
    assert!(cp::is_seeded_full(&history[2]));
    assert_eq!(
        cp::remask_seeded_turns(&mut history, &rc, Some(0))
            .unwrap()
            .messages_modified,
        0
    );
}

#[test]
fn the_tier1_gate_opens_for_a_seeded_full_message_alone() {
    let rc = rc();
    let history = shared(vec![
        tagged(
            text(MessageRole::User, "q"),
            Some(&text(MessageRole::User, "q")),
        ),
        text(MessageRole::User, "task"),
    ]);
    assert!(cp::tier1_has_work(&history, &rc, i64::MAX, Some(0), None, false).unwrap());
    let plain = shared(vec![
        text(MessageRole::User, "q"),
        text(MessageRole::User, "task"),
    ]);
    assert!(!cp::tier1_has_work(&plain, &rc, i64::MAX, Some(0), None, false).unwrap());
}

#[tokio::test]
async fn tier1_remasks_first_and_counts_what_it_freed() {
    let rc = rc();
    let blobs = Arc::new(InMemoryBlobStore::new());
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(InMemoryLLMProvider::new()), blobs.clone());
    let mut history = shared(seeded_turn());
    history.push(Arc::new(text(MessageRole::User, "the new task")));
    let surplus = cp::remask_surplus_tokens(&history, &rc).unwrap();
    let result = cp::run_tier1_truncation(
        &cx,
        &mut history,
        blobs.as_ref(),
        "t",
        &rc,
        i64::MAX,
        &Tier1Options {
            keep_recent_turns: Some(1),
            ..Tier1Options::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(result.tokens_freed, surplus);
    // The re-mask's own rewrites are not tier 1's messages_modified.
    assert_eq!(result.messages_modified, 0);
    assert_eq!(history.len(), 5);
    assert!(!cp::has_seeded_full(&history));
}

#[tokio::test]
async fn a_removed_reasoning_only_message_does_not_shift_the_protected_batch() {
    let rc = rc();
    let blobs = Arc::new(InMemoryBlobStore::new());
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(InMemoryLLMProvider::new()), blobs.clone());
    let mut history = shared(seeded_turn());
    history.push(Arc::new(text(MessageRole::User, "task")));
    let mut call = tool_call("n1");
    call.reasoning_content = Some("current loop reasoning ".repeat(50));
    history.push(Arc::new(call));
    history.push(Arc::new(tool_result("n1", &"bulky\n".repeat(3_000))));
    let protect = (history.len() - 2) as i64;
    cp::run_tier1_truncation(
        &cx,
        &mut history,
        blobs.as_ref(),
        "t",
        &rc,
        500,
        &Tier1Options {
            keep_recent_turns: Some(0),
            protect_tail_from_index: Some(protect),
            mask_by_age: true,
            free_target_tokens: None,
        },
        None,
    )
    .await
    .unwrap();
    let call = history
        .iter()
        .find(|m| {
            m.content_blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse(u) if u.tool_call_id == "n1"))
        })
        .unwrap();
    assert!(call.reasoning_content.is_some());
    let result = history.last().unwrap();
    assert!(matches!(
        &result.content_blocks[0],
        ContentBlock::ToolResult(r) if r.content.starts_with("bulky")
    ));
}

#[tokio::test]
async fn a_form_that_does_not_validate_fails_tier1() {
    let rc = rc();
    let blobs = Arc::new(InMemoryBlobStore::new());
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(InMemoryLLMProvider::new()), blobs.clone());
    let mut bad = text(MessageRole::User, "bad");
    bad.metadata.insert(
        SESSION_SEED_MASKED_FORM_METADATA_KEY.into(),
        json!({"drop": false, "message": {"role": "user", "content_blocks": 3}}),
    );
    let mut history = shared(vec![bad, text(MessageRole::User, "task")]);
    let ended = cp::run_tier1_truncation(
        &cx,
        &mut history,
        blobs.as_ref(),
        "t",
        &rc,
        i64::MAX,
        &Tier1Options::default(),
        None,
    )
    .await;
    match ended {
        Err(CompactionError::Port(error)) => {
            assert!(error.is_instance("pydantic_core._pydantic_core.ValidationError"));
            assert!(cp::MaskedFormError::of(&error).is_some());
        }
        other => panic!("expected the validation error, got {other:?}"),
    }
}
