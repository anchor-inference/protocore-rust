// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The partial of a round the output cap cut mid-call goes into the
//! transcript with its calls (`_persist_partial_attempt_to_history`,
//! `query.py:3315-3366`), also when the recovery budget is already spent
//! and `OutputCapRecoveryPolicy` goes straight to `exhausted`. What the
//! callback cannot record leaves the turn loudly instead of being dropped.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig, start};
use protocore::contracts::llm::LLMStreamEvent;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY, ToolCall,
};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query::recovery::{partial_recorder, partial_recorder_with};
use protocore::runtime::query::stream::StreamAttemptResult;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, TurnError};
use serde_json::{Map, Value, json};

fn engine(rounds: i64) -> (QueryEngine, harness::Rig) {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    let Value::Object(update) = json!({
        "max_output_recovery_rounds": rounds,
        "soft_stop_enabled": false,
    }) else {
        unreachable!()
    };
    config.rc = Arc::new(config.rc.with_update(update).unwrap());
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(base.snapshots.clone()),
        ..EngineSeams::default()
    });
    (engine, base)
}

fn event(name: &str, payload: Value) -> LLMStreamEvent {
    let Value::Object(payload) = payload else {
        unreachable!()
    };
    LLMStreamEvent {
        name: name.to_owned(),
        payload,
    }
}

/// `_MidToolCallTruncatedLLM` of the reference's hardening tests: a Write
/// call whose arguments the output cap closed, then `finish_reason="length"`.
fn cut_mid_call(id: &str) -> Vec<LLMStreamEvent> {
    vec![
        event("message_start", json!({})),
        event(
            "tool_use_start",
            json!({"tool_call_id": id, "tool_name": "Write"}),
        ),
        event(
            "tool_use_input_delta",
            json!({
                "tool_call_id": id,
                "partial_input_json": "{\"path\": \"/workspace/big.md\", \"content\": \"incomplete tex",
            }),
        ),
        event(
            "tool_use_stop",
            json!({
                "tool_call_id": id,
                "final_input": {"path": "/workspace/big.md", "content": "incomplete tex"},
                "truncated_by_output_cap": true,
            }),
        ),
        event("message_stop", json!({"stop_reason": "max_tokens"})),
    ]
}

#[tokio::test]
async fn an_exhausted_cut_mid_call_keeps_its_partial_with_the_call() {
    let (engine, rig) = engine(0);
    for _ in 0..3 {
        rig.llm.queue_scripted_stream(cut_mid_call("toolu_trunc_0"));
    }
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "hi")))
        .unwrap();
    let (mut pull, task) = start(&engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();

    assert_eq!(engine.state(), LoopState::Failed);
    assert_eq!(rig.llm.call_count(), 1);
    let partials: Vec<Message> = engine
        .history()
        .iter()
        .filter(|m| {
            m.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY) == Some(&Value::Bool(true))
        })
        .cloned()
        .collect();
    assert_eq!(partials.len(), 1, "{:?}", engine.history());
    let uses: Vec<(String, String, String)> = partials[0]
        .content_blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolUse(u) => Some((
                u.tool_call_id.clone(),
                u.name.clone(),
                u.arguments_json.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        uses,
        vec![(
            "toolu_trunc_0".to_owned(),
            "Write".to_owned(),
            // `json.dumps(tc.arguments, ensure_ascii=False)`.
            "{\"path\": \"/workspace/big.md\", \"content\": \"incomplete tex\"}".to_owned(),
        )]
    );
    assert_eq!(partials[0].role, MessageRole::Assistant);
}

#[tokio::test]
async fn a_partial_keeps_the_narration_cut_of_its_stream() {
    let (engine, _rig) = engine(0);
    // The live stream collapsed "narr": the recorded partial carries the
    // same two blocks (`_split_answer_text_blocks`, `query.py:3512`).
    let result = StreamAttemptResult {
        text_buffer: "narration then answer".into(),
        narration_prefix_chars: 4,
        tool_calls: vec![ToolCall {
            id: "toolu_x".into(),
            name: "Write".into(),
            arguments: Map::new(),
            truncated_by_output_cap: true,
            args_partial_truncated: false,
        }],
        ..StreamAttemptResult::default()
    };
    let before = engine.history().len();
    let callback = partial_recorder(&engine, &result);
    callback().unwrap();
    assert_eq!(engine.history().len(), before + 1);
    let recorded = engine.history().iter().last().cloned().unwrap();
    let texts: Vec<(String, protocore::contracts::types::BlockVisibility)> = recorded
        .content_blocks
        .iter()
        .filter_map(|b| match b {
            protocore::contracts::types::ContentBlock::Text(t) => {
                Some((t.text.clone(), t.visibility))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        [
            (
                "narr".to_string(),
                protocore::contracts::types::BlockVisibility::Collapsed
            ),
            (
                "ation then answer".to_string(),
                protocore::contracts::types::BlockVisibility::Public
            ),
        ]
    );
    let before = engine.history().len();

    // Nothing refused: the consultation's own outcome goes on.
    let plain = StreamAttemptResult {
        text_buffer: "plain".into(),
        ..StreamAttemptResult::default()
    };
    let callback = partial_recorder(&engine, &plain);
    callback().unwrap();
    assert_eq!(engine.history().len(), before + 1);
}

fn refused(_: &QueryEngine, _: &StreamAttemptResult) -> Result<(), TurnError> {
    Err(TurnError::unbuilt("stream", "a refused partial"))
}

/// A refused write of the partial leaves the policy at the call, as the
/// reference's exception leaves `_persist_partial_attempt_to_history`'s
/// caller: the callback raises it, nothing of the policy after the call
/// runs when the policy raises it on, and read back it is the loop's own
/// error, which the turn then ends with.
#[test]
fn a_refused_write_of_the_partial_is_raised_at_the_call() {
    let (engine, _rig) = engine(0);
    let callback = partial_recorder_with(&engine, &StreamAttemptResult::default(), refused);
    let mut after_the_call = false;
    let mut policy = || -> Result<(), protocore::ports::PortError> {
        callback()?;
        after_the_call = true;
        Ok(())
    };
    let error = policy().expect_err("the refusal leaves the policy");
    assert!(!after_the_call);
    match TurnError::from(error) {
        TurnError::Unbuilt { area, what } => {
            assert_eq!(area, "stream");
            assert_eq!(what, "a refused partial");
        }
        other => panic!("not the refusal: {other}"),
    }
}
