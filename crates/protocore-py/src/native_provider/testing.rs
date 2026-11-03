// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the binding's tests drive the provider with (feature `rt-testing`):
//! the lane a Python object takes as an `ILLMProvider`, and one text turn of
//! the native engine whose model port is that object.
//!
//! The engine has no Python class of its own yet; `_ProviderTurn` is the
//! engine's text turn (`QueryEngine::admit` and `drive`) on the crate's
//! in-memory adapters, started the way the binding starts a native turn, so
//! the counters of `runtime_info()` move as they will for the engine.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::skills::{SkillBundle, SkillFileRef, SkillIndexEntry, SkillUpsertInput};
use protocore::contracts::types::{Message, MessageRole, SkillManifest};
use protocore::ports::drive::{CallCx, DriveId, DriveScope};
use protocore::ports::llm::LlmProvider;
use protocore::ports::stores::SkillStore;
use protocore::ports::{PortError, PortFuture, Ports, ready};
use protocore::runtime::query_engine::{
    EngineSeams, QueryEngine, QueryEngineConfig, SnapshotSource, TurnError,
};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
};
use pyo3::prelude::*;
use serde_json::Value;

use crate::compat::detect::llm_provider_lane;
use crate::rt::counters;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::rt::turn_stream::TurnStream;
use crate::types::pydantic::json_to_py;

/// A skill store the text turn never reaches.
struct NoSkills;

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

/// A snapshot the test turn takes and drops: the engine's own is the resume
/// area's.
struct EmptySnapshot;

impl SnapshotSource for EmptySnapshot {
    fn snapshot(&self, _engine: &QueryEngine) -> Result<Value, TurnError> {
        Ok(Value::Object(Default::default()))
    }
}

/// An event as `{"type": ..., "payload": ...}`.
fn event_to_py(
    py: Python<'_>,
    event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    let out = pyo3::types::PyDict::new(py);
    out.set_item("type", event.kind.as_str())?;
    out.set_item("payload", json_to_py(py, &Value::Object(event.payload))?)?;
    Ok(out.into_any().unbind())
}

struct ProviderTurn {
    llm: Arc<dyn LlmProvider>,
    prompt: String,
}

impl TurnBody for ProviderTurn {
    fn events(&self) -> EventToPy {
        event_to_py
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(async move {
            // The engine's turn body counts itself as the turn begins.
            counters::note_native_turn();
            let events = InMemoryEventStream::new();
            let ports = Ports::new(
                self.llm.clone(),
                Arc::new(ToolRegistry::new(LexiconChoice::Off, None)),
                Arc::new(events),
                Arc::new(InMemoryHookManager::new()),
                Arc::new(NoSkills),
                Arc::new(InMemoryBlobStore::new()),
            );
            let config = QueryEngineConfig::new("r", "t", "s", "m");
            let engine = QueryEngine::new(config, ports)
                .map_err(|e| failure(format!("the engine could not be built: {e}")))?;
            engine.set_seams(EngineSeams {
                snapshot: Some(Arc::new(EmptySnapshot)),
                ..EngineSeams::default()
            });
            let admitted = engine
                .admit(Some(Message::text_message(
                    MessageRole::User,
                    self.prompt.clone(),
                )))
                .map_err(|e| failure(e.to_string()))?;
            let scope: Arc<dyn DriveScope> = drive.clone();
            let cx = engine.call_cx(scope, DriveId::next());
            match engine.drive(cx, admitted).await {
                Ok(()) => Ok(None),
                Err(TurnError::Cancelled) => Err(TurnFailure::Cancelled),
                Err(TurnError::Closed) => Err(TurnFailure::Closed),
                Err(TurnError::Port(error)) => Err(TurnFailure::Port(error)),
                Err(other) => Err(failure(other.to_string())),
            }
        })
    }
}

fn failure(message: String) -> TurnFailure {
    TurnFailure::Raise(Box::new(move |_| {
        pyo3::exceptions::PyRuntimeError::new_err(message)
    }))
}

/// One text turn of the native engine on a Python object as its model port.
#[pyclass(module = "protocore.native", name = "_ProviderTurn")]
pub(crate) struct PyProviderTurn {
    llm: Arc<dyn LlmProvider>,
    lane: &'static str,
    prompt: String,
}

#[pymethods]
impl PyProviderTurn {
    #[new]
    fn new(provider: &Bound<'_, PyAny>, prompt: String) -> Self {
        let (llm, lane) = llm_provider_lane(provider);
        Self {
            llm,
            lane: lane.as_str(),
            prompt,
        }
    }

    /// The lane the object took as a model port: `native`, `partial` or `compat`.
    #[getter]
    fn lane(&self) -> &'static str {
        self.lane
    }

    /// A stream over a fresh run of the turn.
    fn open(&self) -> TurnStream {
        TurnStream::new(Box::new(ProviderTurn {
            llm: self.llm.clone(),
            prompt: self.prompt.clone(),
        }))
    }
}

pub(crate) fn register(native: &Bound<'_, PyModule>) -> PyResult<()> {
    native.add_class::<PyProviderTurn>()?;
    Ok(())
}
