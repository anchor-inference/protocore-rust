// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The model provider: `ILLMProvider` and its optional capabilities, the
//! provider chain (`protocore/contracts/llm.py`).

use std::sync::Arc;

use super::contract::{LLMRequest, LLMResponse, LLMStreamEvent, ProviderDelta, VisionSupport};
use super::drive::{CallCx, PortStream};
use super::{PortError, PortFuture};

/// One item of a provider's stream: the reference accepts either kind and
/// tells them apart by `isinstance` (`runtime/query.py:13650-13665`).
#[derive(Clone, Debug, PartialEq)]
pub enum StreamItem {
    /// A normalised provider delta.
    Delta(ProviderDelta),
    /// An Anthropic-aligned stream event.
    Event(LLMStreamEvent),
}

impl StreamItem {
    /// Which kind the item is.
    pub fn kind(&self) -> StreamKind {
        match self {
            StreamItem::Delta(_) => StreamKind::Delta,
            StreamItem::Event(_) => StreamKind::Event,
        }
    }
}

/// The two kinds of item a provider stream may carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StreamKind {
    /// Provider deltas.
    Delta,
    /// Stream events.
    Event,
}

/// The stream `stream_with_tools` returns.
pub type ProviderStream = Box<dyn PortStream<StreamItem>>;

/// `ILLMProvider` (`contracts/llm.py:589`).
pub trait LlmProvider: Send + Sync {
    /// `def stream_with_tools(request) -> AsyncIterator[LLMStreamEvent |
    /// ProviderDelta]` (`:595`). A host may return a coroutine that yields
    /// the iterator (`runtime/query.py:13639-13640`); the future covers both:
    /// it resolves to the stream once the coroutine, if any, is awaited.
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream>;

    /// [`stream_with_tools`](Self::stream_with_tools) of a request the
    /// caller keeps reading after the call (the turn's calibration and usage
    /// read the request the stream was opened with). A provider that can
    /// take the request shared answers here without a copy; by default the
    /// request is taken out of the `Arc`, copied when the caller holds it
    /// too.
    fn stream_with_tools_shared<'a>(
        &'a self,
        cx: &CallCx,
        request: std::sync::Arc<LLMRequest>,
    ) -> PortFuture<'a, ProviderStream> {
        self.stream_with_tools(cx, std::sync::Arc::unwrap_or_clone(request))
    }

    /// `async def complete_structured(request, response_schema)` (`:605`).
    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        response_schema: serde_json::Map<String, serde_json::Value>,
    ) -> PortFuture<'a, LLMResponse>;

    /// `async def complete_text(request)` (`:619`).
    fn complete_text<'a>(&'a self, cx: &CallCx, request: LLMRequest)
    -> PortFuture<'a, LLMResponse>;

    /// `def count_tokens(text, model=None) -> int` (`:649`) — sync.
    fn count_tokens(&self, cx: &CallCx, text: &str, model: Option<&str>) -> Result<i64, PortError>;

    /// `IRequestTokenCounter` when the provider is one (`:655`); the
    /// reference asks with `isinstance` against the runtime-checkable
    /// Protocol.
    fn request_token_counter(&self) -> Option<&dyn RequestTokenCounter> {
        None
    }

    /// `IVisionCapability` when the provider is one (`:708`).
    fn vision(&self) -> Option<&dyn VisionCapability> {
        None
    }

    /// The host object behind the provider, when there is one: what the
    /// host's `engine.llm` becomes when the turn moves onto this provider.
    fn host_object(&self) -> Option<super::HostValue> {
        None
    }
}

/// `IRequestTokenCounter` (`contracts/llm.py:655`).
pub trait RequestTokenCounter: Send + Sync {
    /// `async def count_request_tokens(request) -> int | None` (`:677`).
    fn count_request_tokens<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, Option<i64>>;
}

/// `IVisionCapability` (`contracts/llm.py:708`).
pub trait VisionCapability: Send + Sync {
    /// `def vision_support(model=None) -> VisionSupport` (`:717`) — sync.
    fn vision_support(&self, cx: &CallCx, model: Option<&str>) -> Result<VisionSupport, PortError>;
}

/// `IProviderChain` (`contracts/llm.py:735`).
pub trait ProviderChain: Send + Sync {
    /// `def current() -> ILLMProvider` (`:759`) — sync.
    fn current(&self, cx: &CallCx) -> Result<Arc<dyn LlmProvider>, PortError>;
    /// `def current_model_name() -> str` (`:763`) — sync.
    fn current_model_name(&self, cx: &CallCx) -> Result<String, PortError>;
    /// `async def advance(*, reason) -> bool` (`:767`).
    fn advance<'a>(&'a self, cx: &CallCx, reason: &str) -> PortFuture<'a, bool>;
    /// `def attempted() -> Sequence[tuple[str, str]]` (`:777`) — sync.
    fn attempted(&self, cx: &CallCx) -> Result<Vec<(String, String)>, PortError>;
}

/// One rung of the summariser ladder the engine is built with
/// (`compaction_providers`; `runtime/context/session_compaction.py:233`): a
/// provider and the model to ask it for.
#[derive(Clone)]
pub struct Summariser {
    /// The provider.
    pub provider: Arc<dyn LlmProvider>,
    /// The model it is asked for.
    pub model: String,
    /// How reports name the rung; the model name when empty.
    pub label: String,
}

impl Summariser {
    /// The rung's name, for events and logs.
    pub fn name(&self) -> &str {
        if self.label.is_empty() {
            &self.model
        } else {
            &self.label
        }
    }
}

/// A provider stream of one kind, as the reference consumes it
/// (`runtime/query.py:13650-13665`): the first item decides the kind, and
/// later items of the other kind are dropped.
pub struct UniformStream {
    inner: ProviderStream,
    kind: Option<StreamKind>,
}

impl UniformStream {
    /// The stream `inner`, held to the kind of its first item.
    pub fn new(inner: ProviderStream) -> Self {
        Self { inner, kind: None }
    }

    /// The kind the first item chose; `None` before it, and for an empty
    /// stream.
    pub fn kind(&self) -> Option<StreamKind> {
        self.kind
    }

    /// The next item of the stream's kind; `Ok(None)` at the end.
    pub async fn next(&mut self, cx: &CallCx) -> Result<Option<StreamItem>, PortError> {
        loop {
            let Some(item) = self.inner.next(cx).await? else {
                return Ok(None);
            };
            match self.kind {
                None => {
                    self.kind = Some(item.kind());
                    return Ok(Some(item));
                }
                Some(kind) if kind == item.kind() => return Ok(Some(item)),
                Some(_) => continue,
            }
        }
    }

    /// `aclose()` of the provider's stream.
    pub async fn aclose(&mut self, cx: &CallCx) -> Result<(), PortError> {
        self.inner.aclose(cx).await
    }

    /// `aclose()` of the provider's stream as a stream cut
    /// ([`PortStream::aclose_cut`]).
    pub async fn aclose_cut(
        &mut self,
        cx: &CallCx,
        notice: &mut crate::contracts::llm::StreamCutNotice,
    ) -> Result<(), PortError> {
        self.inner.aclose_cut(cx, notice).await
    }
}
