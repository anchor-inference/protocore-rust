// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The one corrective turn before a terminal result closes the run
//! (`_finalise_or_verify_first`, `_maybe_inject_pre_terminal_self_verify`).

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use harness::rig;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::turn_policy::{TurnFlags, TurnFlagsCell};
use protocore::contracts::types::{
    SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY,
};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::{HostValue, PortError};
use protocore::runtime::query::terminal::{
    SelfVerifyState, SelfVerifyTrigger, finalise_or_verify_first,
};
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use serde_json::json;

fn configure(engine: &QueryEngine, enabled: bool, call: Option<SelfVerifyTrigger>) {
    let mut config = (*engine.config()).clone();
    config.rc = Arc::new(LoopConstants {
        pre_terminal_self_verify_enabled: enabled,
        ..LoopConstants::default()
    });
    config.pre_terminal_self_verify_trigger = Some(HostValue::new("trigger"));
    config.pre_terminal_self_verify_call = call;
    engine.set_config(config);
}

async fn finalise(engine: &QueryEngine) -> (Result<bool, TurnError>, bool) {
    let (drive, _pull) = NativeDrive::open();
    let mut cx = engine.call_cx(drive, DriveId::next());
    let flags = TurnFlagsCell::new(TurnFlags::default());
    let verified = finalise_or_verify_first(engine, &mut cx, &flags).await;
    (verified, flags.snapshot().terminal_tool_completed)
}

#[tokio::test]
async fn a_corrective_turn_goes_in_once_and_is_persisted() {
    let rig = rig();
    configure(
        &rig.engine,
        true,
        Some(Arc::new(|_| Ok(Some("Check the cited file.".to_string())))),
    );
    let before = rig.snapshots.taken.load(Ordering::SeqCst);
    let (verified, completed) = finalise(&rig.engine).await;
    assert!(verified.unwrap());
    assert!(!completed);
    let last = rig.engine.history().last().cloned().unwrap();
    assert_eq!(last.text(), "Check the cited file.");
    assert_eq!(
        last.metadata[SYNTHETIC_RECOVERY_METADATA_KEY],
        json!(SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY)
    );
    assert!(rig.snapshots.taken.load(Ordering::SeqCst) > before);
    let state = rig
        .engine
        .slots()
        .with_unwitnessed(|s: &mut SelfVerifyState| s.clone());
    assert_eq!(
        state,
        SelfVerifyState {
            used: true,
            extra_turns_used: 1,
            ..SelfVerifyState::default()
        }
    );
    // Latched: the next terminal result closes the run.
    let (verified, completed) = finalise(&rig.engine).await;
    assert!(!verified.unwrap());
    assert!(completed);
}

#[tokio::test]
async fn a_failing_or_declining_trigger_finalises() {
    for call in [
        Arc::new(|_: &_| {
            Err(PortError::exception(
                ["builtins.ValueError", "builtins.Exception"],
                "boom",
            ))
        }) as SelfVerifyTrigger,
        Arc::new(|_: &_| Ok(None)),
        Arc::new(|_: &_| Ok(Some(String::new()))),
    ] {
        let rig = rig();
        configure(&rig.engine, true, Some(call));
        let (verified, completed) = finalise(&rig.engine).await;
        assert!(!verified.unwrap());
        assert!(completed);
        assert!(rig.engine.history().is_empty());
    }
}

#[tokio::test]
async fn a_cancellation_of_the_trigger_is_not_swallowed() {
    let rig = rig();
    configure(
        &rig.engine,
        true,
        Some(Arc::new(|_| Err(PortError::cancelled()))),
    );
    let (verified, completed) = finalise(&rig.engine).await;
    assert!(verified.is_err());
    assert!(!completed);
}

#[tokio::test]
async fn a_trigger_the_binding_made_no_call_of_is_unbuilt_not_silent() {
    let rig = rig();
    configure(&rig.engine, true, None);
    let (verified, _) = finalise(&rig.engine).await;
    assert!(matches!(verified, Err(TurnError::Unbuilt { .. })));
    // Switched off, the run finalises as the reference does.
    configure(&rig.engine, false, None);
    let (verified, completed) = finalise(&rig.engine).await;
    assert!(!verified.unwrap());
    assert!(completed);
}

/// A trigger whose part the wheel has not built is not a trigger that
/// failed: its `UnbuiltError` goes on instead of finalising the run.
#[tokio::test]
async fn a_trigger_part_not_built_is_not_swallowed() {
    let rig = rig();
    configure(
        &rig.engine,
        true,
        Some(Arc::new(|_| {
            Err(protocore::runtime::query_engine::unbuilt_port_error(
                "terminal",
                "a trigger part",
            ))
        })),
    );
    let (verified, completed) = finalise(&rig.engine).await;
    let unbuilt = match &verified {
        Err(TurnError::Unbuilt { .. }) => true,
        Err(TurnError::Port(error)) => error.is_unbuilt(),
        _ => false,
    };
    assert!(unbuilt, "{verified:?}");
    assert!(!completed);
}
