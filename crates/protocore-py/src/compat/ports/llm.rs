// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The model provider of the host: `ILLMProvider`, its optional
//! capabilities, `IProviderChain`.

use std::sync::Arc;

use protocore::ports::contract::{
    LLMRequest, LLMResponse, LLMStreamEvent, ProviderDelta, VisionSupport,
};
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{
    LlmProvider, ProviderChain, ProviderStream, RequestTokenCounter, StreamItem, VisionCapability,
};
use protocore::ports::{PortError, PortFuture};
use pyo3::prelude::*;
use serde_json::{Map, Value};

use crate::compat::convert::{Args, FromHost, facade_class, model_from_host};
use crate::compat::host::{HostObj, Shape, shape};
use crate::compat::stream::{HostStream, Item};

const LP_STREAM: Shape = shape!(
    "protocore.contracts.llm.ILLMProvider",
    "stream_with_tools",
    MaybeAsync,
    ["request"],
    []
);
const LP_STRUCTURED: Shape = shape!(
    "protocore.contracts.llm.ILLMProvider",
    "complete_structured",
    Async,
    ["request", "response_schema"],
    []
);
const LP_TEXT: Shape = shape!(
    "protocore.contracts.llm.ILLMProvider",
    "complete_text",
    Async,
    ["request"],
    []
);
const LP_COUNT: Shape = shape!(
    "protocore.contracts.llm.ILLMProvider",
    "count_tokens",
    Sync,
    ["text", "model"],
    []
);
const RT_COUNT: Shape = shape!(
    "protocore.contracts.llm.IRequestTokenCounter",
    "count_request_tokens",
    Async,
    ["request"],
    []
);
const VC_SUPPORT: Shape = shape!(
    "protocore.contracts.llm.IVisionCapability",
    "vision_support",
    Sync,
    ["model"],
    []
);
const PC_CURRENT: Shape = shape!(
    "protocore.contracts.llm.IProviderChain",
    "current",
    Sync,
    [],
    []
);
const PC_MODEL: Shape = shape!(
    "protocore.contracts.llm.IProviderChain",
    "current_model_name",
    Sync,
    [],
    []
);
const PC_ADVANCE: Shape = shape!(
    "protocore.contracts.llm.IProviderChain",
    "advance",
    Async,
    [],
    ["reason"]
);
const PC_ATTEMPTED: Shape = shape!(
    "protocore.contracts.llm.IProviderChain",
    "attempted",
    Sync,
    [],
    []
);

const DELTA: &str = "protocore.contracts.llm.ProviderDelta";
const EVENT: &str = "protocore.contracts.llm.LLMStreamEvent";

/// `ILLMProvider` of the host. Whether it is also an `IRequestTokenCounter`
/// or an `IVisionCapability` is read when it becomes a port, the way the
/// reference's `isinstance` against those runtime-checkable Protocols reads
/// it: by the presence of the method.
pub(crate) struct PyLlmProvider {
    pub(crate) host: HostObj,
    pub(crate) counts_requests: bool,
    pub(crate) vision: bool,
}

impl PyLlmProvider {
    pub(crate) fn new(obj: &Bound<'_, PyAny>) -> Self {
        let has = |name: &str| obj.getattr(name).map(|m| m.is_callable()).unwrap_or(false);
        Self {
            counts_requests: has("count_request_tokens"),
            vision: has("vision_support"),
            host: HostObj::new(obj),
        }
    }
}

/// A request of a drive, handed to the host's provider: each message the
/// engine's history holds is the history's own object (made now when
/// nothing asked for it yet), as the reference's request holds the
/// history's own messages (`messages=[system, *history]`), so a change the
/// provider makes in place reaches the history whether or not the host read
/// `engine.history` before; the other messages (the system message, a
/// repaired pairing) are new objects over the request's own values. Nothing
/// is dumped and parsed
/// ([`llm_request_to_host`](crate::compat::convert::llm_request_to_host)).
struct TurnRequest {
    request: Arc<LLMRequest>,
    drive: protocore::ports::drive::DriveId,
}

impl TurnRequest {
    fn new(cx: &CallCx, request: LLMRequest) -> Self {
        Self::shared(cx, Arc::new(request))
    }

    fn shared(cx: &CallCx, request: Arc<LLMRequest>) -> Self {
        Self {
            request,
            drive: cx.drive(),
        }
    }
}

impl crate::compat::convert::ToHost for TurnRequest {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let history = match crate::bind::policies::turn_engine::engine_of(py, self.drive)? {
            Some(engine) => match engine.cast::<crate::engine::core::QueryEngineCore>() {
                Ok(core) => core.get().history_object(py)?,
                Err(_) => None,
            },
            None => None,
        };
        let members = history
            .as_ref()
            .map(|history| history.borrow().members())
            .unwrap_or_default();
        let known =
            |py: Python<'_>, message: &Arc<protocore::contracts::types::Message>| match &history {
                Some(history) if members.contains(&crate::engine::history::key(message)) => {
                    history.borrow().object_of(py, message).map(Some)
                }
                _ => Ok(None),
            };
        crate::compat::convert::llm_request_to_host(py, self.request, &known)
    }
}

impl LlmProvider for PyLlmProvider {
    fn host_object(&self) -> Option<protocore::ports::HostValue> {
        Some(protocore::ports::HostValue::new(
            crate::compat::convert::PyHost(self.host.shared()),
        ))
    }
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        // A coroutine the call returns is awaited in the consumer's task
        // (`query.py:13639-13640`); an async iterator is the stream itself.
        self.host.call_async(
            cx,
            &LP_STREAM,
            Args::new().pos(TurnRequest::new(cx, request)),
        )
    }
    fn stream_with_tools_shared<'a>(
        &'a self,
        cx: &CallCx,
        request: Arc<LLMRequest>,
    ) -> PortFuture<'a, ProviderStream> {
        self.host.call_async(
            cx,
            &LP_STREAM,
            Args::new().pos(TurnRequest::shared(cx, request)),
        )
    }
    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        response_schema: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        self.host.call_async(
            cx,
            &LP_STRUCTURED,
            Args::new()
                .pos(TurnRequest::new(cx, request))
                .pos(response_schema),
        )
    }
    fn complete_text<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        self.host
            .call_async(cx, &LP_TEXT, Args::new().pos(TurnRequest::new(cx, request)))
    }
    fn count_tokens(&self, cx: &CallCx, text: &str, model: Option<&str>) -> Result<i64, PortError> {
        self.host.call_sync(
            cx,
            &LP_COUNT,
            Args::new()
                .pos(text.to_owned())
                .pos(model.map(str::to_owned)),
        )
    }
    fn request_token_counter(&self) -> Option<&dyn RequestTokenCounter> {
        self.counts_requests
            .then_some(self as &dyn RequestTokenCounter)
    }
    fn vision(&self) -> Option<&dyn VisionCapability> {
        self.vision.then_some(self as &dyn VisionCapability)
    }
}

impl RequestTokenCounter for PyLlmProvider {
    fn count_request_tokens<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, Option<i64>> {
        self.host
            .call_async(cx, &RT_COUNT, Args::new().pos(request))
    }
}

impl VisionCapability for PyLlmProvider {
    fn vision_support(&self, cx: &CallCx, model: Option<&str>) -> Result<VisionSupport, PortError> {
        self.host
            .call_sync(cx, &VC_SUPPORT, Args::new().pos(model.map(str::to_owned)))
    }
}

/// One item of a provider's stream, told apart the way the reference tells
/// it (`isinstance` against the two classes, `query.py:13650-13665`). An
/// item of neither kind ends the stream when it comes first - with the
/// reference's warning - and is dropped later.
fn read_stream_item(value: &Bound<'_, PyAny>, first: bool) -> PyResult<Item<StreamItem>> {
    let py = value.py();
    // An instance of the extension's own class: its value, without a dump
    // and a parse (every item of every host stream comes here).
    if let Some(event) = crate::types::contracts::llm::plain_stream_event(value) {
        return Ok(Item::Value(StreamItem::Event(event)));
    }
    if let Some(delta) = crate::types::contracts::llm::plain_provider_delta(value) {
        return Ok(Item::Value(StreamItem::Delta(delta)));
    }
    if value.is_instance(&facade_class(py, DELTA)?)? {
        return Ok(Item::Value(StreamItem::Delta(model_from_host::<
            ProviderDelta,
        >(value, DELTA)?)));
    }
    if value.is_instance(&facade_class(py, EVENT)?)? {
        return Ok(Item::Value(StreamItem::Event(model_from_host::<
            LLMStreamEvent,
        >(value, EVENT)?)));
    }
    if first {
        let name: String = value
            .get_type()
            .getattr("__name__")
            .and_then(|n| n.extract())
            .unwrap_or_default();
        tracing::warn!(
            py_logger = "protocore.runtime.query",
            "unknown LLM stream item type: {name}"
        );
        return Ok(Item::End);
    }
    Ok(Item::Skip)
}

impl FromHost for ProviderStream {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Box::new(HostStream::new(value, read_stream_item)?))
    }
}

/// `IProviderChain` of the host.
pub(crate) struct PyProviderChain(pub(crate) HostObj);

impl ProviderChain for PyProviderChain {
    fn current(&self, cx: &CallCx) -> Result<Arc<dyn LlmProvider>, PortError> {
        self.0.call_sync(cx, &PC_CURRENT, Args::new())
    }
    fn current_model_name(&self, cx: &CallCx) -> Result<String, PortError> {
        self.0.call_sync(cx, &PC_MODEL, Args::new())
    }
    fn advance<'a>(&'a self, cx: &CallCx, reason: &str) -> PortFuture<'a, bool> {
        self.0
            .call_async(cx, &PC_ADVANCE, Args::new().kw("reason", reason.to_owned()))
    }
    fn attempted(&self, cx: &CallCx) -> Result<Vec<(String, String)>, PortError> {
        self.0.call_sync(cx, &PC_ATTEMPTED, Args::new())
    }
}

impl FromHost for Arc<dyn LlmProvider> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        crate::compat::detect::llm(value)
    }
}

pub(crate) const SHAPES: &[Shape] = &[
    LP_STREAM,
    LP_STRUCTURED,
    LP_TEXT,
    LP_COUNT,
    RT_COUNT,
    VC_SUPPORT,
    PC_CURRENT,
    PC_MODEL,
    PC_ADVANCE,
    PC_ATTEMPTED,
];
