// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What both examples share: an engine over the in-memory adapters, a skill
//! store with no skills, and a turn driven to its end.

use std::sync::Arc;

use protocore::contracts::skills::{SkillBundle, SkillFileRef, SkillIndexEntry, SkillUpsertInput};
use protocore::contracts::types::{Message, SkillManifest};
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::llm::LlmProvider;
use protocore::ports::stores::SkillStore;
use protocore::ports::{PortError, PortFuture, Ports, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::query_engine::snapshot::EngineSnapshot;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig, TurnError};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
};

/// A host without skills: every listing is empty, and loading one fails as
/// the store of a host that has none would.
pub struct NoSkills;

fn no_skill<'a, T: Send + 'a>() -> PortFuture<'a, T> {
    ready(Err(PortError::exception(
        [
            "builtins.KeyError",
            "builtins.LookupError",
            "builtins.Exception",
        ],
        "this host has no skills",
    )))
}

impl SkillStore for NoSkills {
    fn list<'a>(&'a self, _: &CallCx, _: &str) -> PortFuture<'a, Vec<SkillIndexEntry>> {
        ready(Ok(Vec::new()))
    }
    fn load<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, SkillBundle> {
        no_skill()
    }
    fn upsert<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: SkillManifest,
        _: String,
    ) -> PortFuture<'a, ()> {
        no_skill()
    }
    fn create<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry> {
        no_skill()
    }
    fn update<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: &str,
        _: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry> {
        no_skill()
    }
    fn delete<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, ()> {
        no_skill()
    }
    fn set_enabled<'a>(&'a self, _: &CallCx, _: &str, _: &str, _: bool) -> PortFuture<'a, ()> {
        no_skill()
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

/// An engine of run `run_id` over `llm` and `tools`, with the in-memory event
/// stream, hook manager and blob store, which writes its snapshot as the
/// reference does (`EngineSnapshot`).
pub fn engine(run_id: &str, llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> QueryEngine {
    let ports = Ports::new(
        llm,
        tools,
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let config = QueryEngineConfig::new(run_id, "tenant-1", "session-1", "example-model");
    let engine = QueryEngine::new(config, ports).expect("a valid configuration");
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    engine
}

/// An empty registry of tools.
pub fn tools() -> Arc<ToolRegistry> {
    Arc::new(ToolRegistry::new(LexiconChoice::Off, None))
}

/// A call context for work outside a turn (registering a tool, a snapshot).
pub fn outside_a_turn(engine: &QueryEngine) -> CallCx {
    let (drive, _events) = NativeDrive::open();
    engine.call_cx(drive, DriveId::next())
}

/// Run one turn on `message` (`None`: continue the history as it stands)
/// and give back its events in the order the turn made them.
pub async fn run_turn(
    engine: &QueryEngine,
    message: Option<Message>,
) -> Result<Vec<TurnEvent>, TurnError> {
    let admitted = engine.admit(message).expect("the engine admits the turn");
    let (drive, mut events) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    let turn = tokio::spawn(engine.drive(cx, admitted));
    let mut seen = Vec::new();
    while let Some(event) = events.next().await {
        seen.push(event);
    }
    turn.await.expect("the turn task ran to its end")?;
    Ok(seen)
}

/// One line per event: its kind, and the text of a text delta.
pub fn print_events(events: &[TurnEvent]) {
    for event in events {
        let delta = event
            .payload
            .get("delta")
            .and_then(|delta| delta.get("text"))
            .and_then(|text| text.as_str());
        match delta {
            Some(text) => println!("  {:<24} {text:?}", event.kind.as_str()),
            None => println!("  {}", event.kind.as_str()),
        }
    }
}
