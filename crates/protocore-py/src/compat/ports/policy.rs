// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Policies and observers of the host: `ITurnPolicy`,
//! `IResilienceClassifier`, `CacheObserverProtocol`, `IRequestManifestSink`,
//! `IReasoningEffortClassifier`, `ITurnContextProvider`.

use std::collections::BTreeMap;

use protocore::ports::contract::{
    EffortRequest, RequestManifest, ResilienceErrorClass, TurnContext, TurnContextRequest,
    TurnCoordinate, TurnEvent,
};
use protocore::ports::drive::{CallCx, PortStream};
use protocore::ports::policy::{
    CacheObserver, ReasoningEffortClassifier, RequestManifestSink, ResilienceClassifier,
    TurnContextProvider, TurnPolicy,
};
use protocore::ports::{PortError, PortFuture};
use pyo3::prelude::*;

use crate::compat::convert::{Args, FromHost};
use crate::compat::host::{HostObj, Shape, shape};
use crate::compat::ports::turn_context::{Synced, TurnArg};
use crate::compat::stream::{HostStream, read_value};

const TP_NAME: Shape = shape!(
    "protocore.contracts.turn_policy.ITurnPolicy",
    "name",
    Attr,
    [],
    []
);
const TP_COORDINATES: Shape = shape!(
    "protocore.contracts.turn_policy.ITurnPolicy",
    "coordinates",
    Attr,
    [],
    []
);
const TP_APPLY: Shape = shape!(
    "protocore.contracts.turn_policy.ITurnPolicy",
    "apply",
    Iter,
    ["turn"],
    []
);
const RC_CLASSIFY: Shape = shape!(
    "protocore.contracts.resilience.IResilienceClassifier",
    "classify_error_text",
    Sync,
    ["message"],
    ["tool_name"]
);
const CO_RECORD: Shape = shape!(
    "protocore.contracts.observability.CacheObserverProtocol",
    "record_run_cache_hit_rate",
    Sync,
    [],
    [
        "tenant_id",
        "cache_read_tokens",
        "prompt_tokens",
        "cache_breakpoint_count"
    ]
);
const MS_RECORD: Shape = shape!(
    "protocore.contracts.observability.IRequestManifestSink",
    "record_request_manifest",
    Async,
    [],
    ["manifest", "manifest_id", "bodies"]
);
const RE_CHOOSE: Shape = shape!(
    "protocore.contracts.reasoning_effort.IReasoningEffortClassifier",
    "choose_effort",
    Async,
    ["request"],
    []
);
const TC_CONTEXT: Shape = shape!(
    "protocore.contracts.turn_context.ITurnContextProvider",
    "turn_context",
    Async,
    ["request"],
    []
);

/// `ITurnPolicy` of the host.
pub(crate) struct PyTurnPolicy(pub(crate) HostObj);

impl FromHost for HostStream<TurnEvent> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        HostStream::new(value, read_value::<TurnEvent>)
    }
}

impl TurnPolicy for PyTurnPolicy {
    fn name(&self, cx: &CallCx) -> Result<String, PortError> {
        self.0.call_sync(cx, &TP_NAME, Args::new())
    }
    fn coordinates(&self, cx: &CallCx) -> Result<Vec<TurnCoordinate>, PortError> {
        self.0.call_sync(cx, &TP_COORDINATES, Args::new())
    }
    fn apply(
        &self,
        cx: &CallCx,
        turn: TurnContext,
    ) -> Result<Box<dyn PortStream<TurnEvent>>, PortError> {
        let (arg, write) = TurnArg::new(turn, cx.drive());
        let stream: HostStream<TurnEvent> =
            self.0
                .call_sync(cx, &TP_APPLY, Args::new().pos_with(arg))?;
        Ok(Box::new(Synced::new(Box::new(stream), write)))
    }
}

/// `IResilienceClassifier` of the host.
pub(crate) struct PyResilienceClassifier(pub(crate) HostObj);

impl ResilienceClassifier for PyResilienceClassifier {
    fn classify_error_text(
        &self,
        cx: &CallCx,
        message: &str,
        tool_name: Option<&str>,
    ) -> Result<Option<ResilienceErrorClass>, PortError> {
        self.0.call_sync(
            cx,
            &RC_CLASSIFY,
            Args::new()
                .pos(message.to_owned())
                .kw_opt("tool_name", tool_name.map(str::to_owned)),
        )
    }
}

/// `CacheObserverProtocol` of the host.
pub(crate) struct PyCacheObserver(pub(crate) HostObj);

impl CacheObserver for PyCacheObserver {
    fn record_run_cache_hit_rate(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        cache_read_tokens: i64,
        prompt_tokens: i64,
        cache_breakpoint_count: i64,
    ) -> Result<(), PortError> {
        self.0.call_sync(
            cx,
            &CO_RECORD,
            Args::new()
                .kw("tenant_id", tenant_id.to_owned())
                .kw("cache_read_tokens", cache_read_tokens)
                .kw("prompt_tokens", prompt_tokens)
                .kw("cache_breakpoint_count", cache_breakpoint_count),
        )
    }
}

/// `IRequestManifestSink` of the host.
pub(crate) struct PyRequestManifestSink(pub(crate) HostObj);

impl RequestManifestSink for PyRequestManifestSink {
    fn record_request_manifest<'a>(
        &'a self,
        cx: &CallCx,
        manifest: RequestManifest,
        manifest_id: &str,
        bodies: BTreeMap<String, Vec<u8>>,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &MS_RECORD,
            Args::new()
                .kw("manifest", manifest)
                .kw("manifest_id", manifest_id.to_owned())
                .kw("bodies", bodies),
        )
    }
}

/// `IReasoningEffortClassifier` of the host.
pub(crate) struct PyReasoningEffortClassifier(pub(crate) HostObj);

impl ReasoningEffortClassifier for PyReasoningEffortClassifier {
    fn choose_effort<'a>(
        &'a self,
        cx: &CallCx,
        request: EffortRequest,
    ) -> PortFuture<'a, Option<String>> {
        self.0.call_async(cx, &RE_CHOOSE, Args::new().pos(request))
    }
}

/// `ITurnContextProvider` of the host.
pub(crate) struct PyTurnContextProvider(pub(crate) HostObj);

impl TurnContextProvider for PyTurnContextProvider {
    fn turn_context<'a>(
        &'a self,
        cx: &CallCx,
        request: TurnContextRequest,
    ) -> PortFuture<'a, Option<String>> {
        self.0.call_async(cx, &TC_CONTEXT, Args::new().pos(request))
    }
}

pub(crate) const SHAPES: &[Shape] = &[
    TP_NAME,
    TP_COORDINATES,
    TP_APPLY,
    RC_CLASSIFY,
    CO_RECORD,
    MS_RECORD,
    RE_CHOOSE,
    TC_CONTEXT,
];
