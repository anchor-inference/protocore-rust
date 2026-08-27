// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-memory implementations of the provider and blob-store contracts.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Mutex;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::contracts::blob::{BlobNotFoundError, BlobStoreError, IBlobStore};
use crate::contracts::llm::{
    ILLMProvider, LLMError, LLMRequest, LLMResponse, LLMResponseUsage, LLMStreamEvent,
};
use crate::contracts::types::{BlobMetadata, ContentBlock, Message, MessageRole, StopReason};

/// The separators the reference implementation's JSON encoder writes by
/// default, so a scripted tool call carries the same argument bytes here.
struct DefaultSeparators;

impl serde_json::ser::Formatter for DefaultSeparators {
    fn begin_object_key<W>(&mut self, writer: &mut W, first: bool) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        if first { Ok(()) } else { writer.write_all(b", ") }
    }

    fn begin_object_value<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        writer.write_all(b": ")
    }

    fn begin_array_value<W>(&mut self, writer: &mut W, first: bool) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        if first { Ok(()) } else { writer.write_all(b", ") }
    }
}

/// Encode a value the way the reference implementation's default encoder does.
pub fn default_separator_json(value: &Value) -> String {
    let mut buffer = Vec::new();
    let mut encoder = serde_json::Serializer::with_formatter(&mut buffer, DefaultSeparators);
    if value.serialize(&mut encoder).is_err() {
        return String::from("null");
    }
    String::from_utf8(buffer).unwrap_or_else(|_| String::from("null"))
}

fn assistant_text(text: &str) -> Message {
    Message {
        role: MessageRole::Assistant,
        content_blocks: if text.is_empty() {
            Vec::new()
        } else {
            vec![ContentBlock::text_block(text)]
        },
        reasoning_content: None,
        created_at: crate::contracts::types::utc_now(),
        metadata: HashMap::new(),
    }
}

fn stream_event(name: &str, payload: Vec<(&str, Value)>) -> LLMStreamEvent {
    LLMStreamEvent {
        name: name.to_string(),
        payload: payload
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    }
}

#[derive(Debug, Clone)]
struct DefaultToolCall {
    tool_name: String,
    tool_input: Value,
    tool_call_id_prefix: String,
}

#[derive(Debug, Default)]
struct ProviderState {
    queue: VecDeque<LLMResponse>,
    /// Each entry is a list of stream events to emit verbatim.
    scripted_streams: VecDeque<Vec<LLMStreamEvent>>,
    default_tool_call: Option<DefaultToolCall>,
    calls: Vec<LLMRequest>,
}

/// Scripted provider responses for tests.
///
/// Queue responses with [`InMemoryLLMProvider::queue_response`]; each stream
/// pops the next queued response and emits a minimal event sequence ending in
/// `message_stop`. Use
/// [`InMemoryLLMProvider::queue_tool_call_response`] to script a tool-use turn.
#[derive(Debug, Default)]
pub struct InMemoryLLMProvider {
    state: Mutex<ProviderState>,
}

impl InMemoryLLMProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// A read-only view of every request received, for assertions.
    pub fn calls(&self) -> Vec<LLMRequest> {
        self.state.lock().expect("provider state").calls.clone()
    }

    pub fn call_count(&self) -> usize {
        self.state.lock().expect("provider state").calls.len()
    }

    /// Enqueue a scripted response.
    pub fn queue_response(
        &self,
        text: &str,
        stop_reason: StopReason,
        input_tokens: i64,
        output_tokens: i64,
    ) {
        self.state
            .lock()
            .expect("provider state")
            .queue
            .push_back(LLMResponse {
                message: assistant_text(text),
                stop_reason,
                usage: LLMResponseUsage {
                    input_tokens,
                    output_tokens,
                    ..Default::default()
                },
            });
    }

    /// Enqueue a scripted tool-use stream.
    ///
    /// Emits `message_start`, an optional text block, `tool_use_start`,
    /// `tool_use_input_delta`, `tool_use_stop`, an optional `usage` event, then
    /// `message_stop` with a tool-use stop reason.
    ///
    /// `usage_input_tokens`, when positive, injects the `usage` event carrying
    /// the provider-reported prompt size, so a test can drive the real
    /// observed-prompt-tokens path the compaction gate floors on.
    pub fn queue_tool_call_response(
        &self,
        tool_call_id: &str,
        tool_name: &str,
        tool_input: Option<Value>,
        text_prefix: &str,
        usage_input_tokens: i64,
    ) {
        let args = tool_input.unwrap_or_else(|| Value::Object(Default::default()));
        let args_json = default_separator_json(&args);
        let mut stream: Vec<LLMStreamEvent> = vec![stream_event("message_start", vec![])];
        if !text_prefix.is_empty() {
            stream.push(stream_event(
                "content_block_start",
                vec![("kind", Value::from("text"))],
            ));
            stream.push(stream_event(
                "content_block_delta",
                vec![
                    ("text", Value::from(text_prefix)),
                    ("kind", Value::from("text")),
                ],
            ));
            stream.push(stream_event("content_block_stop", vec![]));
        }
        stream.push(stream_event(
            "tool_use_start",
            vec![
                ("tool_call_id", Value::from(tool_call_id)),
                ("tool_name", Value::from(tool_name)),
            ],
        ));
        stream.push(stream_event(
            "tool_use_input_delta",
            vec![
                ("tool_call_id", Value::from(tool_call_id)),
                ("partial_input_json", Value::from(args_json)),
            ],
        ));
        stream.push(stream_event(
            "tool_use_stop",
            vec![
                ("tool_call_id", Value::from(tool_call_id)),
                ("final_input", args),
            ],
        ));
        if usage_input_tokens > 0 {
            stream.push(stream_event(
                "usage",
                vec![("input_tokens", Value::from(usage_input_tokens))],
            ));
        }
        stream.push(stream_event(
            "message_stop",
            vec![("stop_reason", Value::from("tool_use"))],
        ));
        self.state
            .lock()
            .expect("provider state")
            .scripted_streams
            .push_back(stream);
    }

    /// Configure a default tool-use stream returned without end.
    ///
    /// Used to exercise endless-tool-call termination guards. Every stream
    /// allocates a fresh tool call id from the call counter, so ids never
    /// collide.
    pub fn set_default_tool_call(
        &self,
        tool_name: &str,
        tool_input: Option<Value>,
        tool_call_id_prefix: &str,
    ) {
        self.state.lock().expect("provider state").default_tool_call = Some(DefaultToolCall {
            tool_name: tool_name.to_string(),
            tool_input: tool_input.unwrap_or_else(|| Value::Object(Default::default())),
            tool_call_id_prefix: tool_call_id_prefix.to_string(),
        });
    }

    /// The event sequence one streaming call emits, start to finish.
    pub fn stream_with_tools(&self, request: LLMRequest) -> Vec<LLMStreamEvent> {
        let mut state = self.state.lock().expect("provider state");
        state.calls.push(request);

        // Scripted tool-call streams take priority.
        if let Some(scripted) = state.scripted_streams.pop_front() {
            return scripted;
        }

        // The endless default tool-use stream.
        if let Some(default) = state.default_tool_call.clone() {
            let call_idx = state.calls.len();
            let tool_call_id = format!("{}_{}", default.tool_call_id_prefix, call_idx);
            let args_json = default_separator_json(&default.tool_input);
            return vec![
                stream_event("message_start", vec![]),
                stream_event(
                    "tool_use_start",
                    vec![
                        ("tool_call_id", Value::from(tool_call_id.clone())),
                        ("tool_name", Value::from(default.tool_name)),
                    ],
                ),
                stream_event(
                    "tool_use_input_delta",
                    vec![
                        ("tool_call_id", Value::from(tool_call_id.clone())),
                        ("partial_input_json", Value::from(args_json)),
                    ],
                ),
                stream_event(
                    "tool_use_stop",
                    vec![
                        ("tool_call_id", Value::from(tool_call_id)),
                        ("final_input", default.tool_input),
                    ],
                ),
                stream_event(
                    "message_stop",
                    vec![("stop_reason", Value::from("tool_use"))],
                ),
            ];
        }

        // The fallback text response.
        let response = state.queue.pop_front().unwrap_or_else(|| LLMResponse {
            message: assistant_text(""),
            stop_reason: StopReason::EndTurn,
            usage: LLMResponseUsage::default(),
        });

        let mut events = vec![stream_event("message_start", vec![])];
        for block in &response.message.content_blocks {
            if let ContentBlock::Text { text, .. } = block {
                events.push(stream_event(
                    "content_block_start",
                    vec![("kind", Value::from("text"))],
                ));
                events.push(stream_event(
                    "content_block_delta",
                    vec![("text", Value::from(text.clone()))],
                ));
                events.push(stream_event("content_block_stop", vec![]));
            }
        }
        events.push(stream_event(
            "message_stop",
            vec![(
                "stop_reason",
                Value::from(stop_reason_value(response.stop_reason)),
            )],
        ));
        events
    }

    fn pop_response(&self, request: LLMRequest) -> LLMResponse {
        let mut state = self.state.lock().expect("provider state");
        state.calls.push(request);
        state.queue.pop_front().unwrap_or_else(|| LLMResponse {
            message: assistant_text(""),
            stop_reason: StopReason::EndTurn,
            usage: LLMResponseUsage::default(),
        })
    }
}

fn stop_reason_value(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxTurns => "max_turns",
        StopReason::StopSequence => "stop_sequence",
        StopReason::Error => "error",
        StopReason::Cancelled => "cancelled",
    }
}

#[async_trait::async_trait]
impl ILLMProvider for InMemoryLLMProvider {
    async fn complete_structured(
        &self,
        request: LLMRequest,
        _response_schema: Value,
    ) -> Result<LLMResponse, LLMError> {
        Ok(self.pop_response(request))
    }

    async fn complete_text(&self, request: LLMRequest) -> Result<LLMResponse, LLMError> {
        Ok(self.pop_response(request))
    }

    fn count_tokens(&self, text: &str, _model: Option<&str>) -> i64 {
        // A fixture-only heuristic of roughly four characters per token.
        if text.is_empty() {
            0
        } else {
            (text.len() as i64 / 4).max(1)
        }
    }
}

/// A blob store backed by a map from tenant and ref to bytes.
#[derive(Debug, Default)]
pub struct InMemoryBlobStore {
    store: Mutex<IndexMap<(String, String), (Vec<u8>, BlobMetadata)>>,
}

/// The chunk size [`InMemoryBlobStore::get_stream`] yields, for stream-shape
/// fidelity with a real store.
pub const BLOB_STREAM_CHUNK_SIZE: usize = 64 * 1024;

impl InMemoryBlobStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read a blob back in chunks, the way a real store streams it.
    pub fn get_chunks(&self, tenant_id: &str, r#ref: &str) -> Result<Vec<Vec<u8>>, BlobNotFoundError> {
        let content = self.get_bytes(tenant_id, r#ref)?;
        Ok(content
            .chunks(BLOB_STREAM_CHUNK_SIZE)
            .map(<[u8]>::to_vec)
            .collect())
    }

    fn get_bytes(&self, tenant_id: &str, r#ref: &str) -> Result<Vec<u8>, BlobNotFoundError> {
        self.store
            .lock()
            .expect("blob store")
            .get(&(tenant_id.to_string(), r#ref.to_string()))
            .map(|(content, _)| content.clone())
            .ok_or_else(|| BlobNotFoundError(r#ref.to_string()))
    }
}

#[async_trait::async_trait]
impl IBlobStore for InMemoryBlobStore {
    async fn put(
        &self,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<HashMap<String, Value>>,
    ) -> Result<BlobMetadata, BlobStoreError> {
        let sha = format!("{:x}", Sha256::digest(&content));
        let blob_ref = format!("{tenant_id}/{sha}");
        let md = BlobMetadata {
            blob_ref: blob_ref.clone(),
            tenant_id: tenant_id.to_string(),
            content_type: content_type.to_string(),
            size_bytes: content.len() as i64,
            sha256: sha,
            created_at: crate::contracts::types::utc_now(),
            metadata: metadata.unwrap_or_default(),
        };
        self.store
            .lock()
            .expect("blob store")
            .insert((tenant_id.to_string(), blob_ref), (content, md.clone()));
        Ok(md)
    }

    async fn get(&self, tenant_id: &str, r#ref: &str) -> Result<Vec<u8>, BlobNotFoundError> {
        self.get_bytes(tenant_id, r#ref)
    }

    async fn head(&self, tenant_id: &str, r#ref: &str) -> Result<BlobMetadata, BlobNotFoundError> {
        self.store
            .lock()
            .expect("blob store")
            .get(&(tenant_id.to_string(), r#ref.to_string()))
            .map(|(_, md)| md.clone())
            .ok_or_else(|| BlobNotFoundError(r#ref.to_string()))
    }

    async fn exists(&self, tenant_id: &str, r#ref: &str) -> Result<bool, BlobStoreError> {
        Ok(self
            .store
            .lock()
            .expect("blob store")
            .contains_key(&(tenant_id.to_string(), r#ref.to_string())))
    }

    async fn delete(&self, tenant_id: &str, r#ref: &str) -> Result<bool, BlobStoreError> {
        Ok(self
            .store
            .lock()
            .expect("blob store")
            .shift_remove(&(tenant_id.to_string(), r#ref.to_string()))
            .is_some())
    }

    async fn list_prefix(
        &self,
        tenant_id: &str,
        prefix: &str,
        limit: i64,
    ) -> Result<Vec<BlobMetadata>, BlobStoreError> {
        let store = self.store.lock().expect("blob store");
        let results: Vec<BlobMetadata> = store
            .iter()
            .filter(|((tenant, blob_ref), _)| tenant == tenant_id && blob_ref.starts_with(prefix))
            .map(|(_, (_, md))| md.clone())
            .take(limit.max(0) as usize)
            .collect();
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn arguments_are_encoded_with_the_reference_separators() {
        let value = serde_json::json!({"path": "f0", "lines": [1, 2]});
        assert_eq!(
            default_separator_json(&value),
            "{\"path\": \"f0\", \"lines\": [1, 2]}"
        );
    }

    #[test]
    fn a_queued_response_streams_one_text_block_and_a_stop() {
        let provider = InMemoryLLMProvider::new();
        provider.queue_response("hello", StopReason::EndTurn, 0, 0);
        let request = LLMRequest {
            model: "mock".into(),
            messages: Vec::new(),
            tools: Vec::new(),
            max_tokens: 16,
            temperature: 0.0,
            extra: HashMap::new(),
            observability: None,
        };
        let events = provider.stream_with_tools(request);
        let names: Vec<&str> = events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "message_stop",
            ]
        );
        assert_eq!(provider.call_count(), 1);
    }

    #[test]
    fn a_scripted_tool_call_carries_its_arguments_and_usage() {
        let provider = InMemoryLLMProvider::new();
        provider.queue_tool_call_response(
            "t0",
            "Ping",
            Some(serde_json::json!({"path": "f0"})),
            "",
            147_892,
        );
        let request = LLMRequest {
            model: "mock".into(),
            messages: Vec::new(),
            tools: Vec::new(),
            max_tokens: 16,
            temperature: 0.0,
            extra: HashMap::new(),
            observability: None,
        };
        let events = provider.stream_with_tools(request);
        let usage = events
            .iter()
            .find(|e| e.name == "usage")
            .expect("usage event");
        assert_eq!(usage.payload["input_tokens"], Value::from(147_892));
        let delta = events
            .iter()
            .find(|e| e.name == "tool_use_input_delta")
            .expect("delta");
        assert_eq!(
            delta.payload["partial_input_json"],
            Value::from("{\"path\": \"f0\"}")
        );
    }

    #[test]
    fn a_stored_blob_is_content_addressed_and_readable_back() {
        let store = InMemoryBlobStore::new();
        let md = block_on(store.put("t", b"payload".to_vec(), "text/plain", None)).expect("put");
        assert!(md.blob_ref.starts_with("t/"));
        assert_eq!(md.size_bytes, 7);
        assert_eq!(
            block_on(store.get("t", &md.blob_ref)).expect("get"),
            b"payload".to_vec()
        );
        assert!(block_on(store.exists("t", &md.blob_ref)).expect("exists"));
        assert!(block_on(store.get("other", &md.blob_ref)).is_err());
        assert_eq!(
            block_on(store.list_prefix("t", "t/", 10)).expect("list").len(),
            1
        );
        assert!(block_on(store.delete("t", &md.blob_ref)).expect("delete"));
        assert!(block_on(store.head("t", &md.blob_ref)).is_err());
    }
}
