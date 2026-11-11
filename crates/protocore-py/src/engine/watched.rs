// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The in-memory provider, hook manager, blob store and event stream as
//! the engine's ports, with the host's patches seen at the next call.
//!
//! The reference reads `engine.llm.stream_with_tools` when it makes each
//! request, so a test that replaces the method on the provider's instance
//! (`engine.llm.stream_with_tools = fake`) after the engine took the
//! provider is honoured by the next request. The engine takes the
//! extension's own `InMemoryLLMProvider` as its native port; this port keeps
//! the host adapter of the same object beside it and, at every call, reads
//! the instance's attribute counter (its `__setattr__`/`__delattr__` bump it,
//! no GIL needed): once anything was set on the instance since the port was
//! made, every call goes through the host adapter, which looks the method up
//! on the object each time.

use std::sync::Arc;

use protocore::contracts::hooks::{HookResult, HookSpec};
use protocore::contracts::types::{BlobMetadata, Event, HookEvent};
use protocore::ports::PortError;
use protocore::ports::PortFuture;
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::drive::{CallCx, EventStream, PortStream};
use protocore::ports::hooks::HookManager;
use protocore::ports::llm::{LlmProvider, ProviderStream, RequestTokenCounter, VisionCapability};
use protocore::ports::snapshot::SnapshotEvent;
use protocore::ports::stores::BlobStore;
use serde_json::{Map, Value};

use crate::compat::native::OverrideWatch;

pub(crate) struct WatchedLlm {
    pub(crate) native: Arc<dyn LlmProvider>,
    pub(crate) host: Arc<dyn LlmProvider>,
    pub(crate) watch: Arc<OverrideWatch>,
    /// The counter when the port was made.
    pub(crate) epoch: u64,
}

impl WatchedLlm {
    fn pick(&self) -> &dyn LlmProvider {
        if self.watch.epoch() == self.epoch {
            &*self.native
        } else {
            &*self.host
        }
    }
}

impl LlmProvider for WatchedLlm {
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        self.pick().stream_with_tools(cx, request)
    }

    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        response_schema: serde_json::Map<String, serde_json::Value>,
    ) -> PortFuture<'a, LLMResponse> {
        self.pick()
            .complete_structured(cx, request, response_schema)
    }

    fn complete_text<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        self.pick().complete_text(cx, request)
    }

    fn count_tokens(&self, cx: &CallCx, text: &str, model: Option<&str>) -> Result<i64, PortError> {
        self.pick().count_tokens(cx, text, model)
    }

    fn request_token_counter(&self) -> Option<&dyn RequestTokenCounter> {
        self.pick().request_token_counter()
    }

    fn vision(&self) -> Option<&dyn VisionCapability> {
        self.pick().vision()
    }

    fn host_object(&self) -> Option<protocore::ports::HostValue> {
        self.host.host_object()
    }
}

/// The extension's in-memory hook manager, blob store or event stream as
/// the engine's port, watched like the provider: the reference looks
/// `engine.hooks.invoke` (`list`, `put`, `emit`, ...) up at every call, so a
/// method replaced on the instance after the engine took it
/// (`engine.hooks.list = fake`) is what the next call reaches. Until
/// anything is set on the instance every call stays native; after it, every
/// call goes through the host adapter of the same object.
pub(crate) struct Watched<P: ?Sized> {
    pub(crate) native: Arc<P>,
    pub(crate) host: Arc<P>,
    pub(crate) watch: Arc<OverrideWatch>,
    /// The counter when the port was made.
    pub(crate) epoch: u64,
}

impl<P: ?Sized> Watched<P> {
    fn pick(&self) -> &P {
        if self.watch.epoch() == self.epoch {
            &self.native
        } else {
            &self.host
        }
    }
}

impl HookManager for Watched<dyn HookManager> {
    fn invoke<'a>(
        &'a self,
        cx: &CallCx,
        event: HookEvent,
        payload: Map<String, Value>,
        tenant_id: &str,
    ) -> PortFuture<'a, HookResult> {
        self.pick().invoke(cx, event, payload, tenant_id)
    }

    fn register<'a>(&'a self, cx: &CallCx, spec: HookSpec) -> PortFuture<'a, ()> {
        self.pick().register(cx, spec)
    }

    fn unregister<'a>(&'a self, cx: &CallCx, hook_id: &str, tenant_id: &str) -> PortFuture<'a, ()> {
        self.pick().unregister(cx, hook_id, tenant_id)
    }

    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        event: Option<HookEvent>,
    ) -> PortFuture<'a, Vec<HookSpec>> {
        self.pick().list(cx, tenant_id, event)
    }
}

impl BlobStore for Watched<dyn BlobStore> {
    fn put<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata> {
        self.pick()
            .put(cx, tenant_id, content, content_type, metadata)
    }

    fn get<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, Vec<u8>> {
        self.pick().get(cx, tenant_id, reference)
    }

    fn get_stream(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> Result<Box<dyn PortStream<Vec<u8>>>, PortError> {
        self.pick().get_stream(cx, tenant_id, reference)
    }

    fn head<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> PortFuture<'a, BlobMetadata> {
        self.pick().head(cx, tenant_id, reference)
    }

    fn exists<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, bool> {
        self.pick().exists(cx, tenant_id, reference)
    }

    fn delete<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, bool> {
        self.pick().delete(cx, tenant_id, reference)
    }

    fn list_prefix<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        prefix: &str,
        limit: i64,
    ) -> PortFuture<'a, Vec<BlobMetadata>> {
        self.pick().list_prefix(cx, tenant_id, prefix, limit)
    }
}

impl EventStream for Watched<dyn EventStream> {
    fn emit<'a>(&'a self, cx: &CallCx, event: Event) -> PortFuture<'a, ()> {
        self.pick().emit(cx, event)
    }

    fn emit_snapshot<'a>(&'a self, cx: &CallCx, event: SnapshotEvent) -> PortFuture<'a, ()> {
        self.pick().emit_snapshot(cx, event)
    }

    fn subscribe(
        &self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<&str>,
    ) -> Result<Box<dyn PortStream<Event>>, PortError> {
        self.pick().subscribe(cx, run_id, tenant_id, from_event_id)
    }

    fn trim<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        max_len: i64,
    ) -> PortFuture<'a, ()> {
        self.pick().trim(cx, run_id, tenant_id, max_len)
    }
}
