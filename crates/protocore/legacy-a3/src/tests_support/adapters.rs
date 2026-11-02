// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-memory implementations of the provider and blob-store contracts.

use std::collections::VecDeque;
use std::io;
use std::sync::Mutex;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::contracts::agent_dispatch::{AgentDispatchError, IAgentDispatch, SubagentNotFoundError};
use crate::contracts::blob::{BlobNotFoundError, BlobStoreError, IBlobStore};
use crate::contracts::events::{EventStreamError, IEventStream};
use crate::contracts::llm::{
    ILLMProvider, LLMError, LLMRequest, LLMResponse, LLMResponseUsage, LLMStreamEvent,
};
use crate::contracts::run::{IRunStore, RunNotFoundError, RunStoreError};
use crate::contracts::search::{Hit, ISearchIndex, IndexDoc, SearchError};
use crate::contracts::session::{ISessionStore, SessionNotFoundError, SessionStoreError};
use crate::contracts::skills::{
    ISkillStore, SKILL_ENTRY_MIME_TYPE, SKILL_ENTRY_PATH, SkillBundle, SkillFileRef,
    SkillIndexEntry, SkillStoreError, SkillUpsertInput,
};
use crate::contracts::todo::{ITodoStorage, TodoStorageError};
use crate::contracts::types::{
    BlobMetadata, ContentBlock, Event, Message, MessageRole, Run, RunStatus, Session,
    SkillManifest, StopReason, SubagentDef, SubagentResult, SubagentTask, Todo,
};

/// Read, write and drop one entry of an adapter's own table.
///
/// The reference keeps each of these tables as a plain dictionary a test may
/// reach into and seed directly, rather than as state sealed behind the
/// adapter's methods. These are what the binding layer reaches through so a
/// caller can do the same: what is written here is what the adapter next
/// answers with.
macro_rules! table_access {
    ($owner:ty, $field:ident, $value:ty, $entries:ident, $put:ident, $drop:ident, $guard:literal) => {
        impl $owner {
            /// Every entry, in the order they were first written.
            pub fn $entries(&self) -> Vec<((String, String), $value)> {
                self.$field
                    .lock()
                    .expect($guard)
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            }

            /// Write one entry, replacing whatever was at that key.
            pub fn $put(&self, key: (String, String), value: $value) {
                self.$field.lock().expect($guard).insert(key, value);
            }

            /// Remove one entry; reports whether there was one.
            pub fn $drop(&self, key: &(String, String)) -> bool {
                self.$field
                    .lock()
                    .expect($guard)
                    .shift_remove(key)
                    .is_some()
            }
        }
    };
}

/// The separators the reference implementation's JSON encoder writes by
/// default, so a scripted tool call carries the same argument bytes here.
struct DefaultSeparators;

impl serde_json::ser::Formatter for DefaultSeparators {
    fn begin_object_key<W>(&mut self, writer: &mut W, first: bool) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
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
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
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
        metadata: IndexMap::new(),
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

    /// Enqueue a stream of events to emit verbatim on the next call.
    ///
    /// The reference keeps this queue as a plain attribute a test appends to,
    /// so a caller reaching for it by name is reaching for the same thing the
    /// scripting helpers write into.
    pub fn push_scripted_stream(&self, events: Vec<LLMStreamEvent>) {
        self.state
            .lock()
            .expect("provider state")
            .scripted_streams
            .push_back(events);
    }

    /// How many scripted streams are still waiting to be emitted.
    pub fn scripted_stream_count(&self) -> usize {
        self.state
            .lock()
            .expect("provider state")
            .scripted_streams
            .len()
    }

    /// The scripted streams still waiting, in the order they will be emitted.
    pub fn scripted_streams(&self) -> Vec<Vec<LLMStreamEvent>> {
        self.state
            .lock()
            .expect("provider state")
            .scripted_streams
            .iter()
            .cloned()
            .collect()
    }

    /// Drop every scripted stream still waiting.
    pub fn clear_scripted_streams(&self) {
        self.state
            .lock()
            .expect("provider state")
            .scripted_streams
            .clear();
    }

    /// Take the next scripted stream, if there is one.
    pub fn pop_scripted_stream(&self) -> Option<Vec<LLMStreamEvent>> {
        self.state
            .lock()
            .expect("provider state")
            .scripted_streams
            .pop_front()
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
    pub fn get_chunks(
        &self,
        tenant_id: &str,
        r#ref: &str,
    ) -> Result<Vec<Vec<u8>>, BlobNotFoundError> {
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
        metadata: Option<IndexMap<String, Value>>,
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
            extra: IndexMap::new(),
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
            extra: IndexMap::new(),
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

    fn doc(doc_id: &str, tenant: &str, title: &str) -> IndexDoc {
        let mut fields = IndexMap::new();
        fields.insert("title".to_string(), Value::from(title));
        IndexDoc {
            doc_id: doc_id.into(),
            tenant_id: tenant.into(),
            fields,
            embeddings: None,
        }
    }

    #[test]
    fn a_search_matches_on_substring_and_isolates_the_scope() {
        let index = InMemorySearchIndex::new();
        block_on(index.index(doc("d1", "t", "the deploy runbook"))).expect("index");
        block_on(index.index(doc("d2", "t", "a shopping list"))).expect("index");
        block_on(index.index(doc("d3", "other", "the deploy runbook"))).expect("index");
        let hits = block_on(index.search("deploy", "t", None, 10)).expect("search");
        assert_eq!(
            hits.iter()
                .map(|h| h.doc_id.as_str())
                .collect::<Vec<&str>>(),
            vec!["d1"]
        );
        let all = block_on(index.search("", "t", None, 1)).expect("search");
        assert_eq!(all.len(), 1, "the limit bounds the result");
        let filtered = block_on(index.search(
            "",
            "t",
            Some(serde_json::json!({"title": "a shopping list"})),
            10,
        ))
        .expect("search");
        assert_eq!(filtered.len(), 1);
        assert!(block_on(index.delete("d1", "t")).expect("delete"));
        assert!(!block_on(index.delete("d1", "t")).expect("delete"));
    }

    #[test]
    fn a_disabled_skill_is_listed_only_by_the_whitelist_path() {
        let store = InMemorySkillStore::new();
        let created = block_on(store.create(
            "t",
            SkillUpsertInput {
                name: "Deploy".into(),
                description: "how".into(),
                body_md: "# Deploy".into(),
                enabled: false,
            },
        ))
        .expect("create");
        assert!(block_on(store.list("t")).expect("list").is_empty());
        let names = vec!["Deploy".to_string()];
        assert_eq!(
            block_on(store.list_subset("t", &names))
                .expect("subset")
                .len(),
            1
        );
        assert!(
            block_on(store.list_enabled_subset("t", &names))
                .expect("subset")
                .is_empty()
        );
        block_on(store.set_enabled("t", &created.id, true)).expect("enable");
        assert_eq!(block_on(store.list("t")).expect("list").len(), 1);
        let bundle = block_on(store.load("t", &created.id)).expect("load");
        assert_eq!(bundle.body, "# Deploy");
    }

    #[test]
    fn a_skill_without_an_overlay_still_lists_its_entry_file() {
        let store = InMemorySkillStore::new();
        block_on(store.upsert(
            "t",
            SkillManifest {
                id: "s1".into(),
                name: "Deploy".into(),
                description: "how".into(),
                tenant_id: Some("t".into()),
                bundle_ref: None,
            },
            "body".into(),
        ))
        .expect("upsert");
        let files = block_on(store.list_files("t", "s1")).expect("files");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, SKILL_ENTRY_PATH);
        assert_eq!(files[0].size_bytes, 4);
        assert_eq!(
            block_on(store.load_file("t", "s1", SKILL_ENTRY_PATH)).expect("file"),
            Some(b"body".to_vec())
        );
        assert_eq!(
            block_on(store.load_file("t", "s1", "other.md")).expect("file"),
            None
        );
        store.put_file("t", "s1", "other.md", b"more".to_vec());
        assert_eq!(
            block_on(store.list_files("t", "s1")).expect("files").len(),
            1
        );
        assert!(
            block_on(store.update(
                "t",
                "missing",
                SkillUpsertInput {
                    name: "x".into(),
                    description: "y".into(),
                    body_md: "z".into(),
                    enabled: true,
                }
            ))
            .is_err()
        );
    }

    #[test]
    fn a_scripted_dispatch_result_is_consumed_once() {
        let dispatch = InMemoryAgentDispatch::new();
        dispatch.register(SubagentDef {
            id: "worker".into(),
            tenant_id: "t".into(),
            name: "Worker".into(),
            description: "does".into(),
            system_prompt: "be".into(),
            tool_whitelist: Vec::new(),
            pinned_tools: Vec::new(),
            blocked_tools: Vec::new(),
            tool_call_soft_caps: Default::default(),
            skill_whitelist: Vec::new(),
        });
        assert_eq!(
            block_on(dispatch.list_subagents("t")).expect("list").len(),
            1
        );
        assert!(block_on(dispatch.get("t", "missing")).is_err());
        dispatch.queue_result(SubagentResult {
            subagent_id: "worker".into(),
            parent_run_id: "run".into(),
            output: "done".into(),
            success: true,
            metadata: IndexMap::new(),
            declared_deliverables: Vec::new(),
        });
        let task = SubagentTask {
            subagent_id: "worker".into(),
            parent_run_id: "run".into(),
            task_prompt: "go".into(),
        };
        assert_eq!(
            block_on(dispatch.dispatch(task.clone()))
                .expect("dispatch")
                .output,
            "done"
        );
        assert_eq!(
            block_on(dispatch.dispatch(task)).expect("dispatch").output,
            "",
            "the script is consumed once"
        );
    }

    #[test]
    fn a_message_needs_a_session_before_it_can_be_appended() {
        let store = InMemorySessionStore::new();
        let message = Message {
            role: MessageRole::User,
            content_blocks: vec![ContentBlock::text_block("hi")],
            reasoning_content: None,
            created_at: crate::contracts::types::utc_now(),
            metadata: IndexMap::new(),
        };
        assert!(block_on(store.append_message("s1", "t", message.clone())).is_err());
        block_on(store.create(Session {
            id: "s1".into(),
            tenant_id: "t".into(),
            title: String::new(),
            created_at: crate::contracts::types::utc_now(),
            last_message_at: crate::contracts::types::utc_now(),
            metadata: IndexMap::new(),
        }))
        .expect("create");
        block_on(store.append_message("s1", "t", message)).expect("append");
        assert_eq!(
            block_on(store.list_messages("s1", "t", None, 200))
                .expect("list")
                .len(),
            1
        );
        assert!(block_on(store.get("s1", "other")).is_err());
    }

    #[test]
    fn a_run_keeps_its_identity_across_a_status_change_and_a_flush() {
        let store = InMemoryRunStore::new();
        let run = Run {
            id: "r1".into(),
            tenant_id: "t".into(),
            session_id: "s1".into(),
            status: RunStatus::Queued,
            created_at: crate::contracts::types::utc_now(),
            updated_at: crate::contracts::types::utc_now(),
            detail_blob_ref: None,
        };
        block_on(store.create(run)).expect("create");
        block_on(store.update_status("r1", "t", RunStatus::Running)).expect("status");
        block_on(store.flush_terminal("r1", "t", "t/deadbeef")).expect("flush");
        let read = block_on(store.get("r1", "t")).expect("get");
        assert_eq!(read.status, RunStatus::Running);
        assert_eq!(read.detail_blob_ref.as_deref(), Some("t/deadbeef"));
        assert_eq!(block_on(store.list("t", 10)).expect("list").len(), 1);
        assert!(block_on(store.get("r1", "other")).is_err());
    }

    fn run_event(id: &str, tenant: &str) -> Event {
        let mut payload = IndexMap::new();
        payload.insert("tenant_id".to_string(), Value::from(tenant));
        Event {
            id: id.into(),
            run_id: "r1".into(),
            name: "turn_start".into(),
            payload,
            created_at: crate::contracts::types::utc_now(),
        }
    }

    #[test]
    fn a_subscription_replays_the_backlog_from_a_cursor() {
        let stream = InMemoryEventStream::new();
        for id in ["e0", "e1", "e2"] {
            block_on(stream.emit(run_event(id, "t"))).expect("emit");
        }
        let all = block_on(stream.subscribe("r1", "t", None)).expect("subscribe");
        assert_eq!(
            all.iter().map(|e| e.id.as_str()).collect::<Vec<&str>>(),
            vec!["e0", "e1", "e2"]
        );
        let tail = block_on(stream.subscribe("r1", "t", Some("e0"))).expect("subscribe");
        assert_eq!(
            tail.iter().map(|e| e.id.as_str()).collect::<Vec<&str>>(),
            vec!["e1", "e2"]
        );
        block_on(stream.trim("r1", "t", 10)).expect("trim");
        assert_eq!(stream.stream_for("t", "r1").len(), 3);
        block_on(stream.trim("r1", "t", 2)).expect("trim");
        assert_eq!(
            stream
                .stream_for("t", "r1")
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<String>>(),
            vec!["e1".to_string(), "e2".to_string()]
        );
    }

    #[test]
    fn an_event_without_a_scope_in_its_payload_is_filed_under_the_default() {
        let mut event = run_event("e0", "t");
        event.payload.clear();
        assert_eq!(InMemoryEventStream::tenant_of(&event), "default");
    }

    #[test]
    fn a_todo_list_reads_back_what_was_written_for_that_session() {
        let storage = InMemoryTodoStorage::new();
        assert!(block_on(storage.read("s1", "t")).expect("read").is_empty());
        let todo = Todo {
            id: "todo-1".into(),
            content: "write it".into(),
            status: crate::contracts::types::TodoStatus::Pending,
            created_at: crate::contracts::types::utc_now(),
        };
        block_on(storage.write("s1", "t", vec![todo])).expect("write");
        assert_eq!(block_on(storage.read("s1", "t")).expect("read").len(), 1);
        assert!(
            block_on(storage.read("s1", "other"))
                .expect("read")
                .is_empty()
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
            block_on(store.list_prefix("t", "t/", 10))
                .expect("list")
                .len(),
            1
        );
        assert!(block_on(store.delete("t", &md.blob_ref)).expect("delete"));
        assert!(block_on(store.head("t", &md.blob_ref)).is_err());
    }
}

// ---------------------------------------------------------------------------
// search index
// ---------------------------------------------------------------------------

/// A substring and field-equality matcher, for tests.
#[derive(Debug, Default)]
pub struct InMemorySearchIndex {
    docs: Mutex<IndexMap<(String, String), IndexDoc>>,
}

impl InMemorySearchIndex {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait::async_trait]
impl ISearchIndex for InMemorySearchIndex {
    async fn index(&self, doc: IndexDoc) -> Result<(), SearchError> {
        self.docs
            .lock()
            .expect("search index")
            .insert((doc.tenant_id.clone(), doc.doc_id.clone()), doc);
        Ok(())
    }

    async fn search(
        &self,
        query: &str,
        tenant_id: &str,
        filters: Option<Value>,
        limit: i64,
    ) -> Result<Vec<Hit>, SearchError> {
        let needle = query.to_lowercase();
        let predicates = match &filters {
            Some(Value::Object(map)) => map.clone(),
            _ => serde_json::Map::new(),
        };
        let docs = self.docs.lock().expect("search index");
        let mut hits: Vec<Hit> = Vec::new();
        for ((tenant, doc_id), doc) in docs.iter() {
            if tenant != tenant_id {
                continue;
            }
            if predicates
                .iter()
                .any(|(key, wanted)| doc.fields.get(key) != Some(wanted))
            {
                continue;
            }
            let blob = doc
                .fields
                .values()
                .map(value_as_text)
                .collect::<Vec<String>>()
                .join(" ")
                .to_lowercase();
            if !needle.is_empty() && !blob.contains(&needle) {
                continue;
            }
            hits.push(Hit {
                doc_id: doc_id.clone(),
                score: 1.0,
                fields: doc.fields.clone(),
            });
        }
        hits.truncate(limit.max(0) as usize);
        Ok(hits)
    }

    async fn delete(&self, doc_id: &str, tenant_id: &str) -> Result<bool, SearchError> {
        Ok(self
            .docs
            .lock()
            .expect("search index")
            .shift_remove(&(tenant_id.to_string(), doc_id.to_string()))
            .is_some())
    }
}

/// Render a field the way the reference's `str()` renders it before matching.
fn value_as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// skill store
// ---------------------------------------------------------------------------

/// A flat account-scoped skill catalogue with a multi-file overlay.
///
/// The manifest contract carries no enabled flag, but a real store filters
/// disabled skills out of its listings, so the toggle is kept as side state
/// here. A missing key means enabled.
#[derive(Debug, Default)]
pub struct InMemorySkillStore {
    store: Mutex<IndexMap<(String, String), (SkillManifest, String)>>,
    files: Mutex<IndexMap<(String, String), IndexMap<String, Vec<u8>>>>,
    enabled: Mutex<IndexMap<(String, String), bool>>,
}

impl InMemorySkillStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn is_enabled(&self, tenant_id: &str, skill_id: &str) -> bool {
        self.enabled
            .lock()
            .expect("skill store")
            .get(&(tenant_id.to_string(), skill_id.to_string()))
            .copied()
            .unwrap_or(true)
    }

    pub fn subset_entries(
        &self,
        tenant_id: &str,
        names: &[String],
        enabled_only: bool,
    ) -> Vec<SkillIndexEntry> {
        let store = self.store.lock().expect("skill store");
        let mut out = Vec::new();
        for ((tenant, skill_id), (manifest, _)) in store.iter() {
            if tenant != tenant_id || !names.contains(&manifest.name) {
                continue;
            }
            let enabled = self.is_enabled(tenant, skill_id);
            if enabled_only && !enabled {
                continue;
            }
            out.push(SkillIndexEntry {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                description: manifest.description.clone(),
                enabled,
            });
        }
        out
    }

    /// Add one file to the bundle overlay.
    ///
    /// Not part of the store contract; it lets a test exercise the multi-file
    /// surface without the real adapter and its blob store.
    pub fn put_file(&self, tenant_id: &str, skill_id: &str, path: &str, body: Vec<u8>) {
        self.files
            .lock()
            .expect("skill files")
            .entry((tenant_id.to_string(), skill_id.to_string()))
            .or_default()
            .insert(path.to_string(), body);
    }
}

fn skill_missing(skill_id: &str) -> SkillStoreError {
    SkillStoreError::Message(format!("skill {skill_id} not found"))
}

#[async_trait::async_trait]
impl ISkillStore for InMemorySkillStore {
    async fn list(&self, tenant_id: &str) -> Result<Vec<SkillIndexEntry>, SkillStoreError> {
        let store = self.store.lock().expect("skill store");
        let mut out = Vec::new();
        for ((tenant, skill_id), (manifest, _)) in store.iter() {
            if tenant != tenant_id {
                continue;
            }
            // A real store only returns the enabled ones.
            if !self.is_enabled(tenant, skill_id) {
                continue;
            }
            out.push(SkillIndexEntry {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                description: manifest.description.clone(),
                enabled: true,
            });
        }
        Ok(out)
    }

    async fn load(&self, tenant_id: &str, skill_id: &str) -> Result<SkillBundle, SkillStoreError> {
        self.store
            .lock()
            .expect("skill store")
            .get(&(tenant_id.to_string(), skill_id.to_string()))
            .map(|(manifest, body)| SkillBundle {
                manifest: manifest.clone(),
                body: body.clone(),
            })
            .ok_or_else(|| skill_missing(skill_id))
    }

    async fn upsert(
        &self,
        tenant_id: &str,
        manifest: SkillManifest,
        body: String,
    ) -> Result<(), SkillStoreError> {
        self.store.lock().expect("skill store").insert(
            (tenant_id.to_string(), manifest.id.clone()),
            (manifest, body),
        );
        Ok(())
    }

    async fn create(
        &self,
        tenant_id: &str,
        payload: SkillUpsertInput,
    ) -> Result<SkillIndexEntry, SkillStoreError> {
        let new_id = uuid::Uuid::new_v4().to_string();
        let manifest = SkillManifest {
            id: new_id.clone(),
            name: payload.name.clone(),
            description: payload.description.clone(),
            tenant_id: Some(tenant_id.to_string()),
            bundle_ref: None,
        };
        self.store.lock().expect("skill store").insert(
            (tenant_id.to_string(), new_id.clone()),
            (manifest, payload.body_md.clone()),
        );
        self.enabled
            .lock()
            .expect("skill store")
            .insert((tenant_id.to_string(), new_id.clone()), payload.enabled);
        Ok(SkillIndexEntry {
            id: new_id,
            name: payload.name,
            description: payload.description,
            enabled: payload.enabled,
        })
    }

    async fn update(
        &self,
        tenant_id: &str,
        skill_id: &str,
        payload: SkillUpsertInput,
    ) -> Result<SkillIndexEntry, SkillStoreError> {
        let key = (tenant_id.to_string(), skill_id.to_string());
        if !self.store.lock().expect("skill store").contains_key(&key) {
            return Err(skill_missing(skill_id));
        }
        let manifest = SkillManifest {
            id: skill_id.to_string(),
            name: payload.name.clone(),
            description: payload.description.clone(),
            tenant_id: Some(tenant_id.to_string()),
            bundle_ref: None,
        };
        self.store
            .lock()
            .expect("skill store")
            .insert(key.clone(), (manifest, payload.body_md.clone()));
        self.enabled
            .lock()
            .expect("skill store")
            .insert(key, payload.enabled);
        Ok(SkillIndexEntry {
            id: skill_id.to_string(),
            name: payload.name,
            description: payload.description,
            enabled: payload.enabled,
        })
    }

    async fn delete(&self, tenant_id: &str, skill_id: &str) -> Result<(), SkillStoreError> {
        let key = (tenant_id.to_string(), skill_id.to_string());
        self.store.lock().expect("skill store").shift_remove(&key);
        self.enabled.lock().expect("skill store").shift_remove(&key);
        Ok(())
    }

    async fn set_enabled(
        &self,
        tenant_id: &str,
        skill_id: &str,
        enabled: bool,
    ) -> Result<(), SkillStoreError> {
        self.enabled
            .lock()
            .expect("skill store")
            .insert((tenant_id.to_string(), skill_id.to_string()), enabled);
        Ok(())
    }

    async fn list_subset(
        &self,
        tenant_id: &str,
        names: &[String],
    ) -> Result<Vec<SkillIndexEntry>, SkillStoreError> {
        // Whitelist resolution by bare name, which ignores the toggle.
        Ok(self.subset_entries(tenant_id, names, false))
    }

    async fn list_enabled_subset(
        &self,
        tenant_id: &str,
        names: &[String],
    ) -> Result<Vec<SkillIndexEntry>, SkillStoreError> {
        // The prompt-surfacing path: the same bare-name matching plus the
        // toggle, so a disabled skill is not resurfaced by a stale pin.
        Ok(self.subset_entries(tenant_id, names, true))
    }

    async fn list_files(
        &self,
        tenant_id: &str,
        skill_id: &str,
    ) -> Result<Vec<SkillFileRef>, SkillStoreError> {
        let key = (tenant_id.to_string(), skill_id.to_string());
        let overlay = self.files.lock().expect("skill files").get(&key).cloned();
        let Some(bundle) = overlay else {
            // No overlay: synthesise the entry file from the stored body.
            let Some((_, body)) = self.store.lock().expect("skill store").get(&key).cloned() else {
                return Ok(Vec::new());
            };
            let bytes = body.into_bytes();
            return Ok(vec![SkillFileRef {
                path: SKILL_ENTRY_PATH.to_string(),
                size_bytes: bytes.len() as i64,
                mime_type: SKILL_ENTRY_MIME_TYPE.to_string(),
                content_hash: format!("{:x}", Sha256::digest(&bytes)),
            }]);
        };
        Ok(bundle
            .into_iter()
            .map(|(path, bytes)| {
                let mime = if path == SKILL_ENTRY_PATH {
                    SKILL_ENTRY_MIME_TYPE
                } else {
                    "application/octet-stream"
                };
                SkillFileRef {
                    path,
                    size_bytes: bytes.len() as i64,
                    mime_type: mime.to_string(),
                    content_hash: format!("{:x}", Sha256::digest(&bytes)),
                }
            })
            .collect())
    }

    async fn load_file(
        &self,
        tenant_id: &str,
        skill_id: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, SkillStoreError> {
        let key = (tenant_id.to_string(), skill_id.to_string());
        let overlay = self.files.lock().expect("skill files").get(&key).cloned();
        let Some(bundle) = overlay else {
            if path != SKILL_ENTRY_PATH {
                return Ok(None);
            }
            return Ok(self
                .store
                .lock()
                .expect("skill store")
                .get(&key)
                .map(|(_, body)| body.clone().into_bytes()));
        };
        Ok(bundle.get(path).cloned())
    }
}

// ---------------------------------------------------------------------------
// agent dispatch
// ---------------------------------------------------------------------------

/// A subagent registry with a scripted dispatch result.
#[derive(Debug, Default)]
pub struct InMemoryAgentDispatch {
    defs: Mutex<IndexMap<(String, String), SubagentDef>>,
    next_result: Mutex<Option<SubagentResult>>,
}

impl InMemoryAgentDispatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, definition: SubagentDef) {
        self.defs.lock().expect("agent dispatch").insert(
            (definition.tenant_id.clone(), definition.id.clone()),
            definition,
        );
    }

    /// Script the next dispatch return value.
    pub fn queue_result(&self, result: SubagentResult) {
        *self.next_result.lock().expect("agent dispatch") = Some(result);
    }
}

#[async_trait::async_trait]
impl IAgentDispatch for InMemoryAgentDispatch {
    async fn list_subagents(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<SubagentDef>, AgentDispatchError> {
        Ok(self
            .defs
            .lock()
            .expect("agent dispatch")
            .iter()
            .filter(|((tenant, _), _)| tenant == tenant_id)
            .map(|(_, definition)| definition.clone())
            .collect())
    }

    async fn get(
        &self,
        tenant_id: &str,
        subagent_id: &str,
    ) -> Result<SubagentDef, SubagentNotFoundError> {
        self.defs
            .lock()
            .expect("agent dispatch")
            .get(&(tenant_id.to_string(), subagent_id.to_string()))
            .cloned()
            .ok_or_else(|| SubagentNotFoundError(subagent_id.to_string()))
    }

    async fn dispatch(&self, task: SubagentTask) -> Result<SubagentResult, AgentDispatchError> {
        if let Some(result) = self.next_result.lock().expect("agent dispatch").take() {
            return Ok(result);
        }
        Ok(SubagentResult {
            subagent_id: task.subagent_id,
            parent_run_id: task.parent_run_id,
            output: String::new(),
            success: true,
            metadata: IndexMap::new(),
            declared_deliverables: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// session store
// ---------------------------------------------------------------------------

/// Sessions and their per-session message log.
#[derive(Debug, Default)]
pub struct InMemorySessionStore {
    sessions: Mutex<IndexMap<(String, String), Session>>,
    messages: Mutex<IndexMap<(String, String), Vec<Message>>>,
}

impl InMemorySessionStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait::async_trait]
impl ISessionStore for InMemorySessionStore {
    async fn create(&self, session: Session) -> Result<(), SessionStoreError> {
        self.sessions
            .lock()
            .expect("session store")
            .insert((session.tenant_id.clone(), session.id.clone()), session);
        Ok(())
    }

    async fn get(
        &self,
        session_id: &str,
        tenant_id: &str,
    ) -> Result<Session, SessionNotFoundError> {
        self.sessions
            .lock()
            .expect("session store")
            .get(&(tenant_id.to_string(), session_id.to_string()))
            .cloned()
            .ok_or_else(|| SessionNotFoundError(session_id.to_string()))
    }

    async fn append_message(
        &self,
        session_id: &str,
        tenant_id: &str,
        message: Message,
    ) -> Result<(), SessionStoreError> {
        let key = (tenant_id.to_string(), session_id.to_string());
        if !self
            .sessions
            .lock()
            .expect("session store")
            .contains_key(&key)
        {
            return Err(SessionStoreError::Message(session_id.to_string()));
        }
        self.messages
            .lock()
            .expect("session store")
            .entry(key)
            .or_default()
            .push(message);
        Ok(())
    }

    async fn list_messages(
        &self,
        session_id: &str,
        tenant_id: &str,
        since: Option<chrono::DateTime<chrono::Utc>>,
        limit: i64,
    ) -> Result<Vec<Message>, SessionStoreError> {
        let key = (tenant_id.to_string(), session_id.to_string());
        if !self
            .sessions
            .lock()
            .expect("session store")
            .contains_key(&key)
        {
            return Err(SessionStoreError::Message(session_id.to_string()));
        }
        let held = self.messages.lock().expect("session store");
        let messages = held.get(&key).cloned().unwrap_or_default();
        let filtered: Vec<Message> = match since {
            Some(cutoff) => messages
                .into_iter()
                .filter(|m| m.created_at > cutoff)
                .collect(),
            None => messages,
        };
        Ok(filtered.into_iter().take(limit.max(0) as usize).collect())
    }
}

// ---------------------------------------------------------------------------
// run store
// ---------------------------------------------------------------------------

/// Runs, keyed by scope and id.
#[derive(Debug, Default)]
pub struct InMemoryRunStore {
    runs: Mutex<IndexMap<(String, String), Run>>,
}

impl InMemoryRunStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every run this scope owns, up to `limit`.
    pub fn all_for(&self, tenant_id: &str, limit: i64) -> Vec<Run> {
        self.runs
            .lock()
            .expect("run store")
            .iter()
            .filter(|((tenant, _), _)| tenant == tenant_id)
            .map(|(_, run)| run.clone())
            .take(limit.max(0) as usize)
            .collect()
    }
}

#[async_trait::async_trait]
impl IRunStore for InMemoryRunStore {
    async fn create(&self, run: Run) -> Result<(), RunStoreError> {
        self.runs
            .lock()
            .expect("run store")
            .insert((run.tenant_id.clone(), run.id.clone()), run);
        Ok(())
    }

    async fn get(&self, run_id: &str, tenant_id: &str) -> Result<Run, RunNotFoundError> {
        self.runs
            .lock()
            .expect("run store")
            .get(&(tenant_id.to_string(), run_id.to_string()))
            .cloned()
            .ok_or_else(|| RunNotFoundError(run_id.to_string()))
    }

    async fn update_status(
        &self,
        run_id: &str,
        tenant_id: &str,
        status: RunStatus,
    ) -> Result<(), RunStoreError> {
        let key = (tenant_id.to_string(), run_id.to_string());
        let mut runs = self.runs.lock().expect("run store");
        let Some(run) = runs.get(&key).cloned() else {
            return Err(RunStoreError::Message(run_id.to_string()));
        };
        runs.insert(key, Run { status, ..run });
        Ok(())
    }

    async fn list(&self, tenant_id: &str, limit: i64) -> Result<Vec<Run>, RunStoreError> {
        Ok(self.all_for(tenant_id, limit))
    }

    async fn flush_terminal(
        &self,
        run_id: &str,
        tenant_id: &str,
        detail_blob_ref: &str,
    ) -> Result<(), RunStoreError> {
        let key = (tenant_id.to_string(), run_id.to_string());
        let mut runs = self.runs.lock().expect("run store");
        let Some(run) = runs.get(&key).cloned() else {
            return Err(RunStoreError::Message(run_id.to_string()));
        };
        runs.insert(
            key,
            Run {
                detail_blob_ref: Some(detail_blob_ref.to_string()),
                ..run
            },
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// event stream
// ---------------------------------------------------------------------------

/// A per-run event log with a live tail.
#[derive(Debug, Default)]
pub struct InMemoryEventStream {
    streams: Mutex<IndexMap<(String, String), Vec<Event>>>,
}

impl InMemoryEventStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read the backlog directly, without a subscription.
    pub fn stream_for(&self, tenant_id: &str, run_id: &str) -> Vec<Event> {
        self.streams
            .lock()
            .expect("event stream")
            .get(&(tenant_id.to_string(), run_id.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    /// The scope an event is filed under: its payload carries it, or nothing does.
    pub fn tenant_of(event: &Event) -> String {
        match event.payload.get("tenant_id") {
            Some(value) => value_as_text(value),
            None => "default".to_string(),
        }
    }
}

#[async_trait::async_trait]
impl IEventStream for InMemoryEventStream {
    async fn emit(&self, event: Event) -> Result<(), EventStreamError> {
        let key = (Self::tenant_of(&event), event.run_id.clone());
        self.streams
            .lock()
            .expect("event stream")
            .entry(key)
            .or_default()
            .push(event);
        Ok(())
    }

    async fn subscribe(
        &self,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<&str>,
    ) -> Result<Vec<Event>, EventStreamError> {
        let backlog = self.stream_for(tenant_id, run_id);
        let Some(cursor) = from_event_id else {
            return Ok(backlog);
        };
        let position = backlog.iter().position(|event| event.id == cursor);
        Ok(match position {
            Some(index) => backlog[index + 1..].to_vec(),
            None => backlog,
        })
    }

    async fn trim(
        &self,
        run_id: &str,
        tenant_id: &str,
        max_len: i64,
    ) -> Result<(), EventStreamError> {
        let key = (tenant_id.to_string(), run_id.to_string());
        let mut streams = self.streams.lock().expect("event stream");
        let Some(stream) = streams.get(&key) else {
            return Ok(());
        };
        let keep = max_len.max(0) as usize;
        if stream.len() <= keep {
            return Ok(());
        }
        let trimmed = stream[stream.len() - keep..].to_vec();
        streams.insert(key, trimmed);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// todo storage
// ---------------------------------------------------------------------------

/// A per-session todo list.
#[derive(Debug, Default)]
pub struct InMemoryTodoStorage {
    store: Mutex<IndexMap<(String, String), Vec<Todo>>>,
}

impl InMemoryTodoStorage {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait::async_trait]
impl ITodoStorage for InMemoryTodoStorage {
    async fn read(&self, session_id: &str, tenant_id: &str) -> Result<Vec<Todo>, TodoStorageError> {
        Ok(self
            .store
            .lock()
            .expect("todo storage")
            .get(&(tenant_id.to_string(), session_id.to_string()))
            .cloned()
            .unwrap_or_default())
    }

    async fn write(
        &self,
        session_id: &str,
        tenant_id: &str,
        todos: Vec<Todo>,
    ) -> Result<(), TodoStorageError> {
        self.store
            .lock()
            .expect("todo storage")
            .insert((tenant_id.to_string(), session_id.to_string()), todos);
        Ok(())
    }
}

table_access!(
    InMemoryBlobStore,
    store,
    (Vec<u8>, BlobMetadata),
    store_entries,
    store_put,
    store_drop,
    "blob store"
);
table_access!(
    InMemorySearchIndex,
    docs,
    IndexDoc,
    docs_entries,
    docs_put,
    docs_drop,
    "search index"
);
table_access!(
    InMemorySkillStore,
    store,
    (SkillManifest, String),
    store_entries,
    store_put,
    store_drop,
    "skill store"
);
table_access!(
    InMemorySkillStore, files, IndexMap<String, Vec<u8>>,
    files_entries, files_put, files_drop, "skill files"
);
table_access!(
    InMemorySkillStore,
    enabled,
    bool,
    enabled_entries,
    enabled_put,
    enabled_drop,
    "skill enabled flags"
);
table_access!(
    InMemoryAgentDispatch,
    defs,
    SubagentDef,
    defs_entries,
    defs_put,
    defs_drop,
    "agent dispatch"
);
table_access!(
    InMemorySessionStore,
    sessions,
    Session,
    sessions_entries,
    sessions_put,
    sessions_drop,
    "session store"
);
table_access!(
    InMemorySessionStore,
    messages,
    Vec<Message>,
    messages_entries,
    messages_put,
    messages_drop,
    "session messages"
);
table_access!(
    InMemoryRunStore,
    runs,
    Run,
    runs_entries,
    runs_put,
    runs_drop,
    "run store"
);
table_access!(
    InMemoryEventStream,
    streams,
    Vec<Event>,
    streams_entries,
    streams_put,
    streams_drop,
    "event streams"
);
table_access!(
    InMemoryTodoStorage,
    store,
    Vec<Todo>,
    store_entries,
    store_put,
    store_drop,
    "todo storage"
);

impl InMemoryAgentDispatch {
    /// The result the next dispatch will hand back, when one is scripted.
    pub fn next_result(&self) -> Option<SubagentResult> {
        self.next_result.lock().expect("agent dispatch").clone()
    }

    /// Script the result the next dispatch hands back, or clear it.
    pub fn set_next_result(&self, result: Option<SubagentResult>) {
        *self.next_result.lock().expect("agent dispatch") = result;
    }
}

impl InMemoryLLMProvider {
    /// The responses still queued, in the order they will be handed out.
    pub fn queued_responses(&self) -> Vec<LLMResponse> {
        self.state
            .lock()
            .expect("provider state")
            .queue
            .iter()
            .cloned()
            .collect()
    }

    /// Replace the queue with the responses given.
    pub fn set_queued_responses(&self, responses: Vec<LLMResponse>) {
        self.state.lock().expect("provider state").queue = responses.into();
    }

    /// The marker that says the endless default tool-use stream is armed.
    ///
    /// The reference keeps a one-event list here rather than the stream
    /// itself, because each call's stream carries its own identifier and is
    /// built when the call arrives; the list is read for whether it is empty
    /// and never for what is in it.
    pub fn default_tool_call_stream(&self) -> Option<Vec<LLMStreamEvent>> {
        let state = self.state.lock().expect("provider state");
        state.default_tool_call.as_ref()?;
        Some(vec![stream_event("message_start", vec![])])
    }

    /// Arm or disarm the endless default tool-use stream.
    ///
    /// Disarming drops the declaration, so the next call falls through to the
    /// queued responses. Arming with nothing declared arms an unnamed one,
    /// which is what setting the marker on its own means.
    pub fn arm_default_tool_call(&self, armed: bool) {
        let mut state = self.state.lock().expect("provider state");
        if !armed {
            state.default_tool_call = None;
            return;
        }
        if state.default_tool_call.is_none() {
            state.default_tool_call = Some(DefaultToolCall {
                tool_name: String::new(),
                tool_input: Value::Object(Default::default()),
                tool_call_id_prefix: String::new(),
            });
        }
    }
}
