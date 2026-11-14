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

/// A whole answer: `client.post(...)`.
#[derive(Debug, Clone)]
pub struct Posted {
    /// The HTTP status.
    pub status: u16,
    /// Names and values in the order they came, a repeated name repeated.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Bytes,
}

/// A response opened for streaming: `client.send(request, stream=True)`.
pub trait Opened: Send + Sync {
    /// The HTTP status.
    fn status(&self) -> u16;
    /// Names and values in the order they came, a repeated name repeated.
    fn headers(&self) -> Vec<(String, String)>;
    /// The next line of the body (`aiter_lines`), `None` when it is over.
    fn line(&self, host: &Host) -> PortFuture<'static, Option<String>>;
    /// The rest of the body (`aread`).
    fn read(&self, host: &Host) -> PortFuture<'static, Bytes>;
    /// `aclose`.
    fn close(&self, host: &Host) -> PortFuture<'static, ()>;
}

/// The host's client.
pub trait Transport: Send + Sync {
    /// `client.post(url, content=body, headers=headers)`.
    fn post(
        &self,
        host: &Host,
        url: &str,
        body: Bytes,
        headers: &[(String, String)],
    ) -> PortFuture<'static, Posted>;
    /// `client.send(request, stream=True)`.
    fn open(
        &self,
        host: &Host,
        url: &str,
        body: Bytes,
        headers: &[(String, String)],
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
