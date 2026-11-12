// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cancel checkpoint the turn offers at `output_truncated`: a message
//! the output cap cut mid-`Write` after a complete call is recovered by
//! dispatching the complete call and landing the cut write's partial body
//! (the salvage). A stop the complete call asks for is honoured at the
//! checkpoint before the salvage write: the run ends cancelled and the write
//! - a side effect on the workspace - never runs. Without the stop the same
//! message lands the write, so the salvage is reachable from this script.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use harness::{collect, rig, start};
use protocore::contracts::llm::LLMStreamEvent;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{Message, MessageRole, StopReason, ToolDefinition, ToolResult};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::{PortError, PortFuture, ready};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, TurnError};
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
            "parameters": {"type": "object", "properties": {}, "required": []},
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

/// A complete call of `first`, then a `Write` the output cap closed, then
/// `finish_reason="length"`.
fn complete_then_cut_write(first: &str) -> Vec<LLMStreamEvent> {
    vec![
        event("message_start", json!({})),
        event(
            "tool_use_start",
            json!({"tool_call_id": "call_first", "tool_name": first}),
        ),
        event(
            "tool_use_input_delta",
            json!({"tool_call_id": "call_first", "partial_input_json": "{}"}),
        ),
        event(
            "tool_use_stop",
            json!({"tool_call_id": "call_first", "final_input": {}}),
        ),
        event(
            "tool_use_start",
            json!({"tool_call_id": "toolu_cut", "tool_name": "Write"}),
        ),
        event(
            "tool_use_input_delta",
            json!({
                "tool_call_id": "toolu_cut",
                "partial_input_json": "{\"path\": \"big.md\", \"content\": \"partial bo",
            }),
        ),
        event(
            "tool_use_stop",
            json!({
                "tool_call_id": "toolu_cut",
                "final_input": {"path": "big.md", "content": "partial bo"},
                "truncated_by_output_cap": true,
            }),
        ),
        event("message_stop", json!({"stop_reason": "max_tokens"})),
    ]
}

/// A run with the convergence driver on and `Write` declared a path writer,
/// so the cut write is salvageable; the first call `stops` the run or not.
async fn run(
    stops: bool,
) -> (
    QueryEngine,
    Arc<Counting>,
    Arc<Counting>,
    usize,
    Result<(), TurnError>,
) {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    config.tool_roles = ToolRoleMap::declare(
        [("Write".to_owned(), vec![ToolRole::WritesPath])],
        [(ToolArgumentSlot::Path, vec!["path".to_owned()])],
    );
    let Value::Object(update) = json!({
        "longfile_convergence_enabled": true,
        "max_output_recovery_rounds": 3,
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
    let first = Counting::new("StopOnInvoke", stops);
    let write = Counting::new("Write", false);
    first.engine.set(engine.clone()).ok().unwrap();
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    cx.ports().tools.register(&cx, first.clone()).unwrap();
    cx.ports().tools.register(&cx, write.clone()).unwrap();
    base.llm
        .queue_scripted_stream(complete_then_cut_write("StopOnInvoke"));
    base.llm.queue_response("ok", StopReason::EndTurn, 1, 1);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "write it")))
        .unwrap();
    let (mut pull, task) = start(&engine, admitted);
    collect(&mut pull).await;
    let ended = task.await.unwrap();
    let calls = base.llm.call_count();
    (engine, first, write, calls, ended)
}

#[tokio::test]
async fn without_a_stop_the_cut_write_is_salvaged() {
    let (_engine, first, write, _calls, ended) = run(false).await;
    assert_eq!(first.calls.load(Ordering::SeqCst), 1);
    // The synthetic write lands the partial body; while its dispatch is not
    // built the turn says so, naming the salvage - either way the run
    // reached the salvage write the stop below must keep it from.
    match ended {
        Ok(()) => assert_eq!(write.calls.load(Ordering::SeqCst), 1),
        Err(error) => assert!(
            error
                .to_string()
                .contains("_salvage_truncated_write_to_disk"),
            "{error}"
        ),
    }
}

#[tokio::test]
async fn a_stop_asked_by_a_sibling_call_is_honoured_before_the_salvage_write() {
    let (engine, first, write, calls, ended) = run(true).await;
    ended.unwrap();
    assert_eq!(first.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        write.calls.load(Ordering::SeqCst),
        0,
        "the salvage wrote after the stop"
    );
    assert_eq!(engine.state(), LoopState::Cancelled);
    assert_eq!(calls, 1, "the recovery round never streams");
}
