// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The in-memory provider as the engine's port, with the host's patches
//! seen at the next call.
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

use protocore::ports::PortError;
use protocore::ports::PortFuture;
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{LlmProvider, ProviderStream, RequestTokenCounter, VisionCapability};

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
