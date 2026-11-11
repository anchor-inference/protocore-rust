// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A provider part the wheel has not built is not a provider that failed:
//! the stream's `except Exception` (`query.py:3792`) does not take the
//! `UnbuiltError`, so the turn neither retries it nor walks the provider
//! chain nor fails the run as a provider error - the error goes on.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness::{collect, rig_with, start};
use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::query_engine::{TurnError, unbuilt_port_error};
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Map, Value};

/// A provider whose streaming part is not built.
#[derive(Default)]
struct NotBuilt {
    asked: AtomicUsize,
}

impl LlmProvider for NotBuilt {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        ready(Err(unbuilt_port_error("stream", "a provider stream")))
    }
    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        ready(Err(unbuilt_port_error("stream", "complete_structured")))
    }
    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        ready(Err(unbuilt_port_error("stream", "complete_text")))
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

#[tokio::test]
async fn a_stream_part_not_built_leaves_the_turn_as_unbuilt() {
    let provider = Arc::new(NotBuilt::default());
    let r = rig_with(provider.clone(), InMemoryLLMProvider::new());
    let admitted = r
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hi")))
        .unwrap();
    let (mut pull, task) = start(&r.engine, admitted);
    collect(&mut pull).await;
    let ended = task.await.unwrap();
    let unbuilt = match &ended {
        Err(TurnError::Unbuilt { .. }) => true,
        Err(TurnError::Port(error)) => error.is_unbuilt(),
        _ => false,
    };
    assert!(unbuilt, "expected the UnbuiltError, got {ended:?}");
    assert_eq!(
        provider.asked.load(Ordering::SeqCst),
        1,
        "a part not built is not retried"
    );
}
