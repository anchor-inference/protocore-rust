// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/observability.py @ 5e0f073: the record
//! of exactly what one provider call was made of, and the digests over it.
//! `CacheObserverProtocol` and `IRequestManifestSink` are port traits.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::llm::LLMRequest;
use crate::contracts::types::{ContractModel, Message, MessageRole, lax};
use crate::json_utils::{DumpOptions, dumps_serde};

/// The key a manifest reference states its schema version under.
pub const REQUEST_MANIFEST_SCHEMA_KEY: &str = "manifest_schema_version";
/// The manifest schema version this build writes and reads.
pub const REQUEST_MANIFEST_SCHEMA_VERSION: i64 = 1;
/// The request parts a manifest carries whole or by digest.
pub const MANIFEST_VALUE_SLOTS: [&str; 4] = ["system_prompt", "messages", "tools", "extra"];
/// The message fields a provider is actually shown.
const MODEL_VISIBLE_MESSAGE_FIELDS: [&str; 4] = [
    "role",
    "content_blocks",
    "reasoning_content",
    "reasoning_items",
];
/// The hex digits of a request digest an attempt id carries.
const ATTEMPT_ID_DIGEST_CHARS: usize = 16;

/// A manifest reference this build cannot read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct ManifestSchemaError(pub String);

/// The one serialisation every digest here is taken over: keys sorted,
/// compact, UTF-8.
pub fn canonical_bytes(value: &Value) -> Vec<u8> {
    dumps_serde(value, DumpOptions::compact().sorted().utf8()).into_bytes()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// SHA-256 of [`canonical_bytes`], as hex.
pub fn digest_of(value: &Value) -> String {
    sha256_hex(&canonical_bytes(value))
}

/// The digest of the constants a request was assembled under (their JSON dump).
pub fn constants_digest(constants_dump: &Value) -> String {
    digest_of(constants_dump)
}

/// One part of a request, carried whole or by digest.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ManifestValue {
    /// The SHA-256 of the part's bytes.
    pub sha256: String,
    /// The part's size in bytes.
    #[serde(deserialize_with = "lax::int")]
    pub byte_length: i64,
    /// The canonical serialisation itself, present only below the threshold. `None` means the
    /// body is not here — ask the store.
    #[serde(default)]
    pub inline: Option<String>,
    /// Set by the host once it has stored an oversized body.
    #[serde(default)]
    pub blob_ref: Option<String>,
}

impl ManifestValue {
    /// Whether the part is carried whole rather than by digest alone.
    pub fn is_inline(&self) -> bool {
        self.inline.is_some()
    }
}

impl ContractModel for ManifestValue {}

fn schema_version() -> i64 {
    REQUEST_MANIFEST_SCHEMA_VERSION
}

/// Exactly what one provider call was made of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RequestManifest {
    /// The version of the manifest's format.
    #[serde(default = "schema_version", deserialize_with = "lax::int")]
    pub manifest_schema_version: i64,
    /// Stable across processes: the same request, rebuilt after a resume, carries the same attempt
    /// id. Derived rather than minted, so nothing has to be persisted for a re-drive to line up
    /// with what was recorded.
    pub attempt_id: String,
    /// The model actually asked, which is the live override when one is in force rather than
    /// whatever the run was configured with.
    pub model: String,
    /// How far down the provider chain the run had been demoted, and the rung's own name. `None`
    /// for a run with no chain.
    #[serde(default, deserialize_with = "lax::int")]
    pub provider_chain_position: i64,
    /// The model of the provider chain's rung that served the call, when a chain did.
    #[serde(default)]
    pub provider_chain_model: Option<String>,
    /// The system prompt sent.
    pub system_prompt: ManifestValue,
    /// The messages sent.
    pub messages: ManifestValue,
    /// The tool definitions sent.
    pub tools: ManifestValue,
    /// Everything else of the request body.
    pub extra: ManifestValue,
    /// The output token limit of the call.
    #[serde(deserialize_with = "lax::int")]
    pub max_tokens: i64,
    /// `None` when the caller left the temperature to the host.
    #[serde(deserialize_with = "lax::opt_float")]
    pub temperature: Option<f64>,
    /// How many tools were sent.
    #[serde(deserialize_with = "lax::int")]
    pub tool_count: i64,
    /// How many messages were sent.
    #[serde(deserialize_with = "lax::int")]
    pub message_count: i64,
    /// The constants the request was assembled under. A prompt that changed because an operator
    /// retuned a constant is otherwise indistinguishable from one that changed because the agent
    /// did something different.
    pub constants_sha256: String,
    /// The digest of the request itself — model, messages, tools, budgets and extras. This is what
    /// a replay provider keys on, and it deliberately excludes the correlation identity below: the
    /// same request made by two runs is the same request.
    pub request_sha256: String,
    /// Non-secret correlation identity: which tenant, run, session and agent this call belongs to
    /// and what it was for.
    #[serde(default)]
    pub identity: IndexMap<String, Option<String>>,
}

impl ContractModel for RequestManifest {}

impl RequestManifest {
    /// SHA-256 of [`RequestManifest::identity_bytes`], as hex.
    pub fn manifest_id(&self) -> String {
        sha256_hex(&self.identity_bytes())
    }

    /// The bytes the manifest id is taken over: the manifest without the
    /// values' `blob_ref`, which a host fills in after the id exists.
    pub fn identity_bytes(&self) -> Vec<u8> {
        let mut dumped = self.to_json();
        if let Value::Object(map) = &mut dumped {
            for slot in MANIFEST_VALUE_SLOTS {
                if let Some(Value::Object(value)) = map.get_mut(slot) {
                    value.shift_remove("blob_ref");
                }
            }
        }
        canonical_bytes(&dumped)
    }

    /// A copy naming where the host stored each oversized body.
    pub fn with_blob_refs(&self, refs: &IndexMap<String, String>) -> Result<Self, String> {
        let mut unknown: Vec<&String> = refs
            .keys()
            .filter(|slot| !MANIFEST_VALUE_SLOTS.contains(&slot.as_str()))
            .collect();
        if !unknown.is_empty() {
            unknown.sort();
            let listed: Vec<String> = unknown.iter().map(|slot| format!("'{slot}'")).collect();
            return Err(format!("not manifest value slots: [{}]", listed.join(", ")));
        }
        let mut next = self.clone();
        for (slot, reference) in refs {
            let value = match slot.as_str() {
                "system_prompt" => &mut next.system_prompt,
                "messages" => &mut next.messages,
                "tools" => &mut next.tools,
                _ => &mut next.extra,
            };
            value.blob_ref = Some(reference.clone());
        }
        Ok(next)
    }
}

/// One part of a request as a manifest value, plus the body to store when
/// it is larger than `inline_max_bytes`.
fn manifest_value(payload: &Value, inline_max_bytes: usize) -> (ManifestValue, Option<Vec<u8>>) {
    let body = canonical_bytes(payload);
    let sha256 = sha256_hex(&body);
    let byte_length = i64::try_from(body.len()).unwrap_or(i64::MAX);
    if body.len() <= inline_max_bytes {
        let inline = String::from_utf8(body).unwrap_or_default();
        return (
            ManifestValue {
                sha256,
                byte_length,
                inline: Some(inline),
                blob_ref: None,
            },
            None,
        );
    }
    (
        ManifestValue {
            sha256,
            byte_length,
            inline: None,
            blob_ref: None,
        },
        Some(body),
    )
}

/// `message` reduced to what a provider is actually shown.
pub fn model_visible(message: &Message) -> Value {
    let dumped = message.to_json();
    let Value::Object(map) = dumped else {
        return Value::Object(Map::new());
    };
    Value::Object(
        map.into_iter()
            .filter(|(key, _)| MODEL_VISIBLE_MESSAGE_FIELDS.contains(&key.as_str()))
            .collect(),
    )
}

/// The leading system messages, which are the rendered system prompt.
fn system_prompt_payload(messages: &[std::sync::Arc<Message>]) -> Value {
    Value::Array(
        messages
            .iter()
            .take_while(|message| message.role == MessageRole::System)
            .map(|message| model_visible(message))
            .collect(),
    )
}

fn tools_payload(request: &LLMRequest) -> Value {
    Value::Array(request.tools.iter().map(ContractModel::to_json).collect())
}

fn messages_payload(request: &LLMRequest) -> Value {
    Value::Array(
        request
            .messages
            .iter()
            .map(|message| model_visible(message))
            .collect(),
    )
}

/// The digest of a request's content, ignoring who made it.
pub fn request_digest(request: &LLMRequest) -> String {
    let mut content = Map::new();
    content.insert("model".into(), Value::String(request.model.clone()));
    content.insert("messages".into(), messages_payload(request));
    content.insert("tools".into(), tools_payload(request));
    content.insert("max_tokens".into(), Value::from(request.max_tokens));
    content.insert(
        "temperature".into(),
        request
            .temperature
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
    );
    content.insert("extra".into(), Value::Object(request.extra.clone()));
    digest_of(&Value::Object(content))
}

/// What [`build_request_manifest`] is told besides the request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManifestScope {
    /// Which attempt of the step the call is (`first`, a retry, a rebuild, ...).
    pub attempt_scope: String,
    /// The digest of the run's constants.
    pub constants_sha256: String,
    /// Up to how many bytes a part is carried whole.
    pub inline_value_max_bytes: i64,
    /// The position of the provider chain's rung that served the call.
    pub provider_chain_position: i64,
    /// That rung's model, when a chain served the call.
    pub provider_chain_model: Option<String>,
}

/// The manifest of `request`, and the oversized bodies a host must store, by slot.
pub fn build_request_manifest(
    request: &LLMRequest,
    scope: &ManifestScope,
) -> Result<(RequestManifest, IndexMap<String, Vec<u8>>), String> {
    let Ok(inline_max) = usize::try_from(scope.inline_value_max_bytes) else {
        return Err("inline_value_max_bytes cannot be negative".into());
    };
    let payloads = [
        system_prompt_payload(&request.messages),
        messages_payload(request),
        tools_payload(request),
        Value::Object(request.extra.clone()),
    ];
    let mut bodies = IndexMap::new();
    let mut values = Vec::with_capacity(MANIFEST_VALUE_SLOTS.len());
    for (slot, payload) in MANIFEST_VALUE_SLOTS.iter().zip(payloads.iter()) {
        let (value, body) = manifest_value(payload, inline_max);
        if let Some(body) = body {
            bodies.insert((*slot).to_owned(), body);
        }
        values.push(value);
    }
    let digest = request_digest(request);
    let identity: IndexMap<String, Option<String>> = match &request.observability {
        None => IndexMap::new(),
        Some(context) => match context.to_json() {
            Value::Object(map) => map
                .into_iter()
                .filter_map(|(key, value)| value.as_str().map(|text| (key, Some(text.to_owned()))))
                .collect(),
            _ => IndexMap::new(),
        },
    };
    let mut values = values.into_iter();
    let mut next_value = || {
        values
            .next()
            .ok_or_else(|| "manifest slot missing".to_owned())
    };
    let manifest = RequestManifest {
        manifest_schema_version: REQUEST_MANIFEST_SCHEMA_VERSION,
        attempt_id: format!(
            "{}/{}",
            scope.attempt_scope,
            &digest[..ATTEMPT_ID_DIGEST_CHARS]
        ),
        model: request.model.clone(),
        provider_chain_position: scope.provider_chain_position,
        provider_chain_model: scope.provider_chain_model.clone(),
        system_prompt: next_value()?,
        messages: next_value()?,
        tools: next_value()?,
        extra: next_value()?,
        max_tokens: request.max_tokens,
        temperature: request.temperature,
        tool_count: i64::try_from(request.tools.len()).unwrap_or(i64::MAX),
        message_count: i64::try_from(request.messages.len()).unwrap_or(i64::MAX),
        constants_sha256: scope.constants_sha256.clone(),
        request_sha256: digest,
        identity,
    };
    Ok((manifest, bodies))
}

/// The manifest schema version `reference` declares, or refuse it.
pub fn read_manifest_schema_version(reference: &Value) -> Result<i64, ManifestSchemaError> {
    let Value::Object(map) = reference else {
        return Err(ManifestSchemaError(format!(
            "manifest reference must be a mapping, got {}",
            json_type_name(reference)
        )));
    };
    let Some(version) = map.get(REQUEST_MANIFEST_SCHEMA_KEY) else {
        return Err(ManifestSchemaError(format!(
            "manifest reference states no '{REQUEST_MANIFEST_SCHEMA_KEY}'; a reference has carried one since the \
             first version that wrote any"
        )));
    };
    let Some(version) = version
        .as_i64()
        .filter(|_| version.is_i64() || version.is_u64())
    else {
        return Err(ManifestSchemaError(format!(
            "manifest '{REQUEST_MANIFEST_SCHEMA_KEY}' must be an integer, got {}",
            json_type_name(version)
        )));
    };
    if !(1..=REQUEST_MANIFEST_SCHEMA_VERSION).contains(&version) {
        return Err(ManifestSchemaError(format!(
            "manifest schema version {version} is not one this build reads (1..{REQUEST_MANIFEST_SCHEMA_VERSION}); \
             no upcaster brings it forward"
        )));
    }
    Ok(version)
}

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
