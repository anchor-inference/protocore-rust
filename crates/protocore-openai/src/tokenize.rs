// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/openai_compat/tokenize.py @ 0e80b0c:
//! counting a chat-completions body on the server that will serve it (vLLM's
//! `/tokenize`, llama.cpp's `/apply-template` then `/tokenize`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use protocore::contracts::llm::{
    LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason as R,
};
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};

use crate::host::Host;
use crate::http::{BodyError, BodyPart, read_limited, too_large, transport_error, with_headers};
use crate::provider::ProviderError;
use crate::spec::TokenizeDialect;
use crate::transport::{HostBody, ReadLimits, Transport};
use crate::util::{as_int, head, json_loads, truthy};

/// Statuses that mean the route is not there, as opposed to a request it
/// refused.
const NO_ROUTE: &[u16] = &[404, 405, 501];

/// Body fields that change what the template renders.
const RENDERING_FIELDS: &[&str] = &["tools", "chat_template_kwargs"];

/// `TokenizeCounter`.
pub struct TokenizeCounter {
    client: reqwest::Client,
    transport: Option<Arc<dyn Transport>>,
    root: String,
    dialect: TokenizeDialect,
    headers: HeaderMap,
    endpoint_name: String,
    unavailable: AtomicBool,
    max_response_bytes: usize,
}

impl TokenizeCounter {
    /// A counter for the route at `root`, sending through `transport` when the host has its own client.
    pub fn new(
        client: reqwest::Client,
        transport: Option<Arc<dyn Transport>>,
        root: &str,
        dialect: TokenizeDialect,
        headers: HeaderMap,
        endpoint_name: &str,
    ) -> Self {
        Self {
            client,
            transport,
            root: root.trim_end_matches('/').to_owned(),
            dialect,
            headers,
            endpoint_name: endpoint_name.to_owned(),
            unavailable: AtomicBool::new(false),
            max_response_bytes: crate::spec::DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    /// The most bytes of an answer read (`HttpOptions::max_response_bytes`).
    #[must_use]
    pub fn with_max_response_bytes(mut self, limit: usize) -> Self {
        self.max_response_bytes = limit;
        self
    }

    /// `available`: `false` once the server has said it has no counting route.
    pub fn available(&self) -> bool {
        !self.unavailable.load(Ordering::Relaxed)
    }

    /// `count`: the prompt tokens `body` renders to, or `None` when the
    /// server cannot count.
    pub async fn count(
        &self,
        host: &Host,
        body: &Map<String, Value>,
    ) -> Result<Option<i64>, ProviderError> {
        if !self.available() {
            return Ok(None);
        }
        let mut rendering = Map::new();
        for key in RENDERING_FIELDS {
            if let Some(value) = body.get(*key).filter(|value| truthy(value)) {
                rendering.insert((*key).to_owned(), value.clone());
            }
        }
        let messages = body
            .get("messages")
            .filter(|value| truthy(value))
            .cloned()
            .unwrap_or_else(|| json!([]));
        if self.dialect == TokenizeDialect::Vllm {
            let mut payload = Map::new();
            payload.insert(
                "model".into(),
                body.get("model").cloned().unwrap_or(Value::Null),
            );
            payload.insert("messages".into(), messages);
            payload.insert("add_generation_prompt".into(), Value::Bool(true));
            payload.extend(rendering);
            let Some(data) = self.post(host, "/tokenize", &payload).await? else {
                return Ok(None);
            };
            if let Some(count) = data
                .get("count")
                .filter(|count| !count.is_boolean())
                .and_then(as_int)
            {
                return Ok(Some(count));
            }
            return Ok(token_list_length(&data));
        }
        let mut payload = Map::new();
        payload.insert("messages".into(), messages);
        payload.extend(rendering);
        let Some(rendered) = self.post(host, "/apply-template", &payload).await? else {
            return Ok(None);
        };
        let Some(Value::String(prompt)) = rendered.get("prompt") else {
            return Err(self.failure("the template route returned no prompt").into());
        };
        let mut payload = Map::new();
        payload.insert("content".into(), Value::String(prompt.clone()));
        payload.insert("add_special".into(), Value::Bool(true));
        let Some(counted) = self.post(host, "/tokenize", &payload).await? else {
            return Ok(None);
        };
        Ok(token_list_length(&counted))
    }

    async fn post(
        &self,
        host: &Host,
        path: &str,
        payload: &Map<String, Value>,
    ) -> Result<Option<Map<String, Value>>, ProviderError> {
        let body = Bytes::from(
            protocore::json_utils::marker::document_to_vec(payload).unwrap_or_default(),
        );
        let (status, text) = if let Some(transport) = &self.transport {
            let pairs: Vec<(String, String)> = self
                .headers
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_owned(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect();
            // `await self._client.post(...)`: what the client raises is not
            // wrapped, as the reference's counter does not.
            let limit = self.max_response_bytes;
            let posted = host
                .call(transport.post(
                    host,
                    &format!("{}{path}", self.root),
                    body,
                    &pairs,
                    ReadLimits::new(limit, limit, limit),
                ))
                .await?;
            match posted.body {
                HostBody::Read(body) if body.len() <= limit => (posted.status, body),
                _ => {
                    return Err(too_large(&self.endpoint_name, BodyPart::Response, limit).into());
                }
            }
        } else {
            let reply = host
                .guarded(async {
                    let response = with_headers(
                        self.client.post(format!("{}{path}", self.root)),
                        &self.headers,
                    )
                    .body(body)
                    .send()
                    .await?;
                    let status = response.status().as_u16();
                    let text = read_limited(response, self.max_response_bytes).await?;
                    Ok::<_, BodyError>((status, text))
                })
                .await?;
            reply.map_err(|error| match error {
                BodyError::Http(error) => transport_error(&self.endpoint_name, &error),
                BodyError::TooLarge => too_large(
                    &self.endpoint_name,
                    BodyPart::Response,
                    self.max_response_bytes,
                ),
            })?
        };
        let text = String::from_utf8_lossy(&text).into_owned();
        if NO_ROUTE.contains(&status) {
            self.unavailable.store(true, Ordering::Relaxed);
            tracing::info!(
                "{} has no {path} route (HTTP {status}); exact request counts are off for it",
                self.root
            );
            return Ok(None);
        }
        if status >= 400 {
            return Err(self
                .failure(&format!("HTTP {status} from {path}: {}", head(&text, 200)))
                .into());
        }
        match json_loads(&text) {
            None => Err(self
                .failure(&format!("{path} answered with something that is not JSON"))
                .into()),
            Some(Value::Object(map)) => Ok(Some(map)),
            Some(other) => Err(self
                .failure(&format!(
                    "{path} answered with a JSON {}, not an object",
                    json_type_name(&other)
                ))
                .into()),
        }
    }

    fn failure(&self, detail: &str) -> LlmError {
        LlmError::new(
            LlmErrorKind::Provider,
            format!("token count at {}: {detail}", self.root),
            None,
            Some(ProviderFailure::new(R::ServerError, true, detail)),
        )
    }
}

/// `type(data).__name__` of a parsed JSON value.
fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn token_list_length(data: &Map<String, Value>) -> Option<i64> {
    match data.get("tokens") {
        Some(Value::Array(tokens)) => i64::try_from(tokens.len()).ok(),
        _ => None,
    }
}
