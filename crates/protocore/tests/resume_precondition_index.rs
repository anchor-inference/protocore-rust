// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A restored `tool_precondition_index` is read where the run uses it, as a
//! tuple index: past the entries it is no entry, within `-len..-1` it counts
//! from the end, and before the start it is the reference's `IndexError`
//! at the next read of the current entry - the admission of a tool result the
//! caller brings (history appended, turn not counted) and the first request
//! of a turn (the drive fails, nothing is sent).

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{collect, rig, start};
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, ToolPrecondition, ToolResultBlock, ToolUseBlock,
};
use protocore::ports::PortError;
use protocore::runtime::query_engine::{AdmissionError, QueryEngine, TurnError};
use protocore::runtime::run_tool_preconditions::{self as preconditions, RunPreconditionState};

fn with_entries(engine: &QueryEngine, count: usize) {
    let mut config = (*engine.config()).clone();
    config.tool_preconditions = (0..count)
        .map(|i| ToolPrecondition {
            tool: format!("T{i}"),
            calls: 1,
        })
        .collect();
    engine.set_config(config);
}

fn at(engine: &QueryEngine, index: i64) {
    preconditions::set_state(
        engine,
        RunPreconditionState {
            index,
            ..RunPreconditionState::default()
        },
    );
}

fn index_error(error: &PortError) -> bool {
    error
        .raised()
        .classes()
        .iter()
        .any(|c| &**c == "builtins.IndexError")
        && error.raised().message() == "tuple index out of range"
}

#[test]
fn the_functions_read_the_index_as_a_tuple_index() {
    let engine = rig().engine;
    with_entries(&engine, 2);
    for (index, expected) in [
        (0, Some("T0")),
        (1, Some("T1")),
        (2, None),
        (i64::MAX, None),
    ] {
        at(&engine, index);
        assert_eq!(
            preconditions::outstanding_tool(&engine).unwrap().as_deref(),
            expected,
            "{index}"
        );
    }
    for (index, expected) in [(-1, "T1"), (-2, "T0")] {
        at(&engine, index);
        assert_eq!(
            preconditions::outstanding_tool(&engine).unwrap().as_deref(),
            Some(expected),
            "{index}"
        );
    }
    for index in [-3, -100, i64::MIN] {
        at(&engine, index);
        assert!(preconditions::outstanding_tool(&engine).is_err(), "{index}");
        assert!(preconditions::is_exhausted(&engine).is_err(), "{index}");
        assert!(preconditions::failure_message(&engine).is_err(), "{index}");
        assert!(
            preconditions::charge_attempt(&engine, None).is_err(),
            "{index}"
        );
        assert!(
            preconditions::observe_tool_result(&engine, "T0", "ok", false).is_err(),
            "{index}"
        );
        assert_eq!(
            preconditions::state(&engine).index,
            index,
            "nothing changed"
        );
    }
}

#[tokio::test]
async fn a_turn_with_an_index_before_the_start_fails_with_an_index_error_before_any_request() {
    for (count, index) in [(0, -1), (2, -3), (2, -100)] {
        let rig = rig();
        with_entries(&rig.engine, count);
        at(&rig.engine, index);
        rig.llm.queue_response("hi", StopReason::EndTurn, 1, 1);
        let admitted = rig
            .engine
            .admit(Some(Message::text_message(MessageRole::User, "go")))
            .unwrap();
        let (mut pull, task) = start(&rig.engine, admitted);
        let _ = collect(&mut pull).await;
        let error = task.await.unwrap().unwrap_err();
        let port = PortError::from(error);
        assert!(index_error(&port), "{count}/{index}: {port}");
        assert_eq!(
            rig.llm.call_count(),
            0,
            "{count}/{index}: a request was sent"
        );
    }
}

#[tokio::test]
async fn a_turn_within_the_entries_from_the_end_runs() {
    let rig = rig();
    with_entries(&rig.engine, 2);
    at(&rig.engine, -2);
    rig.llm.queue_response("hi", StopReason::EndTurn, 1, 1);
    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "go")))
        .unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let _ = collect(&mut pull).await;
    task.await.unwrap().unwrap();
}

#[test]
fn the_admission_of_a_tool_result_keeps_the_message_and_does_not_count_the_turn() {
    let engine = rig().engine;
    with_entries(&engine, 1);
    engine.with_state_host(|s| {
        s.history.push(std::sync::Arc::new(Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: "c1".into(),
                name: "T0".into(),
                arguments_json: "{}".into(),
            })],
        )))
    });
    at(&engine, -5);
    let before = engine.with_state_host(|s| s.turn_count);
    let result = Message::new(
        MessageRole::Tool,
        vec![ContentBlock::ToolResult(ToolResultBlock::new("c1", "ok"))],
    );
    let error = engine.admit(Some(result)).unwrap_err();
    assert_eq!(error, AdmissionError::PreconditionIndex);
    assert_eq!(error.to_string(), "tuple index out of range");
    assert_eq!(engine.history_len(), 2);
    assert_eq!(engine.with_state_host(|s| s.turn_count), before);
    let port = PortError::from(TurnError::Admission(error));
    assert!(index_error(&port), "{port}");
    // The same message with an index in range is folded and counted.
    at(&engine, 0);
    let again = Message::new(
        MessageRole::Tool,
        vec![ContentBlock::ToolResult(ToolResultBlock::new("c1", "ok"))],
    );
    let _admitted = engine.admit(Some(again)).unwrap();
    assert_eq!(preconditions::state(&engine).index, 1);
}
