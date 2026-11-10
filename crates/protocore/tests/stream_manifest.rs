// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_manifest_request` (`query.py:1822`) on the native turn: the manifest
//! of the request is built after the fit and before the provider is asked,
//! its reference is stamped on the engine whether or not the sink takes it,
//! the step settings name it, the snapshot carries it and a resume reads it
//! back or refuses it (`query_engine.py:262`, `:3507`, `:4634`).

#[path = "integration/harness.rs"]
pub mod harness;

use std::collections::BTreeMap;
use std::sync::Arc;

use protocore::exec::lock::{Level, LevelLock};

use harness::{collect, rig, start};
use protocore::contracts::llm::LLMRequest;
use protocore::contracts::observability::{RequestManifest, request_digest};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::policy::RequestManifestSink;
use protocore::ports::{PortError, PortFuture};
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::resume::{ResumeError, resume_from_snapshot};
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::query_engine::{EngineSeams, TurnError};
use protocore::tests_support::adapters::RecordedCall;
use serde_json::{Map, Value, json};

/// Keeps what it is handed, or raises like a store that is not answering.
struct Sink {
    kept: LevelLock<Vec<(RequestManifest, String)>>,
    raises: bool,
}

impl Default for Sink {
    fn default() -> Self {
        Self {
            kept: LevelLock::new(Level::Cell, Vec::new()),
            raises: false,
        }
    }
}

impl RequestManifestSink for Sink {
    fn record_request_manifest<'a>(
        &'a self,
        _cx: &CallCx,
        manifest: RequestManifest,
        manifest_id: &str,
        _bodies: BTreeMap<String, Vec<u8>>,
    ) -> PortFuture<'a, ()> {
        if self.raises {
            return protocore::ports::ready(Err(PortError::exception(
                ["builtins.RuntimeError"],
                "the store is not answering",
            )));
        }
        self.kept
            .with(|kept| kept.push((manifest, manifest_id.to_string())));
        protocore::ports::ready(Ok(()))
    }
}

fn engine_with(sink: Option<Arc<Sink>>, rc: Option<Value>) -> (QueryEngine, harness::Rig) {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    config.request_manifest_sink = sink.map(|s| s as Arc<dyn RequestManifestSink>);
    if let Some(Value::Object(update)) = rc {
        config.rc = Arc::new(config.rc.with_update(update).unwrap());
    }
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(base.snapshots.clone()),
        ..EngineSeams::default()
    });
    (engine, base)
}

async fn drive(engine: &QueryEngine, rig: &harness::Rig, text: &str) {
    rig.llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, text)))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
}

fn sent(rig: &harness::Rig) -> Vec<Arc<LLMRequest>> {
    rig.llm
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            RecordedCall::Native(request) => Some(request),
            RecordedCall::Host(_) => None,
        })
        .collect()
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    snapshot_with(&cx, engine).unwrap()
}

async fn resume(engine: &QueryEngine, snapshot: &Map<String, Value>) -> Result<(), ResumeError> {
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    resume_from_snapshot(engine, &cx, snapshot)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn the_manifest_describes_the_request_that_was_sent() {
    let sink = Arc::new(Sink::default());
    let (engine, rig) = engine_with(Some(sink.clone()), None);
    drive(&engine, &rig, "do the thing").await;
    let kept = sink.kept.with(|kept| kept.clone());
    assert_eq!(kept.len(), 1);
    let (manifest, id) = &kept[0];
    let request = &sent(&rig)[0];
    assert_eq!(manifest.request_sha256, request_digest(request));
    assert_eq!(manifest.max_tokens, request.max_tokens);
    assert_eq!(manifest.provider_chain_position, 0);
    assert!(manifest.attempt_id.starts_with("r/turn-r-1"));
    assert!(manifest.attempt_id.contains("/run/"));
    assert_eq!(*id, manifest.manifest_id());
    let reference = engine
        .with_state_host(|s| s.last_request_manifest.clone())
        .unwrap();
    assert_eq!(reference["manifest_id"], json!(id));
    assert_eq!(reference["attempt_id"], json!(manifest.attempt_id));
    // The step's settings name the manifest the step was recorded under.
    let settings = engine
        .with_state_host(|s| s.last_step_settings.clone())
        .unwrap();
    assert_eq!(settings.request_manifest_id.as_deref(), Some(id.as_str()));
}

/// The manifest records the output cap the fit left, not the one asked for
/// (the substitute of `test_manifest_records_the_hard_fitted_output_cap`,
/// whose module patch the native fit does not read).
#[tokio::test]
async fn the_manifest_records_the_fitted_output_cap() {
    let sink = Arc::new(Sink::default());
    // A window whose trigger sits above the prompt and whose output cap the
    // prompt cuts into: little reserved for the answer, compaction late.
    let rc = json!({
        "model_context_window": 8_192,
        "llm_output_min_tokens": 64,
        "compaction_trigger_ratio": 0.97,
        "compaction_emergency_ratio": 0.99,
        "compaction_trigger_turn_headroom_ratio": 0.0,
    });
    let (open, open_rig) = engine_with(None, Some(rc.clone()));
    drive(&open, &open_rig, "short").await;
    let unfitted = sent(&open_rig)[0].max_tokens;

    let (engine, rig) = engine_with(Some(sink.clone()), Some(rc));
    drive(&engine, &rig, &"word ".repeat(4_800)).await;
    let request = &sent(&rig)[0];
    assert!(
        request.max_tokens < unfitted,
        "the fit did not cut the cap: {} >= {unfitted}",
        request.max_tokens
    );
    let kept = sink.kept.with(|kept| kept[0].0.max_tokens);
    assert_eq!(kept, request.max_tokens);
}

#[tokio::test]
async fn a_sink_that_raises_does_not_fail_the_run_and_the_id_is_stamped() {
    let sink = Arc::new(Sink {
        raises: true,
        ..Sink::default()
    });
    let (engine, rig) = engine_with(Some(sink), None);
    drive(&engine, &rig, "do the thing").await;
    let reference = engine.with_state_host(|s| s.last_request_manifest.clone());
    assert!(
        reference
            .as_ref()
            .and_then(|r| r["manifest_id"].as_str())
            .is_some_and(|id| !id.is_empty())
    );
}

#[tokio::test]
async fn no_sink_builds_no_manifest() {
    let (engine, rig) = engine_with(None, None);
    drive(&engine, &rig, "do the thing").await;
    assert!(engine.with_state_host(|s| s.last_request_manifest.is_none()));
    assert_eq!(snapshot_of(&engine)["last_request_manifest"], Value::Null);
}

#[tokio::test]
async fn the_reference_travels_and_an_unreadable_one_is_refused_untouched() {
    let sink = Arc::new(Sink::default());
    let (source, rig) = engine_with(Some(sink.clone()), None);
    drive(&source, &rig, "do the thing").await;
    let taken = snapshot_of(&source);
    let reference = taken["last_request_manifest"].clone();
    assert!(reference["manifest_id"].is_string());

    let (resumed, _) = engine_with(None, None);
    resume(&resumed, &taken).await.unwrap();
    assert_eq!(
        resumed
            .with_state_host(|s| s.last_request_manifest.clone())
            .map(Value::Object),
        Some(reference.clone())
    );

    for bad in [
        json!({"manifest_id": "x", "manifest_schema_version": 99}),
        json!({"manifest_id": "x"}),
        json!({"manifest_schema_version": 1}),
        json!({"manifest_id": "", "manifest_schema_version": 1}),
        json!(["x"]),
    ] {
        let mut odd = taken.clone();
        odd.insert("last_request_manifest".into(), bad.clone());
        let (fresh, _) = engine_with(None, None);
        match resume(&fresh, &odd).await {
            Err(ResumeError::ManifestSchema(_)) => {}
            Err(ResumeError::Turn(TurnError::Unbuilt { what, .. })) => {
                panic!("{bad}: refused as not built: {what}")
            }
            other => panic!("{bad}: {:?}", other.err()),
        }
        assert_eq!(fresh.turn_count(), 0);
        assert!(fresh.with_state_host(|s| s.last_request_manifest.is_none()));
    }

    let mut absent = taken.clone();
    absent.insert("last_request_manifest".into(), Value::Null);
    let (fresh, _) = engine_with(None, None);
    resume(&fresh, &absent).await.unwrap();
    assert!(fresh.with_state_host(|s| s.last_request_manifest.is_none()));
}
