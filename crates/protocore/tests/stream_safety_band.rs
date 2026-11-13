// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The output budget of a native request (`query.py:4975-5002`): the global
//! cap, less the run's adaptive safety band, floored on the forced-final
//! turn by the synthesis reserve (never above the cap), then cut by a
//! context-overflow retry's cap.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness::{collect, rig, start};
use protocore::contracts::run_state::AdaptiveSafetyBandState;
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::PortError;
use protocore::ports::drive::CallCx;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use protocore::tests_support::adapters::llm::RecordedCall;
use serde_json::{Value, json};

/// The window is 49 152 tokens and the output ratio 0.25: the global cap.
const CAP: i64 = 12_288;

#[derive(Debug)]
enum Band {
    Current(i64),
    Raises(fn() -> PortError),
}

#[derive(Debug)]
struct TestBand {
    band: Band,
    asked: AtomicUsize,
}

impl AdaptiveSafetyBandState for TestBand {
    fn current(&self, _: &CallCx) -> Result<i64, PortError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        match &self.band {
            Band::Current(value) => Ok(*value),
            Band::Raises(error) => Err(error()),
        }
    }
}

fn engine(update: Value, band: Option<Band>) -> (QueryEngine, harness::Rig, Option<Arc<TestBand>>) {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    let Value::Object(mut update) = update else {
        unreachable!()
    };
    update.insert("soft_stop_enabled".into(), json!(false));
    config.rc = Arc::new(config.rc.with_update(update).unwrap());
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(base.snapshots.clone()),
        ..EngineSeams::default()
    });
    let band = band.map(|band| {
        Arc::new(TestBand {
            band,
            asked: AtomicUsize::new(0),
        })
    });
    if let Some(band) = &band {
        let band: Arc<dyn AdaptiveSafetyBandState> = band.clone();
        engine
            .run_state()
            .with(|data| data.adaptive_safety_band = Some(band));
    }
    (engine, base, band)
}

/// The `max_tokens` of the one request a plain answered turn makes.
async fn requested_max_tokens(engine: &QueryEngine, rig: &harness::Rig) -> Result<i64, String> {
    rig.llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "hi")))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().map_err(|e| e.to_string())?;
    let calls = rig.llm.calls();
    let Some(RecordedCall::Native(request)) = calls.first() else {
        panic!("no native request");
    };
    Ok(request.max_tokens)
}

#[tokio::test]
async fn without_a_band_the_request_asks_for_the_global_cap() {
    let (engine, rig, _) = engine(json!({}), None);
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(CAP));
}

#[tokio::test]
async fn the_band_comes_off_the_output_budget() {
    let (engine, rig, band) = engine(json!({}), Some(Band::Current(500)));
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(CAP - 500));
    assert_eq!(band.unwrap().asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_band_never_takes_the_budget_below_one_token() {
    let (engine, rig, _) = engine(json!({}), Some(Band::Current(CAP * 4)));
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(1));
}

#[tokio::test]
async fn a_negative_band_subtracts_nothing() {
    let (engine, rig, _) = engine(json!({}), Some(Band::Current(-42)));
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(CAP));
}

#[tokio::test]
async fn with_the_kill_switch_off_the_band_is_not_asked() {
    let (engine, rig, band) = engine(
        json!({"adaptive_safety_band_enabled": false}),
        Some(Band::Current(500)),
    );
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(CAP));
    assert_eq!(band.unwrap().asked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_band_that_raises_an_exception_counts_as_zero() {
    let (engine, rig, _) = engine(
        json!({}),
        Some(Band::Raises(|| {
            PortError::exception(["builtins.RuntimeError", "builtins.Exception"], "oh no")
        })),
    );
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(CAP));
}

#[tokio::test]
async fn a_cancellation_raised_by_the_band_is_not_swallowed() {
    let (engine, rig, _) = engine(json!({}), Some(Band::Raises(PortError::cancelled)));
    assert!(requested_max_tokens(&engine, &rig).await.is_err());
    assert_eq!(rig.llm.call_count(), 0);
}

#[tokio::test]
async fn on_the_forced_final_turn_the_reserve_reclaims_the_band_up_to_the_cap() {
    let (engine, rig, _) = engine(
        json!({
            "terminal_synthesis_output_reserve_tokens": 12_000,
            // The deadline backstop is reached from the run's first moment.
            "agent_max_seconds": 10.0,
            "agent_deadline_finalize_slack_seconds": 10.0,
        }),
        Some(Band::Current(5_000)),
    );
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(12_000));
}

#[tokio::test]
async fn the_reserve_never_raises_the_global_cap() {
    let (engine, rig, _) = engine(
        json!({
            "terminal_synthesis_output_reserve_tokens": 50_000,
            // The deadline backstop is reached from the run's first moment.
            "agent_max_seconds": 10.0,
            "agent_deadline_finalize_slack_seconds": 10.0,
        }),
        Some(Band::Current(5_000)),
    );
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(CAP));
}

#[tokio::test]
async fn off_the_final_turn_the_reserve_leaves_the_band_in_place() {
    let (engine, rig, _) = engine(
        json!({"terminal_synthesis_output_reserve_tokens": 12_000}),
        Some(Band::Current(5_000)),
    );
    assert_eq!(requested_max_tokens(&engine, &rig).await, Ok(CAP - 5_000));
}
