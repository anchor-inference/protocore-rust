// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An engine on the crate's in-memory adapters, and a drive of it whose
//! events a test pulls one at a time.

#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use protocore::contracts::skills::{SkillBundle, SkillFileRef, SkillIndexEntry, SkillUpsertInput};
use protocore::contracts::types::SkillManifest;
use protocore::exec::emitter::EventPull;
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::stores::SkillStore;
use protocore::ports::{PortError, PortFuture, Ports, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::query_engine::{
    EngineSeams, QueryEngine, QueryEngineConfig, SnapshotSource, TurnError,
};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Value, json};

/// A skill store the text turn never reaches.
pub struct NoSkills;

fn none<'a, T: Send + 'a>() -> PortFuture<'a, T> {
    ready(Err(PortError::exception(
        ["builtins.NotImplementedError", "builtins.Exception"],
        "no skills in this test",
    )))
}

impl SkillStore for NoSkills {
    fn list<'a>(&'a self, _: &CallCx, _: &str) -> PortFuture<'a, Vec<SkillIndexEntry>> {
        ready(Ok(Vec::new()))
    }
    fn load<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, SkillBundle> {
        none()
    }
    fn upsert<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: SkillManifest,
        _: String,
    ) -> PortFuture<'a, ()> {
        none()
    }
    fn create<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry> {
        none()
    }
    fn update<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: &str,
        _: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry> {
        none()
    }
    fn delete<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, ()> {
        none()
    }
    fn set_enabled<'a>(&'a self, _: &CallCx, _: &str, _: &str, _: bool) -> PortFuture<'a, ()> {
        none()
    }
    fn list_subset<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: Vec<String>,
    ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
        ready(Ok(Vec::new()))
    }
    fn list_enabled_subset<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: Vec<String>,
    ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
        ready(Ok(Vec::new()))
    }
    fn list_files<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, Vec<SkillFileRef>> {
        ready(Ok(Vec::new()))
    }
    fn load_file<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: &str,
        _: &str,
    ) -> PortFuture<'a, Option<Vec<u8>>> {
        ready(Ok(None))
    }
}

/// A snapshot that says how many times it was taken.
#[derive(Default)]
pub struct CountingSnapshot {
    pub taken: AtomicUsize,
}

impl SnapshotSource for CountingSnapshot {
    fn snapshot(&self, engine: &QueryEngine) -> Result<Value, TurnError> {
        let n = self.taken.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"n": n, "state": engine.state().as_str(), "history": engine.history().len()}))
    }
}

pub struct Rig {
    pub engine: QueryEngine,
    pub llm: InMemoryLLMProvider,
    pub events: InMemoryEventStream,
    pub snapshots: Arc<CountingSnapshot>,
}

pub fn rig_with(llm: Arc<dyn protocore::ports::llm::LlmProvider>, mem: InMemoryLLMProvider) -> Rig {
    let events = InMemoryEventStream::new();
    let ports = Ports::new(
        llm,
        Arc::new(ToolRegistry::new(LexiconChoice::Off, None)),
        Arc::new(events.clone()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    // A fixed key, so the rules mark is the reference's for the same config.
    config.tool_rules_mark_key = "bench-key".into();
    let engine = QueryEngine::new(config, ports).unwrap();
    let snapshots = Arc::new(CountingSnapshot::default());
    engine.set_seams(EngineSeams {
        snapshot: Some(snapshots.clone()),
        ..EngineSeams::default()
    });
    Rig {
        engine,
        llm: mem,
        events,
        snapshots,
    }
}

pub fn rig() -> Rig {
    let llm = InMemoryLLMProvider::new();
    rig_with(Arc::new(llm.clone()), llm)
}

/// Start a drive of the admitted run; the test pulls its events. The
/// stream ends when the drive does (the drive holds the only handle).
pub fn start(
    engine: &QueryEngine,
    admitted: protocore::runtime::query_engine::Admitted,
) -> (
    EventPull<TurnEvent>,
    tokio::task::JoinHandle<Result<(), TurnError>>,
) {
    let (pull, _drive, task) = start_keeping(engine, admitted);
    (pull, task)
}

/// [`start`], keeping a handle on the drive (to cancel it); the stream ends
/// once the handle is dropped too.
pub fn start_keeping(
    engine: &QueryEngine,
    admitted: protocore::runtime::query_engine::Admitted,
) -> (
    EventPull<TurnEvent>,
    Arc<NativeDrive>,
    tokio::task::JoinHandle<Result<(), TurnError>>,
) {
    let (drive, pull) = NativeDrive::open();
    let cx = engine.call_cx(drive.clone(), DriveId::next());
    let fut = engine.drive(cx, admitted);
    (pull, drive, tokio::spawn(fut))
}

/// Pull every event to the end of the drive.
pub async fn collect(pull: &mut EventPull<TurnEvent>) -> Vec<TurnEvent> {
    let mut out = Vec::new();
    while let Some(ev) = pull.next().await {
        out.push(ev);
    }
    out
}

pub fn kinds(events: &[TurnEvent]) -> Vec<&'static str> {
    events.iter().map(|e| e.kind.as_str()).collect()
}
