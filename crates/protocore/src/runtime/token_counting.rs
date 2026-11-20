// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/token_counting.py @ 0e80b0c.
//!
//! The multilingual chars-per-token heuristic: a pre-flight estimate, not a
//! provider count. The reason it exists is that a JSON escape of a Cyrillic
//! character costs about six ASCII bytes for one source character, so one
//! ratio for a whole text is wrong by a wide margin on mixed content.
//!
//! The estimate is the native estimator of the reference's
//! `protocore._native.estimate_tokens` contract: equal to the Python one for
//! every text and every tuning - the same partition, the same divisions in the
//! same order, the same ties-to-even rounding, `f64` for Python's `float`.

use serde::{Deserialize, Serialize};

use crate::contracts::runtime_constants::LoopConstants;

/// Per-text language profile for the chars-per-token heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LanguageProfile {
    /// Prose in a Latin script.
    LatinProse,
    /// Prose in Cyrillic.
    CyrillicProse,
    /// Cyrillic written as `\u` escapes in JSON.
    CyrillicInJsonEscape,
    /// Chinese, Japanese or Korean.
    Cjk,
    /// JSON structure (punctuation, keys).
    JsonStruct,
}

impl LanguageProfile {
    /// Every profile, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::LatinProse,
        Self::CyrillicProse,
        Self::CyrillicInJsonEscape,
        Self::Cjk,
        Self::JsonStruct,
    ];

    /// Wire value, which the reference also uses as the member name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LatinProse => "latin_prose",
            Self::CyrillicProse => "cyrillic_prose",
            Self::CyrillicInJsonEscape => "cyrillic_in_json_escape",
            Self::Cjk => "cjk",
            Self::JsonStruct => "json_struct",
        }
    }
}

/// The share of structural punctuation from which a text is JSON structure.
const JSON_STRUCT_SHARE: f64 = 0.30;

/// Length of a `\u04XX` escape, in characters.
const ESCAPE_LEN: usize = 6;

/// The five chars-per-token ratios, as plain numbers: what the native
/// estimator is handed, so it knows nothing of the shape of the constants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TokenRatios {
    /// Characters per token of Latin prose.
    pub latin: f64,
    /// Characters per token of Cyrillic prose.
    pub cyrillic: f64,
    /// Characters per token of Cyrillic escaped in JSON.
    pub cyrillic_json_escape: f64,
    /// Characters per token of CJK text.
    pub cjk: f64,
    /// Characters per token of JSON structure.
    pub json_struct: f64,
}

impl TokenRatios {
    /// The ratios a snapshot configures.
    pub fn of(rc: &LoopConstants) -> Self {
        Self {
            latin: rc.token_count_chars_per_token_latin,
            cyrillic: rc.token_count_chars_per_token_cyrillic,
            cyrillic_json_escape: rc.token_count_chars_per_token_cyrillic_json_escape,
            cjk: rc.token_count_chars_per_token_cjk,
            json_struct: rc.token_count_chars_per_token_json_struct,
        }
    }

    /// Whether any ratio is zero, which Python's division refuses.
    fn has_zero(&self) -> bool {
        [
            self.latin,
            self.cyrillic,
            self.cyrillic_json_escape,
            self.cjk,
            self.json_struct,
        ]
        .contains(&0.0)
    }
}

/// `[\u0400-\u04FF]`: the Cyrillic block.
fn is_cyrillic(ch: char) -> bool {
    ('\u{0400}'..='\u{04FF}').contains(&ch)
}

/// `[\u3000-\u9FFF]`: the CJK span.
fn is_cjk(ch: char) -> bool {
    ('\u{3000}'..='\u{9FFF}').contains(&ch)
}

/// Structural JSON punctuation, costed at its own ratio.
fn is_json_struct(ch: char) -> bool {
    matches!(ch, '{' | '}' | '[' | ']' | '"' | ',' | ':')
}

/// Whether `bytes` starts with `\u04` and two hex digits.
fn escape_at(bytes: &[u8]) -> bool {
    bytes.len() >= ESCAPE_LEN
        && bytes[..4] == *b"\\u04"
        && bytes[4].is_ascii_hexdigit()
        && bytes[5].is_ascii_hexdigit()
}

/// Characters in non-overlapping `\u04XX` escapes, leftmost first, as
/// `re.finditer(r"\\u04[0-9a-fA-F]{2}")` finds them. The pattern is ASCII,
/// so a byte scan sees exactly the matches the character scan would.
fn escape_chars(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut found = 0;
    while index < bytes.len() {
        if escape_at(&bytes[index..]) {
            found += ESCAPE_LEN;
            index += ESCAPE_LEN;
        } else {
            index += 1;
        }
    }
    found
}

/// Classify `text` into a [`LanguageProfile`]: the first rule that matches,
/// in order - `\u04xx` escapes, Cyrillic, CJK, then at least 30% structural
/// punctuation; anything else is Latin prose.
pub fn detect_profile(text: &str) -> LanguageProfile {
    if text.is_empty() {
        return LanguageProfile::LatinProse;
    }
    if escape_chars(text) > 0 {
        return LanguageProfile::CyrillicInJsonEscape;
    }
    if text.chars().any(is_cyrillic) {
        return LanguageProfile::CyrillicProse;
    }
    if text.chars().any(is_cjk) {
        return LanguageProfile::Cjk;
    }
    let total = text.chars().count();
    let structural = text.chars().filter(|c| is_json_struct(*c)).count();
    if structural > 0 && count_as_f64(structural) / count_as_f64(total) >= JSON_STRUCT_SHARE {
        return LanguageProfile::JsonStruct;
    }
    LanguageProfile::LatinProse
}

/// The chars-per-token ratio a profile is costed at.
pub fn chars_per_token(profile: LanguageProfile, rc: &LoopConstants) -> f64 {
    match profile {
        LanguageProfile::LatinProse => rc.token_count_chars_per_token_latin,
        LanguageProfile::CyrillicProse => rc.token_count_chars_per_token_cyrillic,
        LanguageProfile::CyrillicInJsonEscape => {
            rc.token_count_chars_per_token_cyrillic_json_escape
        }
        LanguageProfile::Cjk => rc.token_count_chars_per_token_cjk,
        LanguageProfile::JsonStruct => rc.token_count_chars_per_token_json_struct,
    }
}

/// A character count as Python's `int / float` reads it. Exact below 2^53,
/// which no text in memory reaches.
#[allow(clippy::cast_precision_loss)]
fn count_as_f64(count: usize) -> f64 {
    count as f64
}

/// Why an estimate has no integer answer, as Python's arithmetic reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateError {
    /// A ratio is zero: `float division by zero`.
    ZeroRatio,
    /// The sum is infinite: `round()` cannot make an int of it.
    Infinite,
    /// The sum is NaN.
    NotANumber,
}

/// The unrounded sum of the partition: each character costed at its own
/// class's ratio, highest-cost class first - escape sequences, remaining
/// Cyrillic, CJK, structural punctuation, everything else as Latin - summed
/// in the reference's order. `None` for empty text, whose estimate is 0.
pub fn estimate_sum(text: &str, ratios: &TokenRatios) -> Result<Option<f64>, EstimateError> {
    if text.is_empty() {
        return Ok(None);
    }
    let escaped = escape_chars(text);
    let mut cyrillic = 0usize;
    let mut cjk = 0usize;
    let mut structural = 0usize;
    let mut total = 0usize;
    for ch in text.chars() {
        total += 1;
        if is_cyrillic(ch) {
            cyrillic += 1;
        } else if is_cjk(ch) {
            cjk += 1;
        } else if is_json_struct(ch) {
            structural += 1;
        }
    }
    if ratios.has_zero() {
        return Err(EstimateError::ZeroRatio);
    }
    // An escape is pure ASCII, so its `\u04` hex digits are not Cyrillic
    // characters and the counts never overlap; the rest is Latin.
    let latin = total - escaped - cyrillic - cjk - structural;
    Ok(Some(
        count_as_f64(escaped) / ratios.cyrillic_json_escape
            + count_as_f64(cyrillic) / ratios.cyrillic
            + count_as_f64(cjk) / ratios.cjk
            + count_as_f64(structural) / ratios.json_struct
            + count_as_f64(latin) / ratios.latin,
    ))
}

/// `max(1, round(sum))` of a finite sum, ties to even; `None` when the
/// rounded value is outside `i64` (Python's int has no such limit, so the
/// caller answers it as a big integer).
pub fn round_estimate(sum: f64) -> Result<Option<i64>, EstimateError> {
    if sum.is_nan() {
        return Err(EstimateError::NotANumber);
    }
    if sum.is_infinite() {
        return Err(EstimateError::Infinite);
    }
    let rounded = sum.round_ties_even();
    // 2^63: every f64 below it in magnitude converts to i64 exactly.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if rounded <= -LIMIT {
        return Ok(Some(1));
    }
    if rounded >= LIMIT {
        return Ok(None);
    }
    #[allow(clippy::cast_possible_truncation)]
    let integral = rounded as i64;
    Ok(Some(integral.max(1)))
}

/// Estimate the tokens of `text` under the given ratios. Empty text is 0;
/// anything else at least 1.
pub fn estimate_tokens_with(text: &str, ratios: &TokenRatios) -> Result<i64, EstimateError> {
    match estimate_sum(text, ratios)? {
        None => Ok(0),
        Some(sum) => Ok(round_estimate(sum)?.unwrap_or(i64::MAX)),
    }
}

/// Estimate the tokens of `text` under the ratios `rc` configures. The
/// ratios of a snapshot are validated > 0, so this has an answer for every
/// valid snapshot.
pub fn estimate_tokens(text: &str, rc: &LoopConstants) -> i64 {
    estimate_tokens_with(text, &TokenRatios::of(rc)).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc() -> LoopConstants {
        LoopConstants::default()
    }

    #[test]
    fn profiles_are_detected_in_priority_order() {
        assert_eq!(detect_profile("hello world"), LanguageProfile::LatinProse);
        assert_eq!(detect_profile("Привет"), LanguageProfile::CyrillicProse);
        assert_eq!(
            detect_profile(r#""\u041f\u0440""#),
            LanguageProfile::CyrillicInJsonEscape
        );
        assert_eq!(detect_profile("你好"), LanguageProfile::Cjk);
        assert_eq!(
            detect_profile(r#"{"k": [1, 2, 3], "v": null}"#),
            LanguageProfile::JsonStruct
        );
        assert_eq!(detect_profile(""), LanguageProfile::LatinProse);
    }

    #[test]
    fn a_pure_class_matches_its_own_ratio() {
        let rc = rc();
        assert_eq!(estimate_tokens(&"a".repeat(1000), &rc), 250);
        assert_eq!(estimate_tokens(&"я".repeat(1000), &rc), 400);
        assert_eq!(estimate_tokens(&"你".repeat(1000), &rc), 667);
        assert_eq!(estimate_tokens(&r"\u0440".repeat(1000), &rc), 5000);
        assert_eq!(estimate_tokens("", &rc), 0);
        assert_eq!(estimate_tokens("h", &rc), 1);
    }

    #[test]
    fn escapes_do_not_overlap_and_near_misses_do_not_count() {
        assert_eq!(escape_chars(r"\u04z9 \u04 \\u0430"), 6);
        assert_eq!(escape_chars(r"\u0430\u0431"), 12);
        assert_eq!(escape_chars(r"\u043"), 0);
    }

    #[test]
    fn a_zero_ratio_is_python_s_division_error() {
        let ratios = TokenRatios {
            latin: 0.0,
            ..TokenRatios::of(&rc())
        };
        assert_eq!(
            estimate_tokens_with("abc", &ratios),
            Err(EstimateError::ZeroRatio)
        );
        assert_eq!(estimate_tokens_with("", &ratios), Ok(0));
    }

    #[test]
    fn rounding_is_ties_to_even() {
        assert_eq!(round_estimate(2.5), Ok(Some(2)));
        assert_eq!(round_estimate(3.5), Ok(Some(4)));
        assert_eq!(round_estimate(0.2), Ok(Some(1)));
        assert_eq!(round_estimate(f64::NAN), Err(EstimateError::NotANumber));
        assert_eq!(round_estimate(1e300), Ok(None));
    }
}
