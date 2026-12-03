// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A compaction pass over a history that starts with a seed's newest full
//! turn: what re-masking it frees is not counted as fixed, the turn gives
//! way before tier 1, tier 1's result carries what it freed, and a message
//! the masked turn leaves out moves the protected tail up for every tier.

#[path = "ctx/mod.rs"]
mod ctx;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, SESSION_HISTORY_SEED_METADATA_KEY,
    SESSION_SEED_MASKED_FORM_METADATA_KEY, ThinkingBlock, ToolResultBlock, ToolUseBlock,
};
use protocore::runtime::context::compaction::{
    self as cp, CompactionHistory, CompactionState, FloorOptions, estimate_message_tokens,
};
use protocore::runtime::context::manager::{ContextManager, PassError, PassRequest};
use protocore::tests_support::adapters::{InMemoryBlobStore, InMemoryLLMProvider};
use serde_json::{Value, json};

fn rc() -> Arc<LoopConstants> {
    let mut base = serde_json::to_value(LoopConstants::default()).unwrap();
    base["model_context_window"] = json!(16_384);
    Arc::new(serde_json::from_value(base).unwrap())
}

fn text(role: MessageRole, body: impl Into<String>) -> Message {
    Message::text_message(role, body)
}

fn dumped(message: &Message) -> Value {
    let mut value = serde_json::to_value(message).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("metadata");
    object.remove("created_at");
    value
}

/// A seeded message of the seed's newest full turn, tagged with its masked
/// form (`None`: left out when masked).
fn seeded(mut full: Message, masked: Option<&Message>) -> Message {
    let form = match masked {
        Some(m) => json!({"drop": false, "message": dumped(m)}),
        None => json!({"drop": true, "message": null}),
    };
    full.metadata
        .insert(SESSION_SEED_MASKED_FORM_METADATA_KEY.into(), form);
    full.metadata
        .insert(SESSION_HISTORY_SEED_METADATA_KEY.into(), Value::Bool(true));
    full
}

fn result(id: &str, body: &str) -> Message {
    Message::new(
        MessageRole::Tool,
        vec![ContentBlock::ToolResult(ToolResultBlock::new(id, body))],
    )
}

fn call(id: &str) -> Message {
    Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.into(),
            name: "Search".into(),
            arguments_json: "{}".into(),
        })],
    )
}

/// The seed's newest turn uncut, the new task, the run's current batch and
/// a message queued after it (so the kept turn starts after the batch).
fn history() -> CompactionHistory {
    let reasoning = Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::Thinking(ThinkingBlock {
            text: "thinking ".repeat(300),
        })],
    );
    let mut current = call("n1");
    current.reasoning_content = Some("current loop reasoning ".repeat(40));
    vec![
        seeded(
            text(MessageRole::User, "question 1"),
            Some(&text(MessageRole::User, "question 1")),
        ),
        seeded(reasoning, None),
        seeded(call("s1"), Some(&call("s1"))),
        seeded(
            result("s1", &"result line of the previous turn\n".repeat(1_500)),
            Some(&result("s1", "[masked]")),
        ),
        seeded(
            text(MessageRole::Assistant, "answer 1"),
            Some(&text(MessageRole::Assistant, "answer 1")),
        ),
        text(MessageRole::User, "the new task"),
        current,
        result("n1", &"bulky current output\n".repeat(600)),
        text(MessageRole::User, "a message queued during the batch"),
    ]
    .into_iter()
    .map(Arc::new)
    .collect()
}

fn manager(rc: Arc<LoopConstants>) -> ContextManager {
    ContextManager::new(
        rc,
        Arc::new(InMemoryBlobStore::new()),
        None,
        None,
        Default::default(),
    )
}

#[tokio::test]
async fn the_seeded_turn_gives_way_first_and_is_not_counted_as_fixed() {
    let rc = rc();
    let mgr = manager(rc.clone());
    let (cx, _drive) = ctx::harness::cx_with(
        Arc::new(InMemoryLLMProvider::new()),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut history = history();
    let protect = (history.len() - 3) as i64;
    let overhead = 8_000;
    let removable = cp::removable_indices(
        &history,
        &rc,
        &FloorOptions {
            keep_recent_turns: None,
            protect_tail_from_index: Some(protect),
            compact_seeded_history: false,
            ..FloorOptions::default()
        },
    );
    let kept: Vec<Arc<Message>> = history
        .iter()
        .enumerate()
        .filter(|(i, _)| !removable.contains(i))
        .map(|(_, m)| m.clone())
        .collect();
    let surplus =
        cp::remask_surplus_tokens(kept.iter().filter(|m| cp::is_seeded_full(m)), &rc).unwrap();
    assert!(surplus > 1_000, "{surplus}");
    let kept_tokens: i64 = kept.iter().map(|m| estimate_message_tokens(m, &rc)).sum();

    let mut state = CompactionState::default();
    let request = PassRequest {
        tenant_id: "t".into(),
        protect_tail_from_index: Some(protect),
        llm_tiers: false,
        overhead_tokens: overhead,
        reactive: false,
        measured_prompt_tokens: None,
    };
    let attempt = mgr
        .run_compaction(&cx, &mut history, &mut state, None, &request)
        .await
        .unwrap();
    assert_eq!(attempt.fixed_tokens, overhead + kept_tokens - surplus);
    let tier1 = attempt.tier1.as_ref().unwrap();
    // The seeded messages gave way oldest first, only as far as the pass
    // needed: the large previous result went to its masked form, the last
    // answer kept its tag, and the tier's result counts the re-mask.
    assert_eq!(tier1.messages_modified, 4, "{tier1:?}");
    assert!(tier1.tokens_freed >= 10_000, "{tier1:?}");
    assert_eq!(history.iter().filter(|m| cp::is_seeded_full(m)).count(), 1);
    assert!(history.iter().any(|m| matches!(
        m.content_blocks.first(),
        Some(ContentBlock::ToolResult(r)) if r.tool_call_id == "s1" && r.content == "[masked]"
    )));
    // The reasoning-only message went, and the current batch, protected
    // from index protect - 1 now, kept its reasoning.
    let current = history
        .iter()
        .find(|m| {
            m.content_blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse(u) if u.tool_call_id == "n1"))
        })
        .unwrap();
    assert!(current.reasoning_content.is_some());
}

#[tokio::test]
async fn a_form_that_does_not_validate_ends_the_pass_before_tier1() {
    let rc = rc();
    let mgr = manager(rc.clone());
    let (cx, _drive) = ctx::harness::cx_with(
        Arc::new(InMemoryLLMProvider::new()),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut bad = text(MessageRole::User, "x ".repeat(20_000));
    bad.metadata.insert(
        SESSION_SEED_MASKED_FORM_METADATA_KEY.into(),
        json!({"drop": false, "message": {"role": "nobody"}}),
    );
    let mut history: CompactionHistory =
        vec![Arc::new(bad), Arc::new(text(MessageRole::User, "task"))];
    let mut state = CompactionState::default();
    let ended = mgr
        .run_compaction(&cx, &mut history, &mut state, None, &PassRequest::new("t"))
        .await;
    match ended {
        Err(PassError::Port(error)) => {
            assert!(error.is_instance("builtins.ValueError"), "{error:?}");
            assert!(error.is_instance("pydantic_core._pydantic_core.ValidationError"));
        }
        other => panic!("expected the validation error, got {other:?}"),
    }
}
