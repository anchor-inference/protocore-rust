// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a turn's error becomes on its way through a policy. A policy that
//! drives an illegal state transition raises `InvalidStateTransitionError`
//! as the reference does, a close stays a close and a cancellation stays a
//! cancellation: only a part not built yet reads as `UnbuiltError`.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use futures::future::BoxFuture;
use harness::{collect, rig, start};
use protocore::contracts::turn_policy::{TurnContext, TurnCoordinate};
use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::PortError;
use protocore::ports::drive::CallCx;
use protocore::runtime::loop_state::{InvalidStateTransition, LoopState};
use protocore::runtime::query_engine::{EngineSeams, TurnError};
use protocore::runtime::turn_policies::{
    EventSink, NativeTurnPolicy, PolicyResult, PolicyStop, TurnPolicyRegistry,
};

/// A policy at the turn's start that moves the run somewhere it cannot go.
struct IllegalMove;

impl NativeTurnPolicy for IllegalMove {
    fn name(&self) -> &str {
        "run_ceilings"
    }
    fn coordinates(&self) -> &[TurnCoordinate] {
        &[TurnCoordinate::TurnStart]
    }
    fn apply<'a>(
        &'a self,
        cx: &'a CallCx,
        turn: &'a TurnContext,
        _out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(async move {
            turn.engine.transition_to(cx, LoopState::Pending)?;
            Ok(())
        })
    }
}

#[tokio::test]
async fn an_illegal_transition_in_a_policy_raises_the_transition_error() {
    let r = rig();
    r.llm.queue_response(
        "never asked",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    let policy: Arc<dyn NativeTurnPolicy> = Arc::new(IllegalMove);
    r.engine.set_seams(EngineSeams {
        snapshot: Some(r.snapshots.clone()),
        core_policies: Some(Arc::new(TurnPolicyRegistry::new([policy]).unwrap())),
    });
    let admitted = r
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hi")))
        .unwrap();
    let (mut pull, task) = start(&r.engine, admitted);
    collect(&mut pull).await;
    match task.await.unwrap() {
        Err(TurnError::InvalidTransition(error)) => {
            assert_eq!(error.from_state, LoopState::Running);
            assert_eq!(error.to_state, LoopState::Pending);
        }
        other => panic!("expected InvalidStateTransitionError, got {other:?}"),
    }
}

fn invalid() -> TurnError {
    TurnError::InvalidTransition(InvalidStateTransition {
        from_state: LoopState::Completed,
        to_state: LoopState::Failed,
    })
}

#[test]
fn a_close_stops_a_policy_as_a_close() {
    assert!(matches!(
        PolicyStop::from(TurnError::Closed),
        PolicyStop::Closed
    ));
}

#[test]
fn a_cancellation_through_a_policy_is_still_a_cancellation() {
    let PolicyStop::Port(port) = PolicyStop::from(TurnError::Cancelled) else {
        panic!("a cancellation is not a close");
    };
    assert!(matches!(port, PortError::Cancelled(_)));
    assert!(matches!(TurnError::from(port), TurnError::Cancelled));
}

#[test]
fn an_invalid_transition_is_the_transition_error_and_not_unbuilt() {
    let port = PortError::from(invalid());
    assert!(port.is_instance("protocore.runtime.loop_state.InvalidStateTransitionError"));
    assert!(port.is_instance("builtins.ValueError"));
    assert!(!port.is_instance("protocore._rs.UnbuiltError"));
    let back = TurnError::from(PolicyStop::from(invalid()));
    assert!(matches!(back, TurnError::InvalidTransition(_)), "{back:?}");
}

#[test]
fn only_a_part_not_built_is_unbuilt() {
    let unbuilt = PortError::from(TurnError::unbuilt("policies", "something"));
    assert!(unbuilt.is_instance("protocore._rs.UnbuiltError"));
    assert!(matches!(
        TurnError::from(unbuilt),
        TurnError::Unbuilt {
            area: "policies",
            ..
        }
    ));
    for error in [
        TurnError::Internal("broken".into()),
        TurnError::Cancelled,
        TurnError::Closed,
        invalid(),
    ] {
        let port = PortError::from(error.clone());
        assert!(
            !port.is_instance("protocore._rs.UnbuiltError"),
            "{error:?} read as UnbuiltError"
        );
        assert_eq!(
            std::mem::discriminant(&TurnError::from(port)),
            std::mem::discriminant(&error)
        );
    }
}

#[test]
fn a_port_error_goes_on_as_itself() {
    let raised = PortError::exception(["builtins.KeyError", "builtins.Exception"], "k");
    let back = PortError::from(TurnError::Port(raised));
    assert!(back.is_instance("builtins.KeyError"));
}

/// A tool that asks the run to stop, and counts its calls.
struct Stopping {
    engine: std::sync::OnceLock<protocore::runtime::query_engine::QueryEngine>,
    calls: std::sync::atomic::AtomicUsize,
}

impl protocore::ports::tools::Tool for Stopping {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Stop".to_owned())
    }
    fn definition(
        &self,
        _: &CallCx,
    ) -> Result<protocore::contracts::types::ToolDefinition, PortError> {
        Ok(serde_json::from_value(serde_json::json!({
            "name": "Stop",
            "description": "stops the run",
            "parameters": {"type": "object", "properties": {}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: protocore::ports::contract::ToolContext,
        _: serde_json::Map<String, serde_json::Value>,
    ) -> protocore::ports::PortFuture<'a, protocore::contracts::types::ToolResult> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.engine.get().unwrap().stop();
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        protocore::ports::ready(Ok(protocore::contracts::types::ToolResult::new(
            call_id, "stopped",
        )))
    }
}

/// A stop asked for by the first of two serial calls ends the run at the
/// checkpoint before the second, once: the round does not go on to the
/// next message and tear the run down a second time.
#[tokio::test]
async fn a_stop_between_serial_calls_ends_the_run_once() {
    let r = rig();
    let tool = Arc::new(Stopping {
        engine: std::sync::OnceLock::new(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    tool.engine.set(r.engine.clone()).ok().unwrap();
    let (drive, _pull) = protocore::ports::drive::NativeDrive::open();
    let cx = r
        .engine
        .call_cx(drive, protocore::ports::drive::DriveId::next());
    cx.ports().tools.register(&cx, tool.clone()).unwrap();
    let empty = serde_json::Map::new();
    r.llm.queue_multi_tool_call_response(
        &[
            ("toolu_1".into(), "Stop".into(), empty.clone()),
            ("toolu_2".into(), "Stop".into(), empty),
        ],
        "",
    );
    r.llm.queue_response(
        "never asked",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    let admitted = r
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "go")))
        .unwrap();
    let (mut pull, task) = start(&r.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(tool.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(r.engine.state(), LoopState::Cancelled);
    let cancelled = events
        .iter()
        .filter(|e| {
            e.kind == protocore::runtime::events::types::EventType::StateChanged
                && e.payload.get("to") == Some(&serde_json::json!("cancelled"))
        })
        .count();
    assert_eq!(cancelled, 1);
}
