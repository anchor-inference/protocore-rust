// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The single ingress contract: turn bytes from another component into an
//! [`AgentEnvelope`], or fail with one error type.
//!
//! Every failure — a payload that is not UTF-8, text that is not JSON, JSON
//! that is not an envelope — arrives as [`EnvelopeParseError`], so a caller
//! never has to catch a decoder's own exception type. Cyrillic and CJK
//! payloads pass through unchanged in both directions.

use serde_json::Value;

use crate::constants::MAX_DATA_NESTING_DEPTH;
use crate::contracts::types::AgentEnvelope;
use crate::json_utils::parse_complete_json;

/// Failed to parse an [`AgentEnvelope`] from input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeParseError(pub String);

impl std::fmt::Display for EnvelopeParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EnvelopeParseError {}

/// Parse a JSON envelope from bytes.
///
/// Bytes that are not valid UTF-8 fail here rather than leaking a decoder
/// error to the caller.
pub fn parse_envelope_bytes(raw: &[u8]) -> Result<AgentEnvelope, EnvelopeParseError> {
    let text = std::str::from_utf8(raw)
        .map_err(|e| EnvelopeParseError(format!("envelope is not valid UTF-8: {e}")))?;
    parse_envelope(text)
}

/// Parse a JSON envelope from text.
pub fn parse_envelope(raw: &str) -> Result<AgentEnvelope, EnvelopeParseError> {
    let data = parse_complete_json(raw, MAX_DATA_NESTING_DEPTH)
        .map_err(|e| EnvelopeParseError(format!("invalid JSON envelope: {}", e.0)))?;
    let envelope: AgentEnvelope = serde_json::from_value(Value::Object(data))
        .map_err(|e| EnvelopeParseError(format!("envelope schema mismatch: {e}")))?;
    envelope
        .validate()
        .map_err(|e| EnvelopeParseError(format!("envelope schema mismatch: {e}")))?;
    Ok(envelope)
}

/// Serialize an [`AgentEnvelope`] to compact JSON, leaving non-ASCII as it is.
pub fn serialize_envelope(envelope: &AgentEnvelope) -> Result<String, EnvelopeParseError> {
    serde_json::to_string(envelope)
        .map_err(|e| EnvelopeParseError(format!("envelope is not serialisable: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::EnvelopeKind;

    #[test]
    fn an_envelope_round_trips() {
        let original = AgentEnvelope::new(EnvelopeKind::Task, "hello".into()).unwrap();
        let raw = serialize_envelope(&original).unwrap();
        let rebuilt = parse_envelope(&raw).unwrap();
        assert_eq!(rebuilt.kind, EnvelopeKind::Task);
        assert_eq!(rebuilt.payload, "hello");
        assert_eq!(rebuilt.id, original.id);
    }

    #[test]
    fn a_cyrillic_payload_survives_the_round_trip_unescaped() {
        let original = AgentEnvelope::new(EnvelopeKind::Task, "Тестовое сообщение".into()).unwrap();
        let raw = serialize_envelope(&original).unwrap();
        assert!(raw.contains("Тестовое сообщение"));
        assert_eq!(parse_envelope(&raw).unwrap().payload, "Тестовое сообщение");
    }

    #[test]
    fn bytes_are_accepted_and_bad_bytes_are_reported_as_a_parse_failure() {
        let original = AgentEnvelope::new(EnvelopeKind::Result, "done".into()).unwrap();
        let raw = serialize_envelope(&original).unwrap();
        assert_eq!(
            parse_envelope_bytes(raw.as_bytes()).unwrap().payload,
            "done"
        );

        let err = parse_envelope_bytes(b"\xff\xfe{invalid}").unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"));
    }

    #[test]
    fn every_failure_arrives_as_one_error_type() {
        assert!(parse_envelope("not json").is_err());
        let err = parse_envelope(r#"{"foo": "bar"}"#).unwrap_err();
        assert!(err.to_string().contains("schema mismatch"));
    }
}
