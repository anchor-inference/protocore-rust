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
