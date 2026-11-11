// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cancel checkpoint the turn offers a policy at `tool_calls_ready` and
//! `output_truncated`: a stop asked for while a truncated-call recovery
//! dispatches the calls that were not cut ends the run at the next
//! checkpoint, and no further call runs after the stop.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use harness::{collect, rig, start};
use protocore::contracts::llm::LLMStreamEvent;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, ToolDefinition, ToolResult,
};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::{PortError, PortFuture, ready};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::QueryEngine;
use serde_json::{Map, Value, json};

/// A tool that counts its calls and, when `stops`, asks the run to stop.
struct Counting {
    name: &'static str,
    stops: bool,
    engine: OnceLock<QueryEngine>,
    calls: AtomicUsize,
}

impl Counting {
    fn new(name: &'static str, stops: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            stops,
            engine: OnceLock::new(),
            calls: AtomicUsize::new(0),
        })
    }
}

impl protocore::ports::tools::Tool for Counting {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.name.to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": self.name,
            "description": format!("{} tool", self.name),
            "parameters": {"type": "object", "properties": {"v": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.stops {
            self.engine.get().unwrap().stop();
        }
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        ready(Ok(ToolResult::new(call_id, "done")))
    }
}

fn event(name: &str, payload: Value) -> LLMStreamEvent {
    let Value::Object(payload) = payload else {
        unreachable!("a json! object")
    };
    LLMStreamEvent {
        name: name.to_owned(),
        payload,
    }
}

/// One message: a `Write` cut short (`args_partial_truncated`, the
/// stop-finish signature) and then whole calls of `clean`, ending on a plain
/// stop - the pin's `_truncated_plus_clean_stub`.
fn truncated_plus_clean(clean: &[&str]) -> Vec<LLMStreamEvent> {
    let mut stream = vec![
        event("message_start", json!({})),
        event(
            "tool_use_start",
            json!({"tool_call_id": "toolu_trunc_write", "tool_name": "Write"}),
        ),
        event(
            "tool_use_input_delta",
            json!({"tool_call_id": "toolu_trunc_write", "partial_input_json": "{"}),
        ),
        event(
            "tool_use_stop",
            json!({"tool_call_id": "toolu_trunc_write", "final_input": {}, "args_partial_truncated": true}),
        ),
    ];
    for (i, name) in clean.iter().enumerate() {
        let id = format!("clean_{i}");
        stream.push(event(
            "tool_use_start",
            json!({"tool_call_id": id, "tool_name": name}),
        ));
        stream.push(event(
            "tool_use_input_delta",
            json!({"tool_call_id": id, "partial_input_json": "{\"v\": \"x\"}"}),
        ));
        stream.push(event(
            "tool_use_stop",
            json!({"tool_call_id": id, "final_input": {"v": "x"}}),
        ));
    }
    stream.push(event("message_stop", json!({"stop_reason": "end_turn"})));
    stream
}

/// The results in the history, by call id, with whether each is an error.
fn results(engine: &QueryEngine) -> Vec<(String, bool)> {
    engine
        .history()
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some((r.tool_call_id.clone(), r.is_error)),
            _ => None,
        })
        .collect()
}

/// `test_cancel_between_recovery_dispatches_does_not_dispatch_remainder`:
/// the first whole call of a recovery stops the run; the second is answered
/// with a synthetic error and never runs.
#[tokio::test]
async fn a_stop_between_recovery_dispatches_runs_no_further_call() {
    let r = rig();
    let stopper = Counting::new("StopOnInvoke", true);
    let side_effect = Counting::new("SideEffect", false);
    stopper.engine.set(r.engine.clone()).ok().unwrap();
    let (drive, _pull) = NativeDrive::open();
    let cx = r.engine.call_cx(drive, DriveId::next());
    cx.ports().tools.register(&cx, stopper.clone()).unwrap();
    cx.ports().tools.register(&cx, side_effect.clone()).unwrap();
    r.llm
        .queue_scripted_stream(truncated_plus_clean(&["StopOnInvoke", "SideEffect"]));
    r.llm.queue_response("ok", StopReason::EndTurn, 1, 1);
    let admitted = r
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "go")))
        .unwrap();
    let (mut pull, task) = start(&r.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();

    assert_eq!(stopper.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        side_effect.calls.load(Ordering::SeqCst),
        0,
        "a call ran after the stop"
    );
    assert_eq!(r.engine.state(), LoopState::Cancelled);
    assert_eq!(r.llm.call_count(), 1, "the recovery round never streams");
    let results = results(&r.engine);
    for id in ["toolu_trunc_write", "clean_0", "clean_1"] {
        assert!(
            results.iter().any(|(r, _)| r == id),
            "{id} unanswered: {results:?}"
        );
    }
    assert!(
        results.iter().any(|(id, error)| id == "clean_1" && *error),
        "the call the stop withheld is answered with an error: {results:?}"
    );
}
