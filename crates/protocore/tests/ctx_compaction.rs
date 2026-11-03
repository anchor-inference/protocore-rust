// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tier 2 and the fold over the in-memory adapters, and how they end when
//! the summariser does not answer, the recorder raises or the drive is
//! cancelled: as the reference does (`compaction.py:1688-1810`,
//! `asyncio.gather` without `return_exceptions`).

mod ctx;

use std::sync::Arc;
use std::time::Duration;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::contracts::types::{
    COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, Message, MessageRole, StopReason, TextBlock,
    ToolResultBlock, ToolUseBlock,
};
use protocore::exec::cancel::Detach;
use protocore::exec::clock::TokioTimer;
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::{CallCx, PortError, PortFuture, native, ready};
use protocore::runtime::context::compaction::{
    self as cp, CompactionError, CompactionModel, CompactionState, CompactionStore, FoldOptions,
    Tier2Options,
};
use protocore::tests_support::adapters::{InMemoryBlobStore, InMemoryLLMProvider};
use serde_json::{Value, json};

struct Spawn;

impl Detach for Spawn {
    fn detach(&self, work: futures::future::BoxFuture<'static, ()>) {
        tokio::spawn(work);
    }
}

/// A summariser that never answers.
struct Silent;

impl LlmProvider for Silent {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        unreachable!()
    }

    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        unreachable!()
    }

    fn complete_text<'a>(&'a self, _: &CallCx, _: LLMRequest) -> PortFuture<'a, LLMResponse> {
        native(futures::future::pending())
    }

    fn count_tokens(&self, _: &CallCx, _: &str, _: Option<&str>) -> Result<i64, PortError> {
        unreachable!()
    }
}

fn rc(overrides: Value) -> Arc<LoopConstants> {
    let mut base = serde_json::to_value(LoopConstants::default()).unwrap();
    for (k, v) in overrides.as_object().unwrap() {
        base[k] = v.clone();
    }
    Arc::new(serde_json::from_value(base).unwrap())
}

fn tight() -> Arc<LoopConstants> {
    rc(json!({
        "compaction_keep_recent_turns": 1,
        "compaction_force_keep_recent_turns": 1,
        "compaction_summary_min_unit_tokens": 10,
        "compaction_summary_group_max_tokens": 0,
        "compaction_summary_timeout_seconds": 30.0,
    }))
}

/// A task, two tool rounds with large outputs, and a closing note.
fn history() -> Vec<Arc<Message>> {
    let mut out = vec![Message::text_message(MessageRole::User, "Refactor main.py")];
    for round in 0..2 {
        let id = format!("c{round}");
        out.push(Message::new(
            MessageRole::Assistant,
            vec![
                ContentBlock::Text(TextBlock::new(format!("round {round}"))),
                ContentBlock::ToolUse(ToolUseBlock {
                    tool_call_id: id.clone(),
                    name: "Read".into(),
                    arguments_json: r#"{"path": "/srv/app/main.py"}"#.into(),
                }),
            ],
        ));
        let body: String = (0..200).map(|i| format!("line {i} value=v{i}\n")).collect();
        out.push(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new(id, body))],
        ));
    }
    out.push(Message::text_message(MessageRole::Assistant, "checking"));
    out.into_iter().map(Arc::new).collect()
}

fn model(llm: Arc<dyn LlmProvider>) -> CompactionModel {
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
async fn in_memory_adapters_summarise_and_keep_the_originals() {
    let llm = Arc::new(InMemoryLLMProvider::new());
    for _ in 0..2 {
        llm.queue_response(
            "## Progress\nRead main.py twice.\n## Facts & values\n- /srv/app/main.py",
            StopReason::EndTurn,
            0,
            0,
        );
    }
    let blobs = Arc::new(InMemoryBlobStore::new());
    let (cx, _drive) = ctx::harness::cx_with(llm.clone(), blobs.clone());
    let rc = tight();
    let mut work = history();
    let mut state = CompactionState::default();
    let store = CompactionStore {
        blob_store: Some(blobs.clone()),
        tenant_id: "t".into(),
    };
    let result = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model(llm.clone()),
        &mut state,
        &rc,
        &Tier2Options::default(),
        &store,
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.turns_summarised, 2, "{result:?}");
    assert_eq!(llm.call_count(), 2);
    assert_eq!(work.len(), 4);
    let summary = &work[1];
    assert_eq!(
        summary.metadata.get(COMPACTION_SUMMARY_METADATA_KEY),
        Some(&Value::Bool(true))
    );
    let text = summary.text();
    let pointer = text
        .split_whitespace()
        .find(|w| w.starts_with("t/"))
        .expect("the summary points at the stored originals")
        .trim_end_matches(|c: char| !c.is_ascii_hexdigit());
    let stored = blobs.get_now("t", pointer).expect("stored originals");
    assert!(String::from_utf8_lossy(&stored).contains("\"tool_call_id\":\"c0\""));
    assert_eq!(state.summarised_turn_ids.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_silent_summariser_is_a_timeout_and_not_a_failed_pass() {
    let blobs = Arc::new(InMemoryBlobStore::new());
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(Silent), blobs);
    let mut work = history();
    let before = work.clone();
    let mut state = CompactionState::default();
    let result = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model(Arc::new(Silent)),
        &mut state,
        &tight(),
        &Tier2Options::default(),
        &CompactionStore::default(),
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.failures.get("timeout"), Some(&2));
    assert_eq!(result.units_attempted, 2);
    assert_eq!(work, before);
    assert!(
        state.failed_anchor_keys.is_empty(),
        "a timeout is not the unit's"
    );
}

#[tokio::test(start_paused = true)]
async fn the_ladder_deadline_replaces_the_per_call_one() {
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(Silent), Arc::new(InMemoryBlobStore::new()));
    let mut model = model(Arc::new(Silent));
    model.deadline_for = Some(Arc::new(|seconds| Ok(seconds * 0.0)));
    let started = tokio::time::Instant::now();
    let result = cp::run_tier2_summarisation(
        &cx,
        &mut history(),
        &model,
        &mut CompactionState::default(),
        &tight(),
        &Tier2Options::default(),
        &CompactionStore::default(),
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.failures.get("timeout"), Some(&2));
    assert_eq!(started.elapsed(), Duration::ZERO);
    model.deadline_for = Some(Arc::new(|_| {
        Err(PortError::exception(
            [
                "builtins.ValueError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            "bad ladder",
        ))
    }));
    let result = cp::run_tier2_summarisation(
        &cx,
        &mut history(),
        &model,
        &mut CompactionState::default(),
        &tight(),
        &Tier2Options::default(),
        &CompactionStore::default(),
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.failures.get("transport"), Some(&2));
}

#[tokio::test]
async fn a_raising_recorder_ends_the_pass_with_nothing_committed() {
    let llm = Arc::new(InMemoryLLMProvider::new());
    let (cx, _drive) = ctx::harness::cx_with(llm.clone(), Arc::new(InMemoryBlobStore::new()));
    let mut model = model(llm.clone());
    model.record_request = Some(Arc::new(|_cx: &CallCx, _request: LLMRequest| {
        ready(Err(PortError::exception(
            [
                "builtins.RuntimeError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            "recorder down",
        )))
    }));
    let mut work = history();
    let before = work.clone();
    let mut state = CompactionState::default();
    let error = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model,
        &mut state,
        &tight(),
        &Tier2Options::default(),
        &CompactionStore::default(),
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(&error, CompactionError::Port(e) if e.raised().message() == "recorder down"));
    assert_eq!(work, before);
    assert!(state.summarised_turn_ids.is_empty());
    assert_eq!(llm.call_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_drive_cancels_the_batch() {
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(Silent), Arc::new(InMemoryBlobStore::new()));
    let scope = cx.scope().clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        scope.cancel().request();
    });
    let mut work = history();
    let before = work.clone();
    let error = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model(Arc::new(Silent)),
        &mut CompactionState::default(),
        &tight(),
        &Tier2Options::default(),
        &CompactionStore::default(),
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, CompactionError::Port(PortError::Cancelled(_))),
        "{error:?}"
    );
    assert_eq!(work, before);
}

#[tokio::test]
async fn the_fold_over_in_memory_adapters_tags_what_it_stands_for() {
    let llm = Arc::new(InMemoryLLMProvider::new());
    llm.queue_response(
        "## Progress\nTwo summaries and a steer.",
        StopReason::EndTurn,
        0,
        0,
    );
    let (cx, _drive) = ctx::harness::cx_with(llm.clone(), Arc::new(InMemoryBlobStore::new()));
    let rc = rc(json!({
        "compaction_keep_recent_turns": 1,
        "compaction_fold_min_messages": 2,
        "compaction_fold_min_tokens": 10,
        "compaction_fold_keep_operator_turns": 0,
    }));
    let summary = |n: usize| {
        let mut m = Message::text_message(
            MessageRole::User,
            format!(
                "<compacted-turn id='k{n}'>\n[Compacted context: 2 messages]\n## Progress\n{}\n</compacted-turn>",
                "done ".repeat(60)
            ),
        );
        m.metadata
            .insert(COMPACTION_SUMMARY_METADATA_KEY.into(), Value::Bool(true));
        Arc::new(m)
    };
    let mut work = vec![
        Arc::new(Message::text_message(MessageRole::User, "the task")),
        summary(1),
        summary(2),
        Arc::new(Message::text_message(
            MessageRole::User,
            "steer: keep port 8080",
        )),
        Arc::new(Message::text_message(MessageRole::Assistant, "ok")),
    ];
    let mut state = CompactionState::default();
    let result = cp::run_tier3_fold(
        &cx,
        &mut work,
        &model(llm.clone()),
        &mut state,
        &rc,
        &FoldOptions::default(),
        &CompactionStore::default(),
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.spans_folded, 1, "{result:?}");
    assert_eq!(result.messages_folded, 3);
    assert_eq!(work.len(), 3);
    assert_eq!(
        work[1].metadata.get(cp::COMPACTION_FOLD_METADATA_KEY),
        Some(&json!({"messages": 3, "operator_turns": 1}))
    );
}
