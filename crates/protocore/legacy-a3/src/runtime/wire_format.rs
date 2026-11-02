// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compaction placeholders: a byte-deterministic renderer and its inverse.
//!
//! A compacted tool result is replaced in the message stream by a
//! pipe-delimited frame carrying the blob reference, its digest, the token
//! count it stood for and a label. The frame optionally carries the
//! originating tool name and a short preview of the shed content, both
//! base64-encoded so they can hold pipes, newlines or Cyrillic without
//! colliding with the delimiter. That makes a compacted result recoverable:
//! the model can see what was shed and fetch it again through the ordinary
//! file and shell tools. A frame written before those two fields existed
//! still parses, because both are optional and default to empty.

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use regex::Regex;

use crate::constants::PROTOCOL_COMPACTED_TOOL_RESULT_V1;
use crate::contracts::types::CompactionSourceRef;

/// Which compaction produced the placeholder.
pub const VARIANT_SNAPSHOT: &str = "SNAPSHOT";
/// A placeholder whose content can be produced again by re-running the tool.
pub const VARIANT_RERUN: &str = "RERUN";

/// A trailing field that is present but not decodable as the renderer wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderFieldError(pub String);

impl std::fmt::Display for PlaceholderFieldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PlaceholderFieldError {}

pub const MARKER: &str = PROTOCOL_COMPACTED_TOOL_RESULT_V1;

/// URL-safe base64 of `text`, whose alphabet holds neither a pipe nor a newline.
pub fn b64(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    URL_SAFE.encode(text.as_bytes())
}

/// Inverse of [`b64`]. An empty token decodes to an empty string.
pub fn unb64(token: &str) -> Result<String, PlaceholderFieldError> {
    if token.is_empty() {
        return Ok(String::new());
    }
    let bytes = URL_SAFE
        .decode(token.as_bytes())
        .map_err(|e| PlaceholderFieldError(format!("invalid base64 field: {e}")))?;
    String::from_utf8(bytes)
        .map_err(|e| PlaceholderFieldError(format!("base64 field is not valid UTF-8: {e}")))
}

/// Render a placeholder for one compacted tool result.
///
/// The frame is
/// `MARKER:VARIANT|{blob_ref}|{sha256}|{tokens}|{label}|{tool_name}|{preview}`
/// and the same inputs always render the same bytes. The two trailing
/// base64 fields default to empty, so a reference carrying no enrichment
/// renders the original five fields plus two empty tails.
pub fn render_compacted_placeholder(source_ref: &CompactionSourceRef, variant: &str) -> String {
    format!(
        "{MARKER}:{variant}|{}|{}|{}|{}|{}|{}",
        source_ref.blob_ref,
        source_ref.sha256,
        source_ref.original_tokens,
        source_ref.label,
        b64(&source_ref.tool_name),
        b64(&source_ref.preview),
    )
}

/// The label is always a pipe-free token, so it is matched as `[^|]*` and the
/// two optional trailing base64 fields follow it. Both are optional together,
/// so a five-field frame with no trailing pipes still parses.
/// The frame a placeholder is read back out of, stated once so both sides
/// compile the same text.
pub fn parse_pattern() -> String {
    format!(
        concat!(
            r"^{}:(?P<variant>SNAPSHOT|RERUN)\|",
            r"(?P<blob_ref>[^|]+)\|",
            r"(?P<sha256>[a-fA-F0-9]+)\|",
            r"(?P<tokens>\d+)\|",
            r"(?P<label>[^|]*)",
            r"(?:\|(?P<tool_name>[^|]*)\|(?P<preview>[^|]*))?$"
        ),
        regex::escape(MARKER)
    )
}

static PARSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&parse_pattern()).expect("placeholder frame compiles"));

/// Parse a placeholder back to a reference plus its variant.
///
/// Returns `None` when `text` is not a placeholder. A five-field frame with no
/// trailing tool name or preview is accepted.
pub fn parse_compacted_placeholder(
    text: &str,
) -> Result<Option<(CompactionSourceRef, String)>, PlaceholderFieldError> {
    let Some(caps) = PARSE_RE.captures(text.trim()) else {
        return Ok(None);
    };
    let group = |name: &str| caps.name(name).map(|m| m.as_str()).unwrap_or("");
    let Ok(original_tokens) = group("tokens").parse::<i64>() else {
        return Ok(None);
    };
    Ok(Some((
        CompactionSourceRef {
            blob_ref: group("blob_ref").to_string(),
            sha256: group("sha256").to_string(),
            original_tokens,
            label: group("label").to_string(),
            tool_name: unb64(group("tool_name"))?,
            preview: unb64(group("preview"))?,
        },
        group("variant").to_string(),
    )))
}

/// Whether `text` begins with the placeholder marker.
pub fn is_compacted_placeholder(text: &str) -> bool {
    text.trim().starts_with(&format!("{MARKER}:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_ref() -> CompactionSourceRef {
        CompactionSourceRef {
            blob_ref: "tenant1/abc".into(),
            sha256: "deadbeef".repeat(8),
            original_tokens: 12_345,
            label: "tool_result".into(),
            tool_name: String::new(),
            preview: String::new(),
        }
    }

    #[test]
    fn rendering_is_byte_deterministic() {
        let r = source_ref();
        assert_eq!(
            render_compacted_placeholder(&r, VARIANT_SNAPSHOT),
            render_compacted_placeholder(&r, VARIANT_SNAPSHOT)
        );
    }

    #[test]
    fn a_frame_round_trips() {
        for variant in [VARIANT_SNAPSHOT, VARIANT_RERUN] {
            let r = source_ref();
            let text = render_compacted_placeholder(&r, variant);
            let (rebuilt, parsed_variant) = parse_compacted_placeholder(&text).unwrap().unwrap();
            assert_eq!(rebuilt, r);
            assert_eq!(parsed_variant, variant);
        }
    }

    #[test]
    fn enrichment_survives_pipes_and_newlines() {
        let mut r = source_ref();
        r.tool_name = "Bash".into();
        r.preview = "a|b\n\u{043f}\u{0440}\u{0438}".into();
        let text = render_compacted_placeholder(&r, VARIANT_SNAPSHOT);
        let (rebuilt, _) = parse_compacted_placeholder(&text).unwrap().unwrap();
        assert_eq!(rebuilt, r);
    }

    #[test]
    fn a_frame_without_the_trailing_fields_still_parses() {
        let text = format!("{MARKER}:SNAPSHOT|tenant1/abc|deadbeef|10|tool_result");
        let (rebuilt, variant) = parse_compacted_placeholder(&text).unwrap().unwrap();
        assert_eq!(variant, "SNAPSHOT");
        assert_eq!(rebuilt.tool_name, "");
        assert_eq!(rebuilt.preview, "");
    }

    #[test]
    fn anything_else_is_not_a_placeholder() {
        assert_eq!(parse_compacted_placeholder("garbage"), Ok(None));
        assert_eq!(
            parse_compacted_placeholder("PROTOCOL_OTHER_V1:SNAPSHOT|x|y|1|z"),
            Ok(None)
        );
        assert!(!is_compacted_placeholder("regular content"));
        assert!(!is_compacted_placeholder(""));
        assert!(is_compacted_placeholder(&render_compacted_placeholder(
            &source_ref(),
            VARIANT_SNAPSHOT
        )));
    }
}
