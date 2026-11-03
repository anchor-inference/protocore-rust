// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tier 1 resolves tool names with one walk over the transcript per pass,
//! however many outputs it masks (the reference's test counts the walks by
//! patching the module; the crate counts them itself). A binary of its own:
//! the walk counter is per process.

mod ctx;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, ToolResultBlock, ToolUseBlock,
};
use protocore::runtime::context::budgets::derive_budgets;
use protocore::runtime::context::compaction::{Tier1Options, run_tier1_truncation};
use protocore::runtime::result_eviction::tool_name_walks;
use protocore::tests_support::adapters::{InMemoryBlobStore, InMemoryLLMProvider};

const MESSAGES: usize = 8;
const BLOCKS_PER_MESSAGE: usize = 3;

#[tokio::test]
async fn tier1_walks_the_transcript_for_names_once_per_pass() {
    let mut history: Vec<Arc<Message>> = Vec::new();
    for m in 0..MESSAGES {
        let ids: Vec<String> = (0..BLOCKS_PER_MESSAGE)
            .map(|b| format!("c{m}_{b}"))
            .collect();
        history.push(Arc::new(Message::new(
            MessageRole::Assistant,
            ids.iter()
                .map(|id| {
                    ContentBlock::ToolUse(ToolUseBlock {
                        tool_call_id: id.clone(),
                        name: "Read".into(),
                        arguments_json: "{}".into(),
                    })
                })
                .collect(),
        )));
        history.push(Arc::new(Message::new(
            MessageRole::Tool,
            ids.iter()
                .map(|id| {
                    ContentBlock::ToolResult(ToolResultBlock::new(id.clone(), "X".repeat(6_000)))
                })
                .collect(),
        )));
    }
    let rc = LoopConstants {
        model_context_window: 4_096,
        ..LoopConstants::default()
    };
    let blobs = Arc::new(InMemoryBlobStore::new());
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(InMemoryLLMProvider::new()), blobs.clone());
    let before = tool_name_walks();
    let result = run_tier1_truncation(
        &cx,
        &mut history,
        blobs.as_ref(),
        "t1",
        &rc,
        derive_budgets(&rc).tool_result_truncation_threshold,
        &Tier1Options {
            keep_recent_turns: Some(0),
            ..Tier1Options::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        result.blob_refs_created.len(),
        MESSAGES * BLOCKS_PER_MESSAGE
    );
    assert_eq!(tool_name_walks() - before, 1);
}
