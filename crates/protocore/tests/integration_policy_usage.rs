// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A retry in place charges the failed attempt to the usage ledger
//! (`_policy_commit_usage`, `query.py:546`, over `commit_usage`,
//! `correctness_bind.py:22`). With the ledger off - the default - that does
//! nothing and the retry goes ahead; with it on the native engine, which
//! keeps no usage rows yet, says so loudly instead of dropping the row.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig_with, start};
use protocore::contracts::llm::{LLMRequest, LLMResponse};
use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::{PortError, PortFuture, native};
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Map, Value, json};

fn stream_event(name: &str, payload: Value) -> protocore::contracts::llm::LLMStreamEvent {
    protocore::contracts::llm::LLMStreamEvent {
        name: name.into(),
        payload: match payload {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    }
}

/// A stream that sends one text delta and then nothing, for ever: a hung
/// provider with its connection still open.
struct OneThenSilence {
    sent: bool,
}

impl protocore::ports::drive::PortStream<protocore::ports::llm::StreamItem> for OneThenSilence {
    fn next<'a>(
        &'a mut self,
        _: &CallCx,
    ) -> PortFuture<'a, Option<protocore::ports::llm::StreamItem>> {
        if self.sent {
            return native(std::future::pending());
        }
        self.sent = true;
        protocore::ports::ready(Ok(Some(protocore::ports::llm::StreamItem::Event(
            stream_event("content_block_delta", json!({"kind": "text", "text": "a"})),
        ))))
    }
    fn aclose<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, ()> {
        protocore::ports::ready(Ok(()))
    }
}

struct GoesSilent;

impl LlmProvider for GoesSilent {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        protocore::ports::ready(Ok(
            Box::new(OneThenSilence { sent: false }) as ProviderStream
        ))
    }
    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        native(std::future::pending())
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

fn with_rc_values(rig: &harness::Rig, values: Value) {
    use protocore::contracts::runtime_constants::LoopConstants;
    let mut config = (*rig.engine.config()).clone();
    config.rc = Arc::new(
        LoopConstants::default()
            .with_update(values.as_object().cloned().unwrap())
            .unwrap(),
    );
    rig.engine.set_config(config);
}

fn silent_rig(ledger: bool) -> harness::Rig {
    let rig = rig_with(Arc::new(GoesSilent), InMemoryLLMProvider::new());
    with_rc_values(
        &rig,
        json!({
            "llm_stream_idle_timeout_seconds": 0.2,
            "llm_stream_stall_threshold_seconds": 0.05,
            "llm_transient_error_retry_max_attempts": 1,
            "llm_transient_error_retry_backoff_base_seconds": 0.0,
            "llm_transient_error_retry_backoff_max_seconds": 0.0,
            "soft_stop_enabled": false,
            "usage_ledger_enabled": ledger,
        }),
    );
    rig
}

fn hello() -> Message {
    Message::text_message(MessageRole::User, "hello")
}

#[tokio::test]
async fn with_the_ledger_off_the_retry_goes_ahead_without_a_usage_row() {
    let rig = silent_rig(false);
    let admitted = rig.engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let retries = events
        .iter()
        .filter(|e| {
            e.kind == EventType::StateChanged
                && e.payload.get("reason") == Some(&json!("transient_llm_error_retry"))
        })
        .count();
    assert_eq!(retries, 1, "{events:?}");
    assert!(!events.iter().any(|e| e.kind == EventType::UsageCommitted));
    assert_eq!(rig.engine.state(), LoopState::Failed);
}

#[tokio::test]
async fn with_the_ledger_on_the_failed_attempt_is_a_usage_row() {
    let rig = silent_rig(true);
    let admitted = rig.engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let rows: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventType::UsageCommitted)
        .collect();
    assert!(!rows.is_empty(), "{events:?}");
    assert_eq!(rows[0].payload["kind"], json!("inference"));
    assert_eq!(rows[0].payload["success"], json!(false));
    assert_eq!(rig.engine.state(), LoopState::Failed);
}
