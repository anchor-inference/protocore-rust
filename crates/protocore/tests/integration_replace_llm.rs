// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine.llm = …` with `config.model_name` in the middle of a drive (the
//! provider chain's advance): the next read of the ports in the same drive
//! sees the new provider, the other ports and the rest of the config stay,
//! and a request already started finishes on the provider it began on.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig, start};
use protocore::contracts::llm::{LLMRequest, LLMResponse};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::{PortError, PortFuture};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::QueryEngine;
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::Value;

fn same(a: &Arc<dyn LlmProvider>, b: &Arc<dyn LlmProvider>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

#[test]
fn the_next_read_of_a_live_call_context_sees_the_new_provider_and_name() {
    let rig = rig();
    let (drive, _pull) = NativeDrive::open();
    let cx = rig.engine.call_cx(drive, DriveId::next());
    let first = cx.ports().llm.clone();
    let events_before = rig.engine.ports().events.clone();
    let held = cx.ports();

    let second: Arc<dyn LlmProvider> = Arc::new(InMemoryLLMProvider::new());
    rig.engine.replace_llm(second.clone(), Some("m2"));

    assert!(same(&cx.ports().llm, &second));
    assert!(!same(&cx.ports().llm, &first));
    // A read taken before the swap is a snapshot: it keeps its provider.
    assert!(same(&held.llm, &first));
    // The other ports are kept as they were.
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&rig.engine.ports().events),
        Arc::as_ptr(&events_before)
    ));
    let config = rig.engine.config();
    assert_eq!(config.model_name, "m2");
    assert_eq!(config.run_id, "r");
    assert_eq!(rig.engine.effective_model_name(), "m2");

    // Without a name only the provider moves.
    let third: Arc<dyn LlmProvider> = Arc::new(InMemoryLLMProvider::new());
    rig.engine.replace_llm(third.clone(), None);
    assert!(same(&cx.ports().llm, &third));
    assert_eq!(rig.engine.config().model_name, "m2");
}

/// The first rung: on its first request it moves the engine onto the next
/// one, then answers that request itself.
struct Advances {
    engine: QueryEngine,
    inner: InMemoryLLMProvider,
    next: Arc<dyn LlmProvider>,
}

impl LlmProvider for Advances {
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        self.engine.replace_llm(self.next.clone(), Some("m2"));
        // The same drive reads the ports again and sees the next rung.
        assert!(same(&cx.ports().llm, &self.next));
        self.inner.stream_with_tools(cx, request)
    }
    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        schema: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        self.inner.complete_structured(cx, request, schema)
    }
    fn complete_text<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        self.inner.complete_text(cx, request)
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

#[tokio::test]
async fn a_provider_replaced_during_a_drive_serves_the_next_request_of_the_run() {
    let rig = rig();
    let next = InMemoryLLMProvider::new();
    next.queue_response("from the next rung", StopReason::EndTurn, 0, 0);
    let first = InMemoryLLMProvider::new();
    first.queue_response("from the first rung", StopReason::EndTurn, 0, 0);
    let mut ports = (*rig.engine.ports()).clone();
    ports.llm = Arc::new(Advances {
        engine: rig.engine.clone(),
        inner: first.clone(),
        next: Arc::new(next.clone()),
    });
    rig.engine.set_ports(ports);

    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(rig.engine.state(), LoopState::Completed);
    // The request in flight finished on the rung it started on.
    assert_eq!(first.call_count(), 1);
    assert_eq!(next.call_count(), 0);
    assert_eq!(
        rig.engine.history().get(1).unwrap().text(),
        "from the first rung"
    );
    assert_eq!(events.last().unwrap().kind.as_str(), "message_stop");
    assert_eq!(rig.engine.config().model_name, "m2");

    // The run's next request goes to the next rung, under its name.
    rig.engine.rearm().unwrap();
    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "again")))
        .unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(next.call_count(), 1);
    let start = events
        .iter()
        .find(|e| e.kind.as_str() == "message_start")
        .unwrap();
    assert_eq!(start.payload["model"], Value::from("m2"));
    assert_eq!(
        rig.engine.history().last().unwrap().text(),
        "from the next rung"
    );
}

/// A host that records what the engine tells it about a provider swap.
struct Recorder {
    seen: protocore::exec::lock::LevelLock<Vec<(usize, Option<String>)>>,
}

struct Host(Arc<Recorder>);

impl protocore::runtime::query_engine::EngineHost for Host {
    fn provider_replaced(&self, llm: &Arc<dyn LlmProvider>, model_name: Option<&str>) {
        let at = Arc::as_ptr(llm) as *const () as usize;
        self.0
            .seen
            .with(|seen| seen.push((at, model_name.map(str::to_string))));
    }
}

#[test]
fn the_host_is_told_of_each_swap_after_the_engine_made_it() {
    let rig = rig();
    let recorder = Arc::new(Recorder {
        seen: protocore::exec::lock::LevelLock::new(protocore::exec::lock::Level::Cell, Vec::new()),
    });
    rig.engine.set_host(Box::new(Host(recorder.clone())));

    let second: Arc<dyn LlmProvider> = Arc::new(InMemoryLLMProvider::new());
    rig.engine.replace_llm(second.clone(), Some("m2"));
    let third: Arc<dyn LlmProvider> = Arc::new(InMemoryLLMProvider::new());
    rig.engine.replace_llm(third.clone(), None);

    let addr = |p: &Arc<dyn LlmProvider>| Arc::as_ptr(p) as *const () as usize;
    assert_eq!(
        recorder.seen.with(|seen| seen.clone()),
        vec![
            (addr(&second), Some("m2".to_string())),
            (addr(&third), None)
        ]
    );
    // The engine's own config had moved before the host heard of it.
    assert_eq!(rig.engine.config().model_name, "m2");
}
