// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine._exact_token_counts` is one live cache: while the provider
//! counts a request, the cache stays on the engine with what it holds, and
//! what the host writes into it meanwhile stays there.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig_with, start};
use protocore::contracts::llm::{LLMRequest, LLMResponse};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{LlmProvider, ProviderStream, RequestTokenCounter};
use protocore::ports::{PortError, PortFuture};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use protocore::runtime::request_budget::ExactTokenCountCache;
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Value, json};

type Cache = Arc<LevelLock<ExactTokenCountCache>>;

/// Counts every request as 1000 tokens; while counting it looks at the
/// engine's cache, as a host's counter reading `engine._exact_token_counts`
/// would, and writes an entry of its own into it.
struct Counting {
    inner: InMemoryLLMProvider,
    cache: LevelLock<Option<Cache>>,
    seen: LevelLock<Vec<Option<i64>>>,
}

impl RequestTokenCounter for Counting {
    fn count_request_tokens<'a>(
        &'a self,
        _cx: &CallCx,
        _request: LLMRequest,
    ) -> PortFuture<'a, Option<i64>> {
        protocore::ports::native(async move {
            tokio::task::yield_now().await;
            let cache = self
                .cache
                .with(|c| c.clone())
                .expect("the test set the cache");
            let seeded = cache.with(|c| c.get("seeded"));
            self.seen.with(|s| s.push(seeded));
            cache.with(|c| c.put("written while counting", 7, 64));
            tokio::task::yield_now().await;
            Ok(Some(1_000))
        })
    }
}

impl LlmProvider for Counting {
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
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
    fn request_token_counter(&self) -> Option<&dyn RequestTokenCounter> {
        Some(self)
    }
}

fn engine(llm: Arc<Counting>) -> QueryEngine {
    let base = rig_with(llm, InMemoryLLMProvider::new());
    let mut config = (*base.engine.config()).clone();
    let Value::Object(update) = json!({
        "model_context_window": 32_000,
        "exact_token_count_enabled": true,
        // Every request is near enough to the edge to be counted.
        "exact_token_count_margin_ratio": 0.99999,
    }) else {
        unreachable!()
    };
    config.rc = Arc::new(config.rc.with_update(update).unwrap());
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(base.snapshots.clone()),
        ..EngineSeams::default()
    });
    engine
}

#[tokio::test]
async fn the_count_cache_stays_on_the_engine_while_the_provider_counts() {
    let llm = Arc::new(Counting {
        inner: InMemoryLLMProvider::new(),
        cache: LevelLock::new(Level::Cell, None),
        seen: LevelLock::new(Level::Cell, Vec::new()),
    });
    let engine = engine(llm.clone());
    let cache: Cache = engine.with_state_host(|s| s.exact_token_counts.clone());
    cache.with(|c| c.put("seeded", 11, 64));
    llm.cache.with(|c| *c = Some(cache.clone()));
    llm.inner.queue_response("done", StopReason::EndTurn, 1, 1);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(engine.state(), LoopState::Completed);
    let seen = llm.seen.with(|s| s.clone());
    assert!(!seen.is_empty(), "the provider was never asked to count");
    assert!(
        seen.iter().all(|s| *s == Some(11)),
        "the cache was not on the engine while the provider counted: {seen:?}"
    );
    let live = engine.with_state_host(|s| s.exact_token_counts.clone());
    assert!(Arc::ptr_eq(&live, &cache));
    assert_eq!(
        cache.with(|c| c.get("written while counting")),
        Some(7),
        "what was written while counting was lost"
    );
    assert_eq!(cache.with(|c| c.get("seeded")), Some(11));
}
