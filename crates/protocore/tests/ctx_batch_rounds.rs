// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calls of one summariser batch go out together, however long each unit's
//! reads take.
//!
//! The pin starts the calls of a batch from tasks that do not suspend before
//! the call, so a batch is one round of calls. A host's stores are reached
//! through the bridge, where a read takes turns of the host's loop: a unit
//! whose original must be read back (a masked result) is ready later than one
//! that needs no read, and a call that goes out and is answered before the
//! others are ready makes one batch several rounds, each a request the host
//! pays for. Here the store yields once for a write and three times for a
//! read, and the summariser once for each call, and the rounds are counted: a round starts
//! whenever no call is in flight.

mod ctx;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::contracts::types::{
    BlobMetadata, CompactionSourceRef, ContentBlock, ContractModel, Message, MessageRole,
    StopReason, Timestamp, ToolResultBlock, ToolUseBlock,
};
use protocore::exec::cancel::Detach;
use protocore::exec::clock::TokioTimer;
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::drive::PortStream;
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::stores::BlobStore;
use protocore::ports::{CallCx, PortError, PortFuture, native};
use protocore::runtime::context::compaction::{
    self as cp, CompactionModel, CompactionState, CompactionStore, Tier2Options,
};
use protocore::runtime::wire_format::{CompactionVariant, render_compacted_placeholder};
use serde_json::{Map, Value};

/// A blob store whose every call takes one turn of the loop, as a read
/// through the bridge does.
#[derive(Default)]
struct YieldingStore {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
}

impl BlobStore for YieldingStore {
    fn put<'a>(
        &'a self,
        _: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata> {
        let reference = format!("{tenant_id}/{}", self.blobs.lock().unwrap().len());
        let (tenant_id, content_type) = (tenant_id.to_string(), content_type.to_string());
        native(async move {
            tokio::task::yield_now().await;
            let size = content.len() as i64;
            self.blobs
                .lock()
                .unwrap()
                .insert(reference.clone(), content);
            Ok(BlobMetadata {
                reference,
                tenant_id,
                content_type,
                size_bytes: size,
                sha256: String::new(),
                created_at: Timestamp::now_utc(),
                metadata: metadata.unwrap_or_default(),
            })
        })
    }

    fn get<'a>(&'a self, _: &CallCx, _: &str, reference: &str) -> PortFuture<'a, Vec<u8>> {
        let reference = reference.to_string();
        native(async move {
            // A read back crosses the bridge and takes longer than a write.
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            Ok(self
                .blobs
                .lock()
                .unwrap()
                .get(&reference)
                .cloned()
                .unwrap_or_default())
        })
    }

    fn get_stream(
        &self,
        _: &CallCx,
        _: &str,
        _: &str,
    ) -> Result<Box<dyn PortStream<Vec<u8>>>, PortError> {
        unreachable!("compaction does not stream blobs")
    }

    fn head<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, BlobMetadata> {
        unreachable!()
    }

    fn exists<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, bool> {
        unreachable!()
    }

    fn delete<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, bool> {
        unreachable!()
    }

    fn list_prefix<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: &str,
        _: i64,
    ) -> PortFuture<'a, Vec<BlobMetadata>> {
        unreachable!()
    }
}

/// A summariser that yields once for each call and counts its rounds.
#[derive(Default)]
struct Rounds {
    in_flight: AtomicUsize,
    rounds: AtomicUsize,
    calls: AtomicUsize,
}

impl LlmProvider for Rounds {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        unreachable!("compaction does not stream")
    }

    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        unreachable!()
    }

    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        if self.in_flight.fetch_add(1, Ordering::SeqCst) == 0 {
            self.rounds.fetch_add(1, Ordering::SeqCst);
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        native(async move {
            tokio::task::yield_now().await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(LLMResponse {
                message: Message::text_message(MessageRole::Assistant, "## Progress\ncondensed"),
                stop_reason: StopReason::EndTurn,
                usage: Default::default(),
            })
        })
    }

    fn count_tokens(&self, _: &CallCx, _: &str, _: Option<&str>) -> Result<i64, PortError> {
        unreachable!()
    }
}

struct Spawn;

impl Detach for Spawn {
    fn detach(&self, work: futures::future::BoxFuture<'static, ()>) {
        tokio::spawn(work);
    }
}

fn words(mark: &str, n: usize) -> String {
    (0..n)
        .map(|i| format!("{mark}{i}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A task, then `rounds` tool exchanges: the results of every second one are
/// masked (their originals are in the store, the message holds the
/// placeholder), the others carry their text.
fn history(store: &YieldingStore, rounds: usize) -> Vec<Arc<Message>> {
    let mut history = vec![Arc::new(Message::text_message(
        MessageRole::User,
        "THE TASK",
    ))];
    for n in 0..rounds {
        let call = format!("c{n}");
        history.push(Arc::new(Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: call.clone(),
                name: "lookup".into(),
                arguments_json: "{}".into(),
            })],
        )));
        let original = words(&format!("r{n}_"), 400);
        let mut result = ToolResultBlock::new(call.clone(), original.clone());
        if n % 2 == 0 {
            let reference = format!("t/orig{n}");
            store
                .blobs
                .lock()
                .unwrap()
                .insert(reference.clone(), original.into_bytes());
            let source = CompactionSourceRef::from_json(serde_json::json!({
                "blob_ref": reference,
                "original_tokens": 900,
                "sha256": "ab",
                "label": "tool_result",
                "tool_name": "lookup",
                "preview": words("preview", 120),
            }))
            .unwrap();
            result.content = render_compacted_placeholder(&source, CompactionVariant::Snapshot);
            result.canonical_ref = Some(reference);
        }
        history.push(Arc::new(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(result)],
        )));
    }
    history
}

fn rc() -> Arc<LoopConstants> {
    let mut base = serde_json::to_value(LoopConstants::default()).unwrap();
    base["compaction_summary_group_max_tokens"] = 0.into();
    base["compaction_summariser_parallelism"] = 4.into();
    let rc: LoopConstants = serde_json::from_value(base).unwrap();
    Arc::new(rc)
}

fn model(llm: Arc<Rounds>) -> CompactionModel {
    CompactionModel {
        llm,
        deadline_for: None,
        model_name: "summariser".into(),
        observability: None,
        record_request: None,
        prompts: None,
        timer: Arc::new(TokioTimer::new()),
        detach: Arc::new(Spawn),
    }
}

#[tokio::test]
async fn a_batch_is_one_round_of_calls_whatever_its_reads_cost() {
    let store = Arc::new(YieldingStore::default());
    let llm = Arc::new(Rounds::default());
    let (cx, _drive) = ctx::harness::cx_with(llm.clone(), store.clone());
    let mut work = history(&store, 6);
    let blobs = CompactionStore {
        blob_store: Some(store.clone()),
        tenant_id: "t".into(),
    };
    let mut state = CompactionState::default();
    let result = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model(llm.clone()),
        &mut state,
        &rc(),
        &Tier2Options {
            keep_recent_turns: Some(1),
            ..Tier2Options::default()
        },
        &blobs,
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    let calls = llm.calls.load(Ordering::SeqCst);
    assert_eq!(result.units_attempted as usize, calls);
    assert!(calls >= 5, "{calls}");
    // Four calls at a time: six units are two batches, whatever each unit's
    // reads cost, not one round for each unit that needed none.
    assert_eq!(
        llm.rounds.load(Ordering::SeqCst),
        calls.div_ceil(4),
        "{calls} calls"
    );
}

#[tokio::test]
async fn a_unit_that_ends_before_its_call_does_not_hold_its_batch_back() {
    let store = Arc::new(YieldingStore::default());
    let llm = Arc::new(Rounds::default());
    let (cx, _drive) = ctx::harness::cx_with(llm.clone(), store.clone());
    let mut work = history(&store, 6);
    // A message with nothing to read as material: the unit fails before its call.
    work.insert(
        1,
        Arc::new(Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: "empty".into(),
                name: "lookup".into(),
                arguments_json: "{}".into(),
            })],
        )),
    );
    work.insert(
        2,
        Arc::new(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new("empty", ""))],
        )),
    );
    let blobs = CompactionStore {
        blob_store: Some(store.clone()),
        tenant_id: "t".into(),
    };
    let mut state = CompactionState::default();
    let _ = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model(llm.clone()),
        &mut state,
        &rc(),
        &Tier2Options {
            keep_recent_turns: Some(1),
            ..Tier2Options::default()
        },
        &blobs,
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    // The run ends (it does not wait for a unit that never calls), and the
    // calls it made went out in batches.
    let calls = llm.calls.load(Ordering::SeqCst);
    assert!(calls >= 5, "{calls}");
    assert!(llm.rounds.load(Ordering::SeqCst) <= calls.div_ceil(4) + 1);
}
