// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_with_turn_context` (`runtime/query.py:1781` @ 5e0f073): the host's
//! turn context appended to one request.
//!
//! The block is asked for per request and exists in that request only: it
//! is never written to the history, so the next request carries the next
//! one in its place and the prefix in front of it stays byte-identical. A
//! provider that raises costs the request its turn context, not the
//! request.

use std::sync::Arc;

use crate::contracts::turn_context::{TURN_CONTEXT_METADATA_KEY, TurnContextRequest};
use crate::contracts::types::{ContentBlock, Message, MessageRole, TextBlock};
use crate::ports::drive::CallCx;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::turn_policies::await_port;

/// The logger of `runtime/query.py` (`get_logger(__name__)`).
const LOGGER: &str = "protocore.runtime.query";

/// `messages` with the host's turn context appended, and how many messages
/// that added (0 or 1).
pub async fn with_turn_context(
    engine: &QueryEngine,
    cx: &CallCx,
    mut messages: Vec<Arc<Message>>,
) -> Result<(Vec<Arc<Message>>, i64), TurnError> {
    let config = engine.config();
    let Some(provider) = config.turn_context_provider.clone() else {
        return Ok((messages, 0));
    };
    let request = TurnContextRequest {
        tenant_id: config.tenant_id.clone(),
        run_id: config.run_id.clone(),
        session_id: config.session_id.clone(),
        turn_id: engine.turn_id(),
        model: engine.effective_model_name(),
    };
    let text = match await_port(cx, provider.turn_context(cx, request)).await {
        Ok(text) => text,
        // `except Exception`: a provider that raised costs the request its
        // turn context; a cancellation and an `UnbuiltError` go on.
        Err(error) => {
            let error = error.swallow_unless_unbuilt()?;
            tracing::warn!(
                target: LOGGER,
                "turn context provider failed for run={} (err={}); the request goes without it",
                config.run_id,
                error.raised().message(),
            );
            return Ok((messages, 0));
        }
    };
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Ok((messages, 0));
    };
    let mut block = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(text))],
    );
    block.metadata.insert(
        TURN_CONTEXT_METADATA_KEY.into(),
        serde_json::Value::Bool(true),
    );
    messages.push(Arc::new(block));
    Ok((messages, 1))
}
