// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The HTTP client of the host, when the host brings one.
//!
//! `OpenAICompatibleProvider(client=...)` sends through a client the caller
//! owns (an `httpx.AsyncClient` with its own transport, mounts, auth or event
//! hooks); the provider never closes it. A [`Transport`] is that client for
//! the native provider: the same three operations the reference performs on
//! it - `post` (a whole answer), `open` (`send(stream=True)` and the lines of
//! the body) and closing a response - each one awaited in the task that
//! awaits the provider, through the [`Host`] of the call. Without one the
//! provider sends with its own `reqwest` client.
//!
//! What a transport raises is the host's exception: an `httpx.HTTPError` is
//! a failed request (`_transport_error`: a timeout is a timeout, a connection
//! that broke is `connection`), any other exception propagates as it is.

use bytes::Bytes;
use protocore::contracts::llm::{
    LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason as R,
};
use protocore::exec::cancel::IsCancelled;
use protocore::ports::{PortError, PortFuture};

use crate::host::Host;
use crate::provider::ProviderError;

/// What a host's client may read of a body before it stops: the limits of
/// the provider's `HttpOptions`, which the client applies as it reads (a
/// body is read piece by piece, decoded, and the reading stops at the limit),
/// not after the whole body is in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadLimits {
    /// The most bytes of a successful answer (`max_response_bytes`).
    pub response: usize,
    /// The most bytes of a refusal's body (`max_error_body_bytes`).
    pub refusal: usize,
    /// The most bytes of one line of a stream (`max_sse_event_bytes`).
    pub line: usize,
}

impl ReadLimits {
    /// The limits a client reads with.
    pub fn new(response: usize, refusal: usize, line: usize) -> Self {
        Self {
            response,
            refusal,
            line,
        }
    }
}

/// A body a host's client read, or the limit it stopped at.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostBody {
    /// The whole body, within its limit.
    Read(Bytes),
    /// The body passed its limit; the rest was not read.
    PastLimit,
}

/// A line of a stream a host's client read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostLine {
    /// The next line.
    Line(String),
    /// The body is over.
    End,
    /// The line passed [`ReadLimits::line`]; the rest was not read.
    PastLimit,
}

/// A whole answer: `client.post(...)`.
#[derive(Debug, Clone)]
pub struct Posted {
    /// The HTTP status.
    pub status: u16,
    /// Names and values in the order they came, a repeated name repeated.
    pub headers: Vec<(String, String)>,
    /// The body, or the limit it passed (`ReadLimits::response` for a
    /// status below 400, `ReadLimits::refusal` from 400).
    pub body: HostBody,
}

/// A response opened for streaming: `client.send(request, stream=True)`.
pub trait Opened: Send + Sync {
    /// The HTTP status.
    fn status(&self) -> u16;
    /// Names and values in the order they came, a repeated name repeated.
    fn headers(&self) -> Vec<(String, String)>;
    /// The next line of the body (`aiter_lines`), held to
    /// [`ReadLimits::line`].
    fn line(&self, host: &Host) -> PortFuture<'static, HostLine>;
    /// The rest of the body (`aread`), held to [`ReadLimits::refusal`].
    fn read(&self, host: &Host) -> PortFuture<'static, HostBody>;
    /// `aclose`.
    fn close(&self, host: &Host) -> PortFuture<'static, ()>;
}

/// The host's client.
pub trait Transport: Send + Sync {
    /// `client.post(url, content=body, headers=headers)`, the body read
    /// within `limits`.
    fn post(
        &self,
        host: &Host,
        url: &str,
        body: Bytes,
        headers: &[(String, String)],
        limits: ReadLimits,
    ) -> PortFuture<'static, Posted>;
    /// `client.send(request, stream=True)`, the body read within `limits`.
    fn open(
        &self,
        host: &Host,
        url: &str,
        body: Bytes,
        headers: &[(String, String)],
        limits: ReadLimits,
    ) -> PortFuture<'static, Box<dyn Opened>>;
}

/// `_transport_error` for an exception of the host's client: the call's
/// error when it is an `httpx.HTTPError`, the exception itself otherwise.
pub fn host_transport_error(endpoint_name: &str, error: PortError) -> ProviderError {
    let raised = error.raised();
    if error.is_cancelled() || !raised.is_instance("httpx.HTTPError") {
        return ProviderError::Host(error);
    }
    let class = raised
        .class()
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_owned();
    let text = raised.message().to_owned();
    let message = format!("{endpoint_name}: {class}: {text}");
    if raised.is_instance("httpx.TimeoutException") {
        return ProviderError::Llm(LlmError::new(
            LlmErrorKind::Timeout,
            message,
            None,
            Some(ProviderFailure::new(R::Timeout, true, text)),
        ));
    }
    let failure =
        protocore::contracts::llm::classify_transport_exception(raised).unwrap_or_else(|| {
            let reason = if raised.is_instance("httpx.TransportError") {
                R::Connection
            } else {
                R::Unknown
            };
            ProviderFailure::new(
                reason,
                true,
                if text.is_empty() { class.clone() } else { text },
            )
        });
    ProviderError::Llm(LlmError::new(
        LlmErrorKind::Provider,
        message,
        None,
        Some(failure),
    ))
}
