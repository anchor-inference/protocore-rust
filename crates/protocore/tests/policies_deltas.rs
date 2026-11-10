// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_normalised_deltas` (`runtime/loop_strategies.py:933`): the plan stream as
//! `ProviderDelta`s whichever of the two item kinds the adapter streams.

#[path = "policies/fake_state.rs"]
pub mod fake_state;
#[path = "policies/log_capture.rs"]
pub mod log_capture;
#[path = "policies/rig.rs"]
pub mod rig;
#[path = "policies/support.rs"]
pub mod support;

use std::collections::VecDeque;

use protocore::contracts::llm::{LLMStreamEvent, ProviderDelta, ProviderDeltaKind};
use protocore::ports::drive::PortStream;
use protocore::ports::llm::StreamItem;
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::loop_strategies::NormalisedDeltas;
use rig::*;
use serde_json::{Value, json};

/// A stream of items that records whether it was closed.
struct Items {
    items: VecDeque<StreamItem>,
    error: Option<PortError>,
    closed: bool,
}

impl Items {
    fn new(items: Vec<StreamItem>) -> Self {
        Self {
            items: items.into(),
            error: None,
            closed: false,
        }
    }
}

impl PortStream<StreamItem> for Items {
    fn next<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, Option<StreamItem>> {
        if let Some(item) = self.items.pop_front() {
            return ready(Ok(Some(item)));
        }
        match self.error.take() {
            Some(error) => ready(Err(error)),
            None => ready(Ok(None)),
        }
    }

    fn aclose<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, ()> {
        self.closed = true;
        ready(Ok(()))
    }
}

fn delta(content: &str) -> StreamItem {
    let mut d = ProviderDelta::new(ProviderDeltaKind::Text);
    d.content = Some(content.to_owned());
    StreamItem::Delta(d)
}

fn event(name: &str, payload: Value) -> StreamItem {
    StreamItem::Event(LLMStreamEvent {
        name: name.to_owned(),
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

/// The bridge of the tests: a text delta per `content_block_delta`, nothing
/// for any other event (the bridge proper is the stream area's).
fn bridge(event: &LLMStreamEvent) -> Option<ProviderDelta> {
    if event.name != "content_block_delta" {
        return None;
    }
    let mut d = ProviderDelta::new(ProviderDeltaKind::Text);
    d.content = event
        .payload
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(d)
}

fn drain(upstream: &mut Items) -> Result<Vec<String>, PortError> {
    let rig = Rig::new();
    let mut normalised = NormalisedDeltas::new(upstream, bridge);
    let mut seen = Vec::new();
    while let Some(d) = block_on(normalised.next(&rig.cx))? {
        seen.push(d.content.unwrap_or_default());
    }
    Ok(seen)
}

#[test]
fn a_stream_that_opens_with_deltas_passes_them_and_drops_events() {
    let mut up = Items::new(vec![
        delta("a"),
        event("content_block_delta", json!({"text": "dropped"})),
        delta("b"),
    ]);
    assert_eq!(drain(&mut up).unwrap(), ["a", "b"]);
}

#[test]
fn a_stream_that_opens_with_events_bridges_them_and_drops_deltas() {
    let mut up = Items::new(vec![
        event("message_start", json!({})),
        event("content_block_delta", json!({"text": "a"})),
        delta("dropped"),
        event("content_block_delta", json!({"text": "b"})),
    ]);
    assert_eq!(drain(&mut up).unwrap(), ["a", "b"]);
}

#[test]
fn an_empty_stream_is_empty() {
    assert!(drain(&mut Items::new(Vec::new())).unwrap().is_empty());
}

#[test]
fn a_stream_is_read_only_as_far_as_it_is_asked() {
    let rig = Rig::new();
    let mut up = Items::new(vec![delta("a"), delta("b")]);
    let mut normalised = NormalisedDeltas::new(&mut up, bridge);
    let first = block_on(normalised.next(&rig.cx)).unwrap().unwrap();
    assert_eq!(first.content.as_deref(), Some("a"));
    assert_eq!(up.items.len(), 1);
}

#[test]
fn the_error_of_the_upstream_surfaces_after_the_items() {
    let mut up = Items::new(vec![delta("a")]);
    up.error = Some(PortError::exception(["builtins.RuntimeError"], "boom"));
    let rig = Rig::new();
    let mut normalised = NormalisedDeltas::new(&mut up, bridge);
    assert!(block_on(normalised.next(&rig.cx)).unwrap().is_some());
    assert!(block_on(normalised.next(&rig.cx)).is_err());
}

#[test]
fn closing_closes_the_upstream_and_ends_the_stream() {
    let rig = Rig::new();
    let mut up = Items::new(vec![delta("a"), delta("b")]);
    let mut normalised = NormalisedDeltas::new(&mut up, bridge);
    block_on(normalised.aclose(&rig.cx)).unwrap();
    assert!(block_on(normalised.next(&rig.cx)).unwrap().is_none());
    assert!(up.closed);
}
