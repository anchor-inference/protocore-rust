// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The HTTP client of the native provider: how it is built from an
//! [`EndpointSpec`] and how a failure to get an answer becomes the error the
//! reference raises for it (`provider.py:_transport_error`).
//!
//! Timeouts come from the endpoint, as `httpx.Timeout(timeout_seconds,
//! connect=connect_timeout_seconds)` does: the connect timeout bounds the
//! connection, the other is a per-read bound (the longest wait for the next
//! piece of a response), not a deadline on the whole request. TLS trusts the
//! system roots, plus the bundle of `HttpOptions::ca_file`. Retries are not
//! made here: the turn retries by the verdict a failure carries.

use std::collections::BTreeMap;
use std::time::Duration;

use protocore::contracts::llm::{
    LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason as R,
};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::spec::EndpointSpec;

/// Why a client could not be built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    #[error("ca_file {path:?} could not be read: {source}")]
    /// The `ca_file` could not be read.
    CaFile {
        /// The path that was given.
        path: String,
        /// The I/O error.
        source: std::io::Error,
    },
    #[error("ca_file {path:?} holds no usable certificate: {source}")]
    /// The `ca_file` was read but holds no certificate the client can use.
    CaCertificate {
        /// The path that was given.
        path: String,
        /// The client's error.
        source: reqwest::Error,
    },
    #[error("proxy {url:?} is not usable: {source}")]
    /// An explicit `proxy` URL is not usable.
    Proxy {
        /// The URL that was given.
        url: String,
        /// The client's error.
        source: reqwest::Error,
    },
    #[error("{0}")]
    /// The proxy settings of the environment could not be read.
    Environment(#[from] crate::proxy::ProxyError),
    #[error("SSL_CERT_FILE {path:?} could not be used: {detail}")]
    /// `SSL_CERT_FILE` names a file the client cannot use.
    CertFile {
        /// The path the variable names.
        path: String,
        /// Why it was refused.
        detail: String,
    },
    #[error("the HTTP client could not be built: {0}")]
    /// The client could not be built for any other reason.
    Build(#[from] reqwest::Error),
}

fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value).unwrap_or(Duration::MAX)
}

/// The client for `endpoint`: connect and read timeouts from the spec, the
/// trust roots, HTTP/1.1 unless `http2` is asked for, the proxy, and no
/// redirects followed.
///
/// The roots are the system's plus the bundle of `ca_file`; with `trust_env`
/// `SSL_CERT_FILE`, or failing that `SSL_CERT_DIR`, replaces the system's, as
/// it does `certifi`'s in `httpx`. The proxy is `http.proxy` for every
/// request when given, else - with `trust_env` - the one `httpx` would pick
/// from the environment for `base_url` ([`crate::proxy`]).
pub fn build_client(endpoint: &EndpointSpec) -> Result<reqwest::Client, ClientError> {
    build_client_in(endpoint, &crate::proxy::process_env())
}

/// [`build_client`] over an explicit environment.
pub fn build_client_in(
    endpoint: &EndpointSpec,
    vars: &[(String, String)],
) -> Result<reqwest::Client, ClientError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(seconds(endpoint.connect_timeout_seconds))
        .read_timeout(seconds(endpoint.timeout_seconds))
        // `httpx.AsyncClient()` does not follow redirects: a 3xx is the
        // reply, and the request body (the whole history) never leaves for
        // an address the endpoint did not name.
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if !endpoint.http.http2 {
        builder = builder.http1_only();
    }
    let proxy = match endpoint.http.proxy.as_deref().filter(|p| !p.is_empty()) {
        Some(explicit) => Some(explicit.to_owned()),
        None if endpoint.http.trust_env => crate::proxy::proxy_for(&endpoint.base_url, vars)?,
        None => None,
    };
    if let Some(proxy) = proxy {
        let made = reqwest::Proxy::all(&proxy).map_err(|source| ClientError::Proxy {
            url: proxy.clone(),
            source,
        })?;
        builder = builder.proxy(made);
    }
    if endpoint.http.trust_env
        && let Some(roots) = env_roots(vars)?
    {
        builder = builder.tls_certs_only(roots);
    }
    if let Some(path) = endpoint.http.ca_file.as_deref().filter(|p| !p.is_empty()) {
        let pem = std::fs::read(path).map_err(|source| ClientError::CaFile {
            path: path.to_owned(),
            source,
        })?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|source| {
            ClientError::CaCertificate {
                path: path.to_owned(),
                source,
            }
        })?;
        builder = builder.tls_certs_merge(certs);
    }
    Ok(builder.build()?)
}

/// The roots `SSL_CERT_FILE` (a PEM bundle) or `SSL_CERT_DIR` (a directory of
/// them) name, which stand in for the default ones; `None` when neither is
/// set.
fn env_roots(vars: &[(String, String)]) -> Result<Option<Vec<reqwest::Certificate>>, ClientError> {
    let get = |name: &str| {
        vars.iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    };
    if let Some(path) = get("SSL_CERT_FILE") {
        let fail = |detail: String| ClientError::CertFile {
            path: path.to_owned(),
            detail,
        };
        let pem = std::fs::read(path).map_err(|e| fail(e.to_string()))?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| fail(e.to_string()))?;
        return Ok(Some(certs));
    }
    if let Some(dir) = get("SSL_CERT_DIR") {
        let mut certs = Vec::new();
        let entries = std::fs::read_dir(dir).map_err(|e| ClientError::CertFile {
            path: dir.to_owned(),
            detail: e.to_string(),
        })?;
        for entry in entries.flatten() {
            if let Ok(pem) = std::fs::read(entry.path())
                && let Ok(found) = reqwest::Certificate::from_pem_bundle(&pem)
            {
                certs.extend(found);
            }
        }
        return Ok(Some(certs));
    }
    Ok(None)
}

/// Whether a transport failure sits under `error`: `reqwest` reports a body
/// that broke in the middle as a decoding failure wrapping a body one, and
/// `httpx` calls that a transport error, not a `DecodingError`.
fn broke_in_transit(error: &reqwest::Error) -> bool {
    if error.is_body() || error.is_connect() || error.is_request() {
        return true;
    }
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if let Some(inner) = cause.downcast_ref::<reqwest::Error>()
            && (inner.is_body() || inner.is_connect())
        {
            return true;
        }
        source = cause.source();
    }
    false
}

/// The name `httpx` gives the exception for this failure (`type(exc).__name__`
/// in the message the reference builds).
fn python_name(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        if error.is_connect() {
            "ConnectTimeout"
        } else {
            "ReadTimeout"
        }
    } else if error.is_connect() {
        "ConnectError"
    } else if broke_in_transit(error)
        || describe(error).contains("connection closed before message completed")
    {
        // A message cut off before its end is a protocol error to `httpx`.
        let described = describe(error);
        if described.contains("unexpected EOF")
            || described.contains("incomplete")
            || described.contains("connection closed before message completed")
        {
            "RemoteProtocolError"
        } else {
            "ReadError"
        }
    } else if error.is_decode() {
        "DecodingError"
    } else if error.is_redirect() {
        "TooManyRedirects"
    } else {
        "ReadError"
    }
}

/// `str(exc)` as `httpx` gives it where the text can be matched: a timeout
/// says nothing, an OS error reads `[Errno N] strerror`, a message cut off
/// reads as `h11` words it.
fn httpx_text(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return String::new();
    }
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>()
            && let Some(errno) = io.raw_os_error()
        {
            let shown = io.to_string();
            let text = shown
                .strip_suffix(&format!(" (os error {errno})"))
                .unwrap_or(&shown);
            return format!("[Errno {errno}] {text}");
        }
        source = cause.source();
    }
    let described = describe(error);
    if described.contains("connection closed before message completed") {
        return "Server disconnected without sending a response.".to_owned();
    }
    if broke_in_transit(error)
        && (described.contains("unexpected EOF") || described.contains("incomplete"))
    {
        return "peer closed connection without sending complete message body (incomplete chunked read)".to_owned();
    }
    described
}

/// The text of the failure with its causes.
fn describe(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let said = cause.to_string();
        if !text.contains(&said) {
            text.push_str(": ");
            text.push_str(&said);
        }
        source = cause.source();
    }
    text
}

/// What a body is read as when it is refused for its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BodyPart {
    /// A whole response body (`HttpOptions::max_response_bytes`).
    Response,
    /// The body of a refusal (`HttpOptions::max_error_body_bytes`).
    Refusal,
    /// One event of a stream (`HttpOptions::max_sse_event_bytes`).
    Event,
}

impl BodyPart {
    fn said(self) -> (&'static str, &'static str) {
        match self {
            Self::Response => ("response body", "max_response_bytes"),
            Self::Refusal => ("body of the refusal", "max_error_body_bytes"),
            Self::Event => ("event of the stream", "max_sse_event_bytes"),
        }
    }
}

/// The error for a response that passed one of the body limits of
/// `HttpOptions`: an `LLMProviderError`, as a broken transfer is. A server
/// that sends this much once sends it again, so it is not retryable.
pub fn too_large(endpoint_name: &str, part: BodyPart, limit: usize) -> LlmError {
    let (what, option) = part.said();
    let detail = format!("the {what} passed {limit} bytes (HttpOptions.{option})");
    LlmError::new(
        LlmErrorKind::Provider,
        format!("{endpoint_name}: {detail}; the rest was not read"),
        None,
        Some(ProviderFailure::new(R::ServerError, false, detail)),
    )
}

/// Why a body was not read whole.
#[derive(Debug)]
#[non_exhaustive]
pub enum BodyError {
    /// The transfer failed.
    Http(reqwest::Error),
    /// The body passed the limit; what is left was not read.
    TooLarge,
}

impl From<reqwest::Error> for BodyError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

/// A body read to its end, chunk by chunk, refused once it passes `limit`
/// bytes (decoded bytes: a compressed body is counted as it unpacks). A
/// `Content-Length` past the limit is refused before a byte is read.
pub async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<bytes::Bytes, BodyError> {
    if response
        .content_length()
        .is_some_and(|length| usize::try_from(length).map_or(true, |length| length > limit))
        && response
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .is_none()
    {
        return Err(BodyError::TooLarge);
    }
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > limit {
            return Err(BodyError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// The first `limit` bytes of a body (decoded bytes), the rest not read: a
/// refusal is classified by its status and the head of its text, so a long
/// error page (a proxy's HTML) keeps the verdict its status gives it.
pub async fn read_head(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<bytes::Bytes, reqwest::Error> {
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = response.chunk().await? {
        let room = limit - body.len();
        if chunk.len() >= room {
            body.extend_from_slice(&chunk[..room]);
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// `_transport_error`: the error for a request that never got an answer,
/// verdict attached. A timeout is a timeout; a connection that could not be
/// made, was reset, or broke mid-stream is `connection`, so a dead endpoint
/// moves the run to the next provider instead of ending it.
pub fn transport_error(endpoint_name: &str, error: &reqwest::Error) -> LlmError {
    let detail = httpx_text(error);
    let message = format!("{endpoint_name}: {}: {detail}", python_name(error));
    if error.is_timeout() {
        return LlmError::new(
            LlmErrorKind::Timeout,
            message,
            None,
            Some(ProviderFailure::new(R::Timeout, true, detail)),
        );
    }
    // Not a transport failure of `httpx` (a body that does not decode, too
    // many redirects): nothing says where it came from.
    let reason = if (error.is_decode() && !broke_in_transit(error))
        || error.is_redirect()
        || error.is_builder()
    {
        R::Unknown
    } else {
        R::Connection
    };
    let detail = if detail.is_empty() {
        python_name(error).to_owned()
    } else {
        detail
    };
    LlmError::new(
        LlmErrorKind::Provider,
        message,
        None,
        Some(ProviderFailure::new(reason, true, detail)),
    )
}

/// The headers of a response as the reference reads them: names in lower
/// case, the values of a repeated one joined with `, `.
pub fn header_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in headers {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        out.entry(name.as_str().to_owned())
            .and_modify(|joined| {
                joined.push_str(", ");
                joined.push_str(&value);
            })
            .or_insert(value);
    }
    out
}

/// A request header set built from `(name, value)` pairs. Names that differ
/// only in case are different keys of the reference's dict and are both sent.
pub fn request_header_map(pairs: &[(String, String)]) -> Result<HeaderMap, String> {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| format!("invalid header name {name:?}: {error}"))?;
        let value = HeaderValue::from_str(value)
            .map_err(|error| format!("invalid value of header {name}: {error}"))?;
        map.append(name, value);
    }
    Ok(map)
}

/// `builder` with every header of `headers`, a repeated name included
/// (`RequestBuilder::headers` keeps only one value of a name).
pub fn with_headers(
    mut builder: reqwest::RequestBuilder,
    headers: &HeaderMap,
) -> reqwest::RequestBuilder {
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder
}
