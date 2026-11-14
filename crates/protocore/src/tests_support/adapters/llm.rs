// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The scripted model provider (`tests_support/adapters.py:130-427`).
//!
//! [`InMemoryLLMProvider`] answers from three queues, in the order the
//! reference's `stream_with_tools` reads them: a scripted stream (emitted
//! verbatim), the endless default tool call, then a queued response (or a
//! blank one). The provider is shared: clones are the same provider, so a
//! stream it hands out keeps reading the queues it came from.
//!
//! The reference's `stream_with_tools` is an async generator: nothing it does
//! happens before the first `__anext__`. [`InMemoryLLMProvider::open_stream`]
//! is that first step - it records the call and decides the events - and both
//! the native stream and the binding's call it there.

use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::llm::{LLMRequest, LLMResponse, LLMResponseUsage, LLMStreamEvent};
use crate::contracts::types::{ContentBlock, Message, MessageRole, StopReason, TextBlock};
use crate::exec::lock::{Level, LevelLock};
use crate::json_utils::encode::{DumpOptions, dumps_serde};
use crate::ports::drive::{CallCx, PortStream};
use crate::ports::llm::{LlmProvider, ProviderStream, StreamItem};
use crate::ports::{HostValue, PortError, PortFuture, ready};

/// `tool_call_id_prefix` of `set_default_tool_call` when none is given.
pub const DEFAULT_TOOL_CALL_ID_PREFIX: &str = "toolu_loop";

/// The characters one token stands for in the provider's estimate
/// (`count_tokens`: "1 token per ~4 chars heuristic").
pub const CHARS_PER_TOKEN: usize = 4;

/// A request the provider received: the crate's own value, or the object a
/// host passed (kept as it was given, so a host reads back what it sent).
#[derive(Clone, Debug)]
pub enum RecordedCall {
    Native(Arc<LLMRequest>),
    Host(HostValue),
}

/// The endless tool call of `set_default_tool_call`.
#[derive(Clone, Debug, PartialEq)]
pub struct DefaultToolCall {
    pub tool_name: String,
    pub tool_input: Map<String, Value>,
    pub tool_call_id_prefix: String,
}

#[derive(Default)]
struct LlmState {
    queue: VecDeque<LLMResponse>,
    scripted: VecDeque<Vec<LLMStreamEvent>>,
    default_tool_call: Option<DefaultToolCall>,
    calls: Vec<RecordedCall>,
}

/// `InMemoryLLMProvider` (`tests_support/adapters.py:130`).
#[derive(Clone)]
pub struct InMemoryLLMProvider {
    state: Arc<LevelLock<LlmState>>,
}

impl Default for InMemoryLLMProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for InMemoryLLMProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InMemoryLLMProvider")
            .finish_non_exhaustive()
    }
}

fn event(name: &str, payload: Map<String, Value>) -> LLMStreamEvent {
    LLMStreamEvent {
        name: name.to_owned(),
        payload,
    }
}

fn payload<const N: usize>(items: [(&str, Value); N]) -> Map<String, Value> {
    items
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// `json.dumps(args)`.
fn json_dumps(args: &Map<String, Value>) -> String {
    dumps_serde(&Value::Object(args.clone()), DumpOptions::default())
}

/// `content_block_start` / `content_block_delta` / `content_block_stop` of a
/// text prefix (`:206-216`, `:282-292`).
fn text_prefix_events(text_prefix: &str, stream: &mut Vec<LLMStreamEvent>) {
    if text_prefix.is_empty() {
        return;
    }
    stream.push(event(
        "content_block_start",
        payload([("kind", Value::from("text"))]),
    ));
    stream.push(event(
        "content_block_delta",
        payload([
            ("text", Value::from(text_prefix)),
            ("kind", Value::from("text")),
        ]),
    ));
    stream.push(event("content_block_stop", Map::new()));
}

/// The three events of one tool call (`:218-235`).
fn tool_call_events(
    tool_call_id: &str,
    tool_name: &str,
    args: &Map<String, Value>,
    stream: &mut Vec<LLMStreamEvent>,
) {
    stream.push(event(
        "tool_use_start",
        payload([
            ("tool_call_id", Value::from(tool_call_id)),
            ("tool_name", Value::from(tool_name)),
        ]),
    ));
    stream.push(event(
        "tool_use_input_delta",
        payload([
            ("tool_call_id", Value::from(tool_call_id)),
            ("partial_input_json", Value::from(json_dumps(args))),
        ]),
    ));
    stream.push(event(
        "tool_use_stop",
        payload([
            ("tool_call_id", Value::from(tool_call_id)),
            ("final_input", Value::Object(args.clone())),
        ]),
    ));
}

fn message_stop(stop_reason: StopReason) -> LLMStreamEvent {
    event(
        "message_stop",
        payload([("stop_reason", Value::from(stop_reason.as_str()))]),
    )
}

/// The blank answer of an empty queue.
fn blank_response() -> LLMResponse {
    LLMResponse {
        message: Message::new(MessageRole::Assistant, Vec::new()),
        stop_reason: StopReason::EndTurn,
        usage: LLMResponseUsage::default(),
    }
}

impl InMemoryLLMProvider {
    pub fn new() -> Self {
        Self {
            state: Arc::new(LevelLock::with_default(Level::Cell)),
        }
    }

    /// Whether two handles are the same provider.
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    /// `calls` (`:150`): every request received, in order.
    pub fn calls(&self) -> Vec<RecordedCall> {
        self.state.with(|state| state.calls.clone())
    }

    /// How many requests the provider received.
    pub fn call_count(&self) -> usize {
        self.state.with(|state| state.calls.len())
    }

    /// `queue_response` (`:154`).
    pub fn queue_response(
        &self,
        text: &str,
        stop_reason: StopReason,
        input_tokens: i64,
        output_tokens: i64,
    ) {
        let content_blocks = if text.is_empty() {
            Vec::new()
        } else {
            vec![ContentBlock::Text(TextBlock::new(text))]
        };
        let response = LLMResponse {
            message: Message::new(MessageRole::Assistant, content_blocks),
            stop_reason,
            usage: LLMResponseUsage {
                input_tokens,
                output_tokens,
                ..LLMResponseUsage::default()
            },
        };
        self.queue_llm_response(response);
    }

    /// Put a whole response on the queue (`self._queue.append`).
    pub fn queue_llm_response(&self, response: LLMResponse) {
        self.state.with(|state| state.queue.push_back(response));
    }

    /// `queue_tool_call_response` (`:178`).
    pub fn queue_tool_call_response(
        &self,
        tool_call_id: &str,
        tool_name: &str,
        tool_input: Option<&Map<String, Value>>,
        text_prefix: &str,
        usage_input_tokens: i64,
    ) {
        let empty = Map::new();
        let args = tool_input.unwrap_or(&empty);
        let mut stream = vec![event("message_start", Map::new())];
        text_prefix_events(text_prefix, &mut stream);
        tool_call_events(tool_call_id, tool_name, args, &mut stream);
        if usage_input_tokens > 0 {
            stream.push(event(
                "usage",
                payload([("input_tokens", Value::from(usage_input_tokens))]),
            ));
        }
        stream.push(message_stop(StopReason::ToolUse));
        self.queue_scripted_stream(stream);
    }

    /// `queue_scripted_stream` (`:248`).
    pub fn queue_scripted_stream(&self, events: Vec<LLMStreamEvent>) {
        self.state.with(|state| state.scripted.push_back(events));
    }

    /// `queue_multi_tool_call_response` (`:259`).
    pub fn queue_multi_tool_call_response(
        &self,
        tool_calls: &[(String, String, Map<String, Value>)],
        text_prefix: &str,
    ) {
        let mut stream = vec![event("message_start", Map::new())];
        text_prefix_events(text_prefix, &mut stream);
        for (tool_call_id, tool_name, args) in tool_calls {
            tool_call_events(tool_call_id, tool_name, args, &mut stream);
        }
        stream.push(message_stop(StopReason::ToolUse));
        self.queue_scripted_stream(stream);
    }

    /// `set_default_tool_call` (`:315`).
    pub fn set_default_tool_call(&self, call: DefaultToolCall) {
        self.state
            .with(|state| state.default_tool_call = Some(call));
    }

    /// The endless tool call, if one is set.
    pub fn default_tool_call(&self) -> Option<DefaultToolCall> {
        self.state.with(|state| state.default_tool_call.clone())
    }

    /// Turn the endless tool call off (`_default_tool_call_stream = None`).
    pub fn clear_default_tool_call(&self) {
        self.state.with(|state| state.default_tool_call = None);
    }

    /// The scripted streams waiting, in order (`_scripted_streams`).
    pub fn scripted_streams(&self) -> Vec<Vec<LLMStreamEvent>> {
        self.state
            .with(|state| state.scripted.iter().cloned().collect())
    }

    /// Edit the scripted streams in place (the reference's tests append to
    /// `_scripted_streams` directly).
    pub fn with_scripted_streams<R>(
        &self,
        edit: impl FnOnce(&mut VecDeque<Vec<LLMStreamEvent>>) -> R,
    ) -> R {
        self.state.with(|state| edit(&mut state.scripted))
    }

    /// The responses waiting, in order (`_queue`).
    pub fn queued_responses(&self) -> Vec<LLMResponse> {
        self.state
            .with(|state| state.queue.iter().cloned().collect())
    }

    /// The first step of `stream_with_tools` (`:336-396`): record the call
    /// and decide every event of the stream.
    pub fn open_stream(&self, call: RecordedCall) -> Vec<LLMStreamEvent> {
        enum Source {
            Scripted(Vec<LLMStreamEvent>),
            Default(DefaultToolCall, usize),
            Response(Option<LLMResponse>),
        }
        let source = self.state.with(|state| {
            state.calls.push(call);
            if let Some(scripted) = state.scripted.pop_front() {
                return Source::Scripted(scripted);
            }
            if let Some(default) = &state.default_tool_call {
                return Source::Default(default.clone(), state.calls.len());
            }
            Source::Response(state.queue.pop_front())
        });
        match source {
            Source::Scripted(events) => events,
            Source::Default(default, call_idx) => {
                let tool_call_id = format!("{}_{call_idx}", default.tool_call_id_prefix);
                let mut stream = vec![event("message_start", Map::new())];
                tool_call_events(
                    &tool_call_id,
                    &default.tool_name,
                    &default.tool_input,
                    &mut stream,
                );
                stream.push(message_stop(StopReason::ToolUse));
                stream
            }
            Source::Response(response) => {
                let response = response.unwrap_or_else(blank_response);
                let mut stream = vec![event("message_start", Map::new())];
                for block in &response.message.content_blocks {
                    if let ContentBlock::Text(block) = block {
                        stream.push(event(
                            "content_block_start",
                            payload([("kind", Value::from("text"))]),
                        ));
                        stream.push(event(
                            "content_block_delta",
                            payload([("text", Value::from(block.text.as_str()))]),
                        ));
                        stream.push(event("content_block_stop", Map::new()));
                    }
                }
                stream.push(message_stop(response.stop_reason));
                stream
            }
        }
    }

    /// `complete_structured` / `complete_text` (`:398-418`): record the call
    /// and answer with the next queued response, or a blank one.
    pub fn complete(&self, call: RecordedCall) -> LLMResponse {
        self.state
            .with(|state| {
                state.calls.push(call);
                state.queue.pop_front()
            })
            .unwrap_or_else(blank_response)
    }

    /// `count_tokens` (`:420`): a quarter of the characters, at least one for
    /// any text.
    pub fn count_tokens(text: &str) -> i64 {
        if text.is_empty() {
            return 0;
        }
        let chars = text.chars().count() / CHARS_PER_TOKEN;
        i64::try_from(chars.max(1)).unwrap_or(i64::MAX)
    }
}

/// The stream `stream_with_tools` returns: nothing happens before the first
/// item is asked for.
struct ScriptedStream {
    provider: InMemoryLLMProvider,
    request: Option<Arc<LLMRequest>>,
    events: VecDeque<LLMStreamEvent>,
    closed: bool,
}

impl PortStream<StreamItem> for ScriptedStream {
    fn next<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, Option<StreamItem>> {
        if self.closed {
            return ready(Ok(None));
        }
        if let Some(request) = self.request.take() {
            self.events = self
                .provider
                .open_stream(RecordedCall::Native(request))
                .into();
        }
        let item = self.events.pop_front().map(StreamItem::Event);
        if item.is_none() {
            self.closed = true;
        }
        ready(Ok(item))
    }

    fn aclose<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, ()> {
        self.closed = true;
        self.request = None;
        self.events.clear();
        ready(Ok(()))
    }
}

impl LlmProvider for InMemoryLLMProvider {
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        self.stream_with_tools_shared(cx, Arc::new(request))
    }

    fn stream_with_tools_shared<'a>(
        &'a self,
        _cx: &CallCx,
        request: Arc<LLMRequest>,
    ) -> PortFuture<'a, ProviderStream> {
        let stream: ProviderStream = Box::new(ScriptedStream {
            provider: self.clone(),
            request: Some(request),
            events: VecDeque::new(),
            closed: false,
        });
        ready(Ok(stream))
    }

    fn complete_structured<'a>(
        &'a self,
        _cx: &CallCx,
        request: LLMRequest,
        _response_schema: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        ready(Ok(self.complete(RecordedCall::Native(Arc::new(request)))))
    }

    fn complete_text<'a>(
        &'a self,
        _cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        ready(Ok(self.complete(RecordedCall::Native(Arc::new(request)))))
    }

    fn count_tokens(
        &self,
        _cx: &CallCx,
        text: &str,
        _model: Option<&str>,
    ) -> Result<i64, PortError> {
        Ok(Self::count_tokens(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(events: &[LLMStreamEvent]) -> Vec<&str> {
        events.iter().map(|event| event.name.as_str()).collect()
    }

    fn request() -> RecordedCall {
        RecordedCall::Native(Arc::new(LLMRequest::new("m", Vec::new())))
    }

    #[test]
    fn a_queued_text_response_streams_as_one_text_block() {
        let llm = InMemoryLLMProvider::new();
        llm.queue_response("hi", StopReason::EndTurn, 0, 0);
        let events = llm.open_stream(request());
        assert_eq!(
            names(&events),
            [
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "message_stop"
            ]
        );
        assert_eq!(events[2].payload["text"], "hi");
        assert_eq!(events[4].payload["stop_reason"], "end_turn");
        assert_eq!(llm.call_count(), 1);
    }

    #[test]
    fn an_empty_queue_streams_the_minimal_sequence() {
        let llm = InMemoryLLMProvider::new();
        assert_eq!(
            names(&llm.open_stream(request())),
            ["message_start", "message_stop"]
        );
    }

    #[test]
    fn scripted_streams_come_first_then_the_default_tool_call() {
        let llm = InMemoryLLMProvider::new();
        llm.queue_response("later", StopReason::EndTurn, 0, 0);
        llm.set_default_tool_call(DefaultToolCall {
            tool_name: "Loop".into(),
            tool_input: Map::new(),
            tool_call_id_prefix: DEFAULT_TOOL_CALL_ID_PREFIX.into(),
        });
        let mut args = Map::new();
        args.insert("path".into(), Value::from("a é"));
        llm.queue_tool_call_response("toolu_1", "Read", Some(&args), "Let me look.", 7);
        let first = llm.open_stream(request());
        assert_eq!(
            names(&first),
            [
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "tool_use_start",
                "tool_use_input_delta",
                "tool_use_stop",
                "usage",
                "message_stop"
            ]
        );
        assert_eq!(
            first[5].payload["partial_input_json"],
            "{\"path\": \"a \\u00e9\"}"
        );
        let second = llm.open_stream(request());
        assert_eq!(second[1].payload["tool_call_id"], "toolu_loop_2");
        assert_eq!(second[4].payload["stop_reason"], "tool_use");
        // The queued response waits behind the endless call.
        assert_eq!(llm.queued_responses().len(), 1);
    }

    #[test]
    fn completions_pop_the_queue_or_answer_blank() {
        let llm = InMemoryLLMProvider::new();
        llm.queue_response("x", StopReason::MaxTokens, 3, 4);
        let first = llm.complete(request());
        assert_eq!(first.stop_reason, StopReason::MaxTokens);
        assert_eq!(first.usage.output_tokens, 4);
        let second = llm.complete(request());
        assert!(second.message.content_blocks.is_empty());
        assert_eq!(llm.call_count(), 2);
    }

    #[test]
    fn count_tokens_is_a_quarter_of_the_characters() {
        assert_eq!(InMemoryLLMProvider::count_tokens(""), 0);
        assert_eq!(InMemoryLLMProvider::count_tokens("abc"), 1);
        assert_eq!(InMemoryLLMProvider::count_tokens("ééééé ééé"), 2);
    }
}
