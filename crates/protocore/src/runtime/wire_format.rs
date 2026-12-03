// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/wire_format.py @ 0e80b0c.
//!
//! Compaction wire-format placeholders, byte-deterministic:
//! `PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|{blob_ref}|{sha256}|{tokens}|{label}|{tool_name_b64}|{preview_b64}`.
//! The two trailing fields are URL-safe base64 so they can carry any text;
//! older five-field placeholders still parse.

use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use regex::Regex;

use crate::constants::PROTOCOL_COMPACTED_TOOL_RESULT_V1;
use crate::contracts::types::CompactionSourceRef;
use crate::prompts::env::py_isspace;

/// `CompactionVariant = Literal["SNAPSHOT", "RERUN"]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CompactionVariant {
    /// The snapshot is stored.
    Snapshot,
    /// The run is rerun.
    Rerun,
}

impl CompactionVariant {
    /// The variant as the reference spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Snapshot => "SNAPSHOT",
            Self::Rerun => "RERUN",
        }
    }
}

/// Why a placeholder that matched the frame could not be read back: what
/// `binascii.Error`, `UnicodeDecodeError` or `int()` raise in the reference.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WireFormatError {
    /// The base64 is badly padded.
    #[error("Incorrect padding")]
    Base64Padding,
    #[error(
        "Invalid base64-encoded string: number of data characters ({0}) cannot be 1 more than a multiple of 4"
    )]
    /// The base64 has an impossible length.
    Base64Length(usize),
    /// The decoded bytes are not UTF-8.
    #[error("'utf-8' codec can't decode the base64 payload")]
    Utf8,
    /// The token count is not a number; the text that was read.
    #[error("the token count {0:?} is not an integer the crate holds")]
    Tokens(String),
}

/// URL-safe base64 of `text` (`_b64`); empty for empty text.
pub fn b64(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    URL_SAFE.encode(text.as_bytes())
}

/// `base64.urlsafe_b64decode(token).decode("utf-8")` (`_unb64`), with the
/// non-strict decoder's rules: characters outside the alphabet are skipped,
/// the data stops at the first pad, and a short final quantum needs its pads.
pub fn unb64(token: &str) -> Result<String, WireFormatError> {
    if token.is_empty() {
        return Ok(String::new());
    }
    // `urlsafe_b64decode` maps `-_` onto `+/` and hands the text to
    // `binascii.a2b_base64` in its non-strict mode, whose loop this is.
    let sextet = |c: char| -> Option<u32> {
        match c {
            'A'..='Z' => Some(c as u32 - 'A' as u32),
            'a'..='z' => Some(c as u32 - 'a' as u32 + 26),
            '0'..='9' => Some(c as u32 - '0' as u32 + 52),
            '+' | '-' => Some(62),
            '/' | '_' => Some(63),
            _ => None,
        }
    };
    let mut bytes: Vec<u8> = Vec::new();
    let mut quad_pos = 0u32;
    let mut left: u32 = 0;
    let mut pads = 0u32;
    let mut data_chars = 0usize;
    let mut complete = false;
    for c in token.chars() {
        if c == '=' {
            if quad_pos >= 2 {
                pads += 1;
                if quad_pos + pads >= 4 {
                    complete = true;
                    break;
                }
            }
            continue;
        }
        let Some(value) = sextet(c) else {
            continue;
        };
        pads = 0;
        data_chars += 1;
        match quad_pos {
            0 => {
                left = value;
                quad_pos = 1;
            }
            1 => {
                bytes.push(((left << 2) | (value >> 4)) as u8);
                left = value & 0x0f;
                quad_pos = 2;
            }
            2 => {
                bytes.push(((left << 4) | (value >> 2)) as u8);
                left = value & 0x03;
                quad_pos = 3;
            }
            _ => {
                bytes.push(((left << 6) | value) as u8);
                left = 0;
                quad_pos = 0;
            }
        }
    }
    if !complete && quad_pos == 1 {
        return Err(WireFormatError::Base64Length(data_chars));
    }
    if !complete && quad_pos != 0 {
        return Err(WireFormatError::Base64Padding);
    }
    String::from_utf8(bytes).map_err(|_| WireFormatError::Utf8)
}

/// `render_compacted_placeholder(ref, variant)`.
pub fn render_compacted_placeholder(
    reference: &CompactionSourceRef,
    variant: CompactionVariant,
) -> String {
    format!(
        "{PROTOCOL_COMPACTED_TOOL_RESULT_V1}:{}|{}|{}|{}|{}|{}|{}",
        variant.as_str(),
        reference.blob_ref,
        reference.sha256,
        reference.original_tokens,
        reference.label,
        b64(&reference.tool_name),
        b64(&reference.preview),
    )
}

/// `_PARSE_RE`'s pattern in Python's dialect.
pub fn parse_pattern() -> String {
    format!(
        r"^{}:(?P<variant>SNAPSHOT|RERUN)\|(?P<blob_ref>[^|]+)\|(?P<sha256>[a-fA-F0-9]*)\|(?P<tokens>\d+)\|(?P<label>[^|]*)(?:\|(?P<tool_name>[^|]*)\|(?P<preview>[^|]*))?$",
        crate::runtime::context::carrier::py_re_escape(PROTOCOL_COMPACTED_TOOL_RESULT_V1)
    )
}

fn parse_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(
            r"^{}:(?P<variant>SNAPSHOT|RERUN)\|(?P<blob_ref>[^|]+)\|(?P<sha256>[a-fA-F0-9]*)\|(?P<tokens>\d+)\|(?P<label>[^|]*)(?:\|(?P<tool_name>[^|]*)\|(?P<preview>[^|]*))?$",
            regex::escape(PROTOCOL_COMPACTED_TOOL_RESULT_V1)
        ))
        .expect("the placeholder pattern compiles")
    })
}

/// `str.strip()` with Python's whitespace.
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(py_isspace)
}

/// `str.rstrip()` with Python's whitespace.
pub fn py_rstrip(text: &str) -> &str {
    text.trim_end_matches(py_isspace)
}

/// The value of a run of Unicode decimal digits, as `int()` reads it.
pub fn decimal_value(digits: &str) -> Option<i64> {
    let mut value: i64 = 0;
    for c in digits.chars() {
        let digit = c.to_digit(10).or_else(|| unicode_digit(c))?;
        value = value.checked_mul(10)?.checked_add(i64::from(digit))?;
    }
    Some(value)
}

/// The digit value of a non-ASCII decimal digit (`\d` matches every
/// character of category Nd, and each Nd block runs zero to nine).
fn unicode_digit(c: char) -> Option<u32> {
    const ZEROS: &[u32] = &[
        0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
        0x0D66, 0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0,
        0x1A80, 0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0,
        0xAA50, 0xABF0, 0xFF10, 0x104A0, 0x10D30, 0x11066, 0x110F0, 0x11136, 0x111D0, 0x112F0,
        0x11450, 0x114D0, 0x11650, 0x116C0, 0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0,
        0x16A60, 0x16AC0, 0x16B50, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140, 0x1E2F0,
        0x1E950, 0x1FBF0,
    ];
    let code = c as u32;
    ZEROS
        .iter()
        .find(|zero| (**zero..**zero + 10).contains(&code))
        .map(|zero| code - zero)
}

/// `parse_compacted_placeholder(text)`: the reference and variant, `None`
/// when the first line of the stripped text is not a placeholder, an error
/// where the reference raises.
pub fn parse_compacted_placeholder(
    text: &str,
) -> Result<Option<(CompactionSourceRef, CompactionVariant)>, WireFormatError> {
    let stripped = py_strip(text);
    let first = stripped.split('\n').next().unwrap_or("");
    let Some(captures) = parse_re().captures(first) else {
        return Ok(None);
    };
    let group = |name: &str| captures.name(name).map_or("", |m| m.as_str());
    let tokens = group("tokens");
    let original_tokens =
        decimal_value(tokens).ok_or_else(|| WireFormatError::Tokens(tokens.into()))?;
    let reference = CompactionSourceRef {
        blob_ref: group("blob_ref").to_string(),
        sha256: group("sha256").to_string(),
        original_tokens,
        label: group("label").to_string(),
        tool_name: unb64(group("tool_name"))?,
        preview: unb64(group("preview"))?,
    };
    let variant = if group("variant") == "RERUN" {
        CompactionVariant::Rerun
    } else {
        CompactionVariant::Snapshot
    };
    Ok(Some((reference, variant)))
}

/// Heading above the lines of a masked output that were kept verbatim
/// (`SEED_MASK_KEPT_HEADING`).
pub const SEED_MASK_KEPT_HEADING: &str = "Lines kept from it:";

/// `_SEED_MASK_HEAD_RE`'s pattern in Python's dialect.
pub const SEED_MASK_HEAD_PATTERN: &str = r"\[Output of [^\n]+? from an earlier turn, (?P<characters>\d+) characters, not in this context(?P<error>; it reported an error)?\.\]";
/// `_SEED_MASK_MORE_RE`'s pattern in Python's dialect.
pub const SEED_MASK_MORE_PATTERN: &str = r"\(\+\d+ more such lines not kept\)";
/// `_SEED_MASK_PREVIEW_RE`'s pattern in Python's dialect.
pub const SEED_MASK_PREVIEW_PATTERN: &str = r"It began with \d+ characters:";

fn full_re(pattern: &'static str) -> Regex {
    Regex::new(&format!(r"\A(?:{pattern})\z")).expect("the seed mask pattern compiles")
}

fn seed_mask_head_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| full_re(SEED_MASK_HEAD_PATTERN))
}

fn seed_mask_more_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| full_re(SEED_MASK_MORE_PATTERN))
}

fn seed_mask_preview_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| full_re(SEED_MASK_PREVIEW_PATTERN))
}

/// The first line of a tool output a session seed carried masked
/// (`render_seed_mask_head`).
pub fn render_seed_mask_head(tool_name: &str, characters: usize, error: bool) -> String {
    let reported = if error { "; it reported an error" } else { "" };
    format!(
        "[Output of {tool_name} from an earlier turn, {characters} characters, not in this context{reported}.]"
    )
}

/// The line that says how many kept lines did not fit the mask
/// (`render_seed_mask_more`).
pub fn render_seed_mask_more(count: usize) -> String {
    format!("(+{count} more such lines not kept)")
}

/// The line above the head of the output a mask carries
/// (`render_seed_mask_preview_heading`).
pub fn render_seed_mask_preview_heading(characters: usize) -> String {
    format!("It began with {characters} characters:")
}

/// What a seed's mask of a tool output carries besides its own wording
/// (`SeedMask`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SeedMask {
    /// The lines of the original output the mask kept, and the head it began with.
    pub lines: Vec<String>,
    /// Whether the mask says the output was an error.
    pub reported_error: bool,
    /// How long the whole output was, as the decimal text of the number.
    pub characters: String,
}

/// `int(digits)` for a run of Unicode decimal digits, as the text of the
/// number (a number the reference holds whatever its size).
fn decimal_text(digits: &str) -> String {
    let ascii: String = digits
        .chars()
        .filter_map(|c| c.to_digit(10).or_else(|| unicode_digit(c)))
        .filter_map(|d| char::from_digit(d, 10))
        .collect();
    let trimmed = ascii.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `parse_seed_mask(text)`: the content of a seed mask in `text`, or `None`
/// when `text` is no mask.
pub fn parse_seed_mask(text: &str) -> Option<SeedMask> {
    let stripped = text.trim_start_matches(py_isspace);
    let lines = crate::runtime::result_eviction::py_splitlines(stripped);
    let first = lines.first()?;
    let head = seed_mask_head_re().captures(py_rstrip(first))?;
    let kept = lines[1..]
        .iter()
        .filter(|line| {
            let line = py_strip(line);
            line != SEED_MASK_KEPT_HEADING
                && !seed_mask_more_re().is_match(line)
                && !seed_mask_preview_re().is_match(line)
        })
        .map(|line| (*line).to_string())
        .collect();
    Some(SeedMask {
        lines: kept,
        reported_error: head.name("error").is_some(),
        characters: decimal_text(&head["characters"]),
    })
}

/// `is_compacted_placeholder(text)`: the stripped text begins with the marker.
pub fn is_compacted_placeholder(text: &str) -> bool {
    let stripped = py_strip(text);
    stripped
        .strip_prefix(PROTOCOL_COMPACTED_TOOL_RESULT_V1)
        .is_some_and(|rest| rest.starts_with(':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(tool: &str, preview: &str) -> CompactionSourceRef {
        CompactionSourceRef {
            blob_ref: "blob-1".into(),
            sha256: "ab12".into(),
            original_tokens: 42,
            label: "tool_result".into(),
            tool_name: tool.into(),
            preview: preview.into(),
        }
    }

    #[test]
    fn round_trip() {
        let r = reference("Read|x", "Привет\nмир|");
        let text = render_compacted_placeholder(&r, CompactionVariant::Rerun);
        assert!(is_compacted_placeholder(&format!("  {text}\nnote")));
        let (back, variant) = parse_compacted_placeholder(&text).unwrap().unwrap();
        assert_eq!(back, r);
        assert_eq!(variant, CompactionVariant::Rerun);
    }

    #[test]
    fn legacy_and_errors() {
        let legacy = "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|tool_result";
        let (back, _) = parse_compacted_placeholder(legacy).unwrap().unwrap();
        assert_eq!(back.tool_name, "");
        assert_eq!(parse_compacted_placeholder("nope").unwrap(), None);
        assert!(
            parse_compacted_placeholder("PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b||7|l|YQ|")
                .is_err()
        );
        assert_eq!(decimal_value("٤٢"), Some(42));
    }
}
