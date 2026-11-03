// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `McpTransport` (`mcp/session.py:60`): how an MCP session reaches its
//! server.

use serde_json::{Map, Value};

use super::drive::CallCx;
use super::{PortError, PortFuture};

/// `McpTransport` (`mcp/session.py:60`).
pub trait McpTransport: Send + Sync {
    /// `async def open()` (`:70`).
    fn open<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()>;
    /// `async def send(message)` (`:72`).
    fn send<'a>(&'a self, cx: &CallCx, message: Map<String, Value>) -> PortFuture<'a, ()>;
    /// `async def receive() -> dict` (`:74`).
    fn receive<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, Map<String, Value>>;
    /// `def negotiated(protocol_version)` (`:76`) — sync.
    fn negotiated(&self, cx: &CallCx, protocol_version: &str) -> Result<(), PortError>;
    /// `async def close()` (`:78`).
    fn close<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()>;
}
