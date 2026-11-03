// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/openai_compat/spec.py @ 5e0f073: what the
//! adapter needs to know about one endpoint, as typed values.
//!
//! The defaults are the plain OpenAI API and nothing more. An unknown
//! capability is treated as absent, never as present.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Deserialize;
use serde_json::{Map, Value};

/// `ThinkingDialect`: how a request says "think" and "do not think".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingDialect {
    /// Send no thinking control at all.
    None,
    /// `reasoning_effort` (OpenAI).
    #[default]
    Openai,
    /// `chat_template_kwargs.enable_thinking` (vLLM, SGLang).
    ChatTemplate,
    /// `chat_template_kwargs` plus the top-level `reasoning_effort` (llama.cpp).
    LlamaCpp,
    /// `thinking: {"type": ...}` with `reasoning_effort` when on (DeepSeek).
    Deepseek,
    /// `reasoning: {"effort": ...}` or `reasoning: {"enabled": false}`.
    Openrouter,
}

impl ThinkingDialect {
    /// The effort names this dialect understands, keyed by the core's names
    /// (`DEFAULT_EFFORT_NAMES`): DeepSeek reads anything but `low`, `high`
    /// and `max` as `high`.
    pub fn default_effort_name(self, effort: &str) -> Option<&'static str> {
        match (self, effort) {
            (ThinkingDialect::Deepseek, "minimal" | "low") => Some("low"),
            (ThinkingDialect::Deepseek, "medium" | "high") => Some("high"),
            (ThinkingDialect::Deepseek, "xhigh" | "max") => Some("max"),
            _ => None,
        }
    }
}

/// `ReasoningReplay`: whether an assistant turn's reasoning text goes back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningReplay {
    #[default]
    Never,
    WhenPresent,
    Required,
}

/// `ImageLimits`: what an endpoint accepts as image input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ImageLimits {
    pub max_images: Option<i64>,
    pub max_bytes: Option<i64>,
    pub mime_types: Option<BTreeSet<String>>,
}

/// The markups in which a model writes a tool call as reply text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextGrammar {
    Dsml,
}

/// `ProviderCapabilities`: the edges of the chat-completions API an endpoint
/// supports. Every field defaults to the plain OpenAI behaviour or "absent".
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct ProviderCapabilities {
    pub thinking: ThinkingDialect,
    pub effort_names: BTreeMap<String, String>,
    pub reasoning_off_effort: Option<String>,
    pub reasoning_replay: ReasoningReplay,
    pub replay_reasoning_details: bool,
    pub forced_tool_choice: bool,
    pub tool_choice_required: bool,
    pub schema_additional_properties: bool,
    pub repair_tool_pairs: bool,
    pub images: Option<ImageLimits>,
    pub tool_result_images: bool,
    pub cache_control: bool,
    pub cache_prompt: bool,
    pub stream_usage: bool,
    pub max_tokens_field: String,
    pub json_schema_response: bool,
    pub repair_partial_arguments: bool,
    pub text_tool_calls: Vec<TextGrammar>,
}

impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self {
            thinking: ThinkingDialect::Openai,
            effort_names: BTreeMap::new(),
            reasoning_off_effort: None,
            reasoning_replay: ReasoningReplay::Never,
            replay_reasoning_details: false,
            forced_tool_choice: true,
            tool_choice_required: true,
            schema_additional_properties: true,
            repair_tool_pairs: true,
            images: None,
            tool_result_images: false,
            cache_control: false,
            cache_prompt: false,
            stream_usage: true,
            max_tokens_field: "max_tokens".to_owned(),
            json_schema_response: false,
            repair_partial_arguments: true,
            text_tool_calls: Vec::new(),
        }
    }
}

impl ProviderCapabilities {
    /// `effort_name`: the endpoint's word for the core's `effort`.
    pub fn effort_name(&self, effort: &str) -> String {
        if let Some(named) = self.effort_names.get(effort) {
            return named.clone();
        }
        self.thinking
            .default_effort_name(effort)
            .map_or_else(|| effort.to_owned(), str::to_owned)
    }
}

/// `TokenizeDialect`: which counting route an endpoint exposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenizeDialect {
    Vllm,
    LlamaCpp,
}

/// The API key, kept out of `Debug`.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(..)")
    }
}

/// How the native HTTP client is built. The Python adapter's `httpx` client
/// has no such knob; the defaults reproduce it (HTTP/1.1, the environment's proxy, a fresh
/// pool per provider), and `ca_file` adds a trust anchor on top of the
/// system store.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct HttpOptions {
    /// A PEM bundle trusted besides the system roots.
    pub ca_file: Option<String>,
    /// Negotiate HTTP/2 over TLS. Off by default, as in `httpx`.
    pub http2: bool,
    /// An explicit proxy URL for every request; the environment's proxies
    /// are then not read, as with `httpx.AsyncClient(proxy=...)`.
    pub proxy: Option<String>,
    /// Read the proxy (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`,
    /// in `httpx`'s order of precedence, see [`crate::proxy`]) and the trust
    /// roots (`SSL_CERT_FILE`, `SSL_CERT_DIR`) from the environment. On by
    /// default: the reference's client is `httpx.AsyncClient()`, whose
    /// `trust_env` is.
    pub trust_env: bool,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            ca_file: None,
            http2: false,
            proxy: None,
            trust_env: true,
        }
    }
}

/// `EndpointSpec`: one chat-completions endpoint.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct EndpointSpec {
    pub name: String,
    pub base_url: String,
    pub api_key: ApiKey,
    pub headers: BTreeMap<String, String>,
    pub capabilities: ProviderCapabilities,
    /// The read timeout of the HTTP client: the longest wait for the next
    /// piece of a response (`httpx.Timeout(timeout_seconds, ...)` is per
    /// operation, not a deadline on the whole request).
    pub timeout_seconds: f64,
    pub connect_timeout_seconds: f64,
    pub first_byte_timeout_seconds: f64,
    pub first_byte_retries: i64,
    pub cache_key_field: Option<String>,
    pub cache_key_header: Option<String>,
    pub temperature: Option<f64>,
    pub extra_body: Map<String, Value>,
    pub tokenize: Option<TokenizeDialect>,
    pub tokenize_url: Option<String>,
    pub http: HttpOptions,
}

impl Default for EndpointSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_url: String::new(),
            api_key: ApiKey::default(),
            headers: BTreeMap::new(),
            capabilities: ProviderCapabilities::default(),
            timeout_seconds: 600.0,
            connect_timeout_seconds: 30.0,
            first_byte_timeout_seconds: 0.0,
            first_byte_retries: 1,
            cache_key_field: None,
            cache_key_header: None,
            temperature: None,
            extra_body: Map::new(),
            tokenize: None,
            tokenize_url: None,
            http: HttpOptions::default(),
        }
    }
}

/// Why an [`EndpointSpec`] was refused: the `ValueError` of `__post_init__`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SpecError(pub String);

impl EndpointSpec {
    pub fn new(name: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            base_url: base_url.into(),
            ..Self::default()
        }
    }

    /// `__post_init__` (`spec.py:252-263`).
    pub fn validate(&self) -> Result<(), SpecError> {
        let name = py_repr_str(&self.name);
        let scheme_ok = self
            .base_url
            .split_once("://")
            .is_some_and(|(scheme, rest)| {
                matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
                    && !rest.split(['/', '?', '#']).next().unwrap_or("").is_empty()
            });
        if !scheme_ok {
            return Err(SpecError(format!(
                "endpoint {name}: base_url must be an http(s) URL"
            )));
        }
        if self.timeout_seconds.is_nan()
            || self.connect_timeout_seconds.is_nan()
            || self.timeout_seconds <= 0.0
            || self.connect_timeout_seconds <= 0.0
        {
            return Err(SpecError(format!(
                "endpoint {name}: timeouts must be positive"
            )));
        }
        if self.first_byte_timeout_seconds.is_nan() || self.first_byte_timeout_seconds < 0.0 {
            return Err(SpecError(format!(
                "endpoint {name}: first_byte_timeout_seconds cannot be negative"
            )));
        }
        if !(0..=3).contains(&self.first_byte_retries) {
            return Err(SpecError(format!(
                "endpoint {name}: first_byte_retries must be between 0 and 3"
            )));
        }
        Ok(())
    }

    /// `url`: `path` under the API root.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url.trim_end_matches('/'))
    }

    /// `counting_root`: where the counting route is mounted.
    pub fn counting_root(&self) -> String {
        if let Some(url) = self.tokenize_url.as_deref().filter(|url| !url.is_empty()) {
            return url.trim_end_matches('/').to_owned();
        }
        let base = self.base_url.trim_end_matches('/');
        base.strip_suffix("/v1").unwrap_or(base).to_owned()
    }
}

fn py_repr_str(text: &str) -> String {
    crate::util::py_repr(&Value::String(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_plain_openai_api() {
        let caps = ProviderCapabilities::default();
        assert_eq!(caps.max_tokens_field, "max_tokens");
        assert!(caps.stream_usage && caps.forced_tool_choice && caps.repair_tool_pairs);
        assert_eq!(caps.effort_name("medium"), "medium");
    }

    #[test]
    fn deepseek_effort_names() {
        let caps = ProviderCapabilities {
            thinking: ThinkingDialect::Deepseek,
            ..Default::default()
        };
        assert_eq!(caps.effort_name("medium"), "high");
        assert_eq!(caps.effort_name("xhigh"), "max");
        assert_eq!(caps.effort_name("weird"), "weird");
    }

    #[test]
    fn validation_follows_post_init() {
        let mut spec = EndpointSpec::new("ep", "ftp://x");
        assert_eq!(
            spec.validate().unwrap_err().0,
            "endpoint 'ep': base_url must be an http(s) URL"
        );
        spec.base_url = "http://localhost:8000/v1".into();
        assert!(spec.validate().is_ok());
        spec.first_byte_retries = 4;
        assert!(spec.validate().is_err());
        assert_eq!(spec.counting_root(), "http://localhost:8000");
    }
}
