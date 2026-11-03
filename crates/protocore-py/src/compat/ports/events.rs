// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The host's event stream (`IEventStream`), its run's cancel event
//! (`RunScopedState.cancel_event`), the MCP transport and the prompt
//! provider.

use protocore::ports::contract::Event;
use protocore::ports::drive::{CallCx, CancelEventPort, EventStream, PortStream};
use protocore::ports::mcp::McpTransport;
use protocore::ports::prompts::PromptTemplateProvider;
use protocore::ports::{PortError, PortFuture};
use pyo3::prelude::*;
use serde_json::{Map, Value};

use crate::compat::convert::{Args, FromHost};
use crate::compat::host::{HostObj, Shape, shape};
use crate::compat::stream::{HostStream, read_value};

const ES_EMIT: Shape = shape!(
    "protocore.contracts.events.IEventStream",
    "emit",
    Async,
    ["event"],
    []
);
const ES_SUBSCRIBE: Shape = shape!(
    "protocore.contracts.events.IEventStream",
    "subscribe",
    Iter,
    ["run_id", "tenant_id"],
    ["from_event_id"]
);
const ES_TRIM: Shape = shape!(
    "protocore.contracts.events.IEventStream",
    "trim",
    Async,
    ["run_id", "tenant_id"],
    ["max_len"]
);
const CE_IS_SET: Shape = shape!("asyncio.locks.Event", "is_set", Sync, [], []);
const CE_WAIT: Shape = shape!("asyncio.locks.Event", "wait", Async, [], []);
const MC_OPEN: Shape = shape!("protocore.mcp.session.McpTransport", "open", Async, [], []);
const MC_SEND: Shape = shape!(
    "protocore.mcp.session.McpTransport",
    "send",
    Async,
    ["message"],
    []
);
const MC_RECEIVE: Shape = shape!(
    "protocore.mcp.session.McpTransport",
    "receive",
    Async,
    [],
    []
);
const MC_NEGOTIATED: Shape = shape!(
    "protocore.mcp.session.McpTransport",
    "negotiated",
    Sync,
    ["protocol_version"],
    []
);
const MC_CLOSE: Shape = shape!("protocore.mcp.session.McpTransport", "close", Async, [], []);
const PT_RENDER: Shape = shape!(
    "protocore.contracts.prompts.IPromptTemplateProvider",
    "render",
    Sync,
    ["name", "context"],
    []
);

/// `IEventStream` of the host.
pub(crate) struct PyEventStream(pub(crate) HostObj);

impl FromHost for HostStream<Event> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        HostStream::new(value, read_value::<Event>)
    }
}

impl EventStream for PyEventStream {
    fn emit<'a>(&'a self, cx: &CallCx, event: Event) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &ES_EMIT, Args::new().pos(event))
    }
    fn subscribe(
        &self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<&str>,
    ) -> Result<Box<dyn PortStream<Event>>, PortError> {
        let stream: HostStream<Event> = self.0.call_sync(
            cx,
            &ES_SUBSCRIBE,
            Args::new()
                .pos(run_id.to_owned())
                .pos(tenant_id.to_owned())
                .kw_opt("from_event_id", from_event_id.map(str::to_owned)),
        )?;
        Ok(Box::new(stream))
    }
    fn trim<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        max_len: i64,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &ES_TRIM,
            Args::new()
                .pos(run_id.to_owned())
                .pos(tenant_id.to_owned())
                .kw("max_len", max_len),
        )
    }
}

/// The run's `cancel_event`: an `asyncio.Event` of the host. Waiting on it
/// is a task of the host, as in the reference's race of a tool against it
/// (`runtime/tool_dispatch.py:280-340`).
pub(crate) struct PyCancelEvent(pub(crate) HostObj);

impl CancelEventPort for PyCancelEvent {
    fn is_set(&self, cx: &CallCx) -> Result<bool, PortError> {
        self.0.call_sync(cx, &CE_IS_SET, Args::new())
    }
    fn wait<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()> {
        self.0.call_task(cx, &CE_WAIT, Args::new())
    }
}

/// `McpTransport` of the host.
pub(crate) struct PyMcpTransport(pub(crate) HostObj);

impl McpTransport for PyMcpTransport {
    fn open<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &MC_OPEN, Args::new())
    }
    fn send<'a>(&'a self, cx: &CallCx, message: Map<String, Value>) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &MC_SEND, Args::new().pos(message))
    }
    fn receive<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, Map<String, Value>> {
        self.0.call_async(cx, &MC_RECEIVE, Args::new())
    }
    fn negotiated(&self, cx: &CallCx, protocol_version: &str) -> Result<(), PortError> {
        self.0.call_sync(
            cx,
            &MC_NEGOTIATED,
            Args::new().pos(protocol_version.to_owned()),
        )
    }
    fn close<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &MC_CLOSE, Args::new())
    }
}

/// `IPromptTemplateProvider` of the host.
pub(crate) struct PyPromptProvider(pub(crate) HostObj);

impl PromptTemplateProvider for PyPromptProvider {
    fn render(
        &self,
        cx: &CallCx,
        name: &str,
        context: Option<&Map<String, Value>>,
    ) -> Result<String, PortError> {
        self.0.call_sync(
            cx,
            &PT_RENDER,
            Args::new().pos(name.to_owned()).pos(context.cloned()),
        )
    }
}

pub(crate) const SHAPES: &[Shape] = &[
    ES_EMIT,
    ES_SUBSCRIBE,
    ES_TRIM,
    CE_IS_SET,
    CE_WAIT,
    MC_OPEN,
    MC_SEND,
    MC_RECEIVE,
    MC_NEGOTIATED,
    MC_CLOSE,
    PT_RENDER,
];
