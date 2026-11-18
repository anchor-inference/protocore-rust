// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/ingress.py @ 5e0f073: the single ingress
//! contract, a defensive parse of an [`AgentEnvelope`] for cross-component
//! messaging. The payload bound (`MAX_ENVELOPE_PAYLOAD_CHARS`) is the
//! model's own validation.

use std::fmt;

use serde_json::Value;

use crate::constants::MAX_DATA_NESTING_DEPTH;
use crate::contracts::types::{AgentEnvelope, ContractModel};
use crate::json_utils::parse::{ParseError, parse_complete_json};
use crate::json_utils::{DumpOptions, PyStr};

/// `EnvelopeParseError`: the envelope could not be parsed. The message is the
/// reference's: `envelope is not valid UTF-8: …`, `invalid JSON envelope: …`
/// or `envelope schema mismatch: …`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EnvelopeParseError(pub String);

impl fmt::Display for EnvelopeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EnvelopeParseError {}

/// What a parse can end with besides an envelope.
#[derive(Debug)]
#[non_exhaustive]
pub enum IngressError {
    /// `EnvelopeParseError`.
    Envelope(EnvelopeParseError),
    /// An error of the JSON parse the reference does not catch (only an
    /// `OutputParserException` becomes an `EnvelopeParseError`): a
    /// `ValueError` of an integer past the digit limit, a `RecursionError`,
    /// … It reaches the caller as itself.
    Uncaught(ParseError),
}

impl fmt::Display for IngressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IngressError::Envelope(err) => err.fmt(f),
            IngressError::Uncaught(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for IngressError {}

fn envelope_error(message: String) -> IngressError {
    IngressError::Envelope(EnvelopeParseError(message))
}

/// `parse_envelope(raw: bytes)`: decode as UTF-8, then parse.
///
/// `python_decode_error` is the text of Python's `UnicodeDecodeError` for
/// the bytes (the binding passes it; a Rust caller passes `None` and gets
/// Rust's description of the bad sequence instead).
pub fn parse_envelope_bytes(
    raw: &[u8],
    python_decode_error: Option<&str>,
) -> Result<AgentEnvelope, IngressError> {
    match std::str::from_utf8(raw) {
        Ok(text) => parse_envelope(text),
        Err(e) => Err(envelope_error(format!(
            "envelope is not valid UTF-8: {}",
            python_decode_error.map_or_else(|| e.to_string(), str::to_string)
        ))),
    }
}

/// `parse_envelope(raw: str)`.
pub fn parse_envelope(raw: &str) -> Result<AgentEnvelope, IngressError> {
    parse_envelope_text(&PyStr::from(raw))
}

/// `parse_envelope` for a text that may hold a lone surrogate.
pub fn parse_envelope_text(text: &PyStr) -> Result<AgentEnvelope, IngressError> {
    let data = match parse_complete_json(
        text,
        i64::try_from(MAX_DATA_NESTING_DEPTH).unwrap_or(i64::MAX),
    ) {
        Ok(data) => data,
        Err(err @ (ParseError::OutputParser { .. } | ParseError::NestingDepth(_))) => {
            return Err(envelope_error(format!("invalid JSON envelope: {err}")));
        }
        Err(err) => return Err(IngressError::Uncaught(err)),
    };
    let value = crate::json_utils::Value::Dict(data).to_serde_lossy();
    validate(value)
}

/// `AgentEnvelope.model_validate(data)`, its failure an `EnvelopeParseError`.
pub fn validate(data: Value) -> Result<AgentEnvelope, IngressError> {
    AgentEnvelope::from_json(data)
        .map_err(|e| envelope_error(format!("envelope schema mismatch: {e}")))
}

/// `serialize_envelope`: `json.dumps(envelope.model_dump(mode="json"),
/// ensure_ascii=False, separators=(",", ":"))`.
pub fn serialize_envelope(envelope: &AgentEnvelope) -> String {
    crate::json_utils::encode::dumps_serde(
        &envelope.to_json(),
        DumpOptions {
            ensure_ascii: false,
            separators: Some((",", ":")),
            ..DumpOptions::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::MAX_ENVELOPE_PAYLOAD_CHARS;
    use crate::contracts::types::EnvelopeKind;

    fn envelope(kind: EnvelopeKind, payload: &str) -> AgentEnvelope {
        validate(serde_json::json!({"kind": kind.as_str(), "payload": payload})).unwrap()
    }

    #[test]
    fn an_envelope_round_trips() {
        let original = envelope(EnvelopeKind::Task, "hello");
        let rebuilt = parse_envelope(&serialize_envelope(&original)).unwrap();
        assert_eq!(rebuilt, original);
    }

    #[test]
    fn cyrillic_survives_unescaped() {
        let original = envelope(EnvelopeKind::Task, "Тестовое сообщение");
        let raw = serialize_envelope(&original);
        assert!(raw.contains("Тестовое сообщение"));
        assert!(raw.starts_with("{\"id\":"));
        assert_eq!(parse_envelope(&raw).unwrap().payload, "Тестовое сообщение");
    }

    #[test]
    fn every_failure_is_named() {
        let message = |r: Result<AgentEnvelope, IngressError>| match r {
            Err(IngressError::Envelope(e)) => e.0,
            other => panic!("{other:?}"),
        };
        assert!(message(parse_envelope("not json")).starts_with("invalid JSON envelope: "));
        assert!(
            message(parse_envelope(r#"{"foo": "bar"}"#)).starts_with("envelope schema mismatch: ")
        );
        assert!(
            message(parse_envelope_bytes(b"\xff\xfe{invalid}", None))
                .starts_with("envelope is not valid UTF-8: ")
        );
        let python = "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte";
        assert_eq!(
            message(parse_envelope_bytes(b"\xff", Some(python))),
            format!("envelope is not valid UTF-8: {python}")
        );
        let oversize = "x".repeat(MAX_ENVELOPE_PAYLOAD_CHARS + 1);
        let raw = serde_json::json!({"kind": "task", "payload": oversize}).to_string();
        assert!(message(parse_envelope(&raw)).starts_with("envelope schema mismatch: "));
    }
}
