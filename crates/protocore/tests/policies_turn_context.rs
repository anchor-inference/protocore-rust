// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_with_turn_context` (`runtime/query.py:1781`): the host's block is
//! appended to one request, never to the history, and a provider that
//! raises costs the request its block, not the request.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::rig;
use protocore::contracts::turn_context::{TURN_CONTEXT_METADATA_KEY, TurnContextRequest};
use protocore::contracts::types::{ContentBlock, Message, MessageRole, TextBlock};
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::policy::TurnContextProvider;
use protocore::ports::{PortError, PortFuture, ready};
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::turn_policies::turn_context::with_turn_context;

struct Provider(Result<Option<String>, &'static str>);

impl TurnContextProvider for Provider {
    fn turn_context<'a>(
        &'a self,
        _cx: &CallCx,
        _request: TurnContextRequest,
    ) -> PortFuture<'a, Option<String>> {
        ready(self.0.clone().map_err(|text| {
            PortError::exception(["builtins.TimeoutError", "builtins.Exception"], text)
        }))
    }
}

fn install(engine: &QueryEngine, provider: Provider) {
    let mut config = (*engine.config()).clone();
    config.turn_context_provider = Some(Arc::new(provider));
    engine.set_config(config);
}

fn user(text: &str) -> Arc<Message> {
    Arc::new(Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(text))],
    ))
}

async fn run(engine: &QueryEngine) -> Result<(Vec<Arc<Message>>, i64), String> {
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    with_turn_context(engine, &cx, vec![user("hi")])
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn without_a_provider_the_request_is_unchanged() {
    let rig = rig();
    let (messages, added) = run(&rig.engine).await.unwrap();
    assert_eq!((messages.len(), added), (1, 0));
}

#[tokio::test]
async fn the_block_ends_the_request_and_is_marked() {
    let rig = rig();
    install(&rig.engine, Provider(Ok(Some("it is noon".into()))));
    let (messages, added) = run(&rig.engine).await.unwrap();
    assert_eq!((messages.len(), added), (2, 1));
    let block = &messages[1];
    assert_eq!(block.role, MessageRole::User);
    assert_eq!(block.text(), "it is noon");
    assert_eq!(
        block.metadata.get(TURN_CONTEXT_METADATA_KEY),
        Some(&serde_json::Value::Bool(true))
    );
    assert!(
        rig.engine
            .history()
            .iter()
            .all(|m| m.metadata.get(TURN_CONTEXT_METADATA_KEY).is_none()),
        "the block is never written to the history"
    );
}

#[tokio::test]
async fn an_empty_or_blank_answer_adds_nothing() {
    for answer in [None, Some(String::new()), Some("  \n ".to_owned())] {
        let rig = rig();
        install(&rig.engine, Provider(Ok(answer)));
        let (messages, added) = run(&rig.engine).await.unwrap();
        assert_eq!((messages.len(), added), (1, 0));
    }
}

#[tokio::test]
async fn a_provider_that_raises_costs_the_request_its_block() {
    let rig = rig();
    install(&rig.engine, Provider(Err("the small model did not answer")));
    let (messages, added) = run(&rig.engine).await.unwrap();
    assert_eq!((messages.len(), added), (1, 0));
}
