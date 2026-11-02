// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multilingual token-counting heuristic.
//!
//! A pre-flight estimator, not a provider count: `ILLMProvider::count_tokens`
//! is the exact number. The reason this exists at all is that a JSON escape of
//! a Cyrillic character costs roughly six ASCII bytes for one source
//! character, so a single chars-per-token ratio is wrong by a wide margin on
//! mixed content.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::contracts::RuntimeConstants;

/// Per-text language profile for the chars-per-token heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageProfile {
    LatinProse,
    CyrillicProse,
    CyrillicInJsonEscape,
    Cjk,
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

    /// Wire value, which upstream also uses as the member name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LatinProse => "latin_prose",
            Self::CyrillicProse => "cyrillic_prose",
            Self::CyrillicInJsonEscape => "cyrillic_in_json_escape",
            Self::Cjk => "cjk",
            Self::JsonStruct => "json_struct",
        }
    }

    /// Resolve a wire value.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == value)
    }
}

/// Cyrillic-in-JSON-escape detector: `\uNNNN` where `NNNN` is in `[0400, 04FF]`.
pub const CYRILLIC_JSON_ESCAPE_PATTERN: &str = r"\\u04[0-9a-fA-F]{2}";

/// The Cyrillic block and the CJK span, as the character classes that name
/// them. The counting reads a character at a time; these are the same two
/// ranges written as patterns.
pub const CYRILLIC_PATTERN: &str = "[\u{0400}-\u{04FF}]";
pub const CJK_PATTERN: &str = "[\u{3000}-\u{9FFF}]";

/// Structural JSON punctuation, costed at its own ratio.
pub const JSON_STRUCT_CHARS: &str = "{}[]\",:";

static CYRILLIC_JSON_ESCAPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(CYRILLIC_JSON_ESCAPE_PATTERN).expect("escape detector compiles"));

/// Whether `ch` is in the Cyrillic block the heuristic costs separately.
fn is_cyrillic(ch: char) -> bool {
    ('\u{0400}'..='\u{04FF}').contains(&ch)
}

/// Whether `ch` is in the CJK span the heuristic costs separately.
fn is_cjk(ch: char) -> bool {
    ('\u{3000}'..='\u{9FFF}').contains(&ch)
}

/// Structural JSON punctuation, costed at its own ratio.
fn is_json_struct(ch: char) -> bool {
    matches!(ch, '{' | '}' | '[' | ']' | '"' | ',' | ':')
}

/// Classify `text` into a [`LanguageProfile`].
///
/// First match wins, in order: `\u04xx` escapes, Cyrillic, CJK, then at least
/// 30% structural punctuation. Anything else is Latin prose.
pub fn detect_profile(text: &str) -> LanguageProfile {
    if text.is_empty() {
        return LanguageProfile::LatinProse;
    }
    if CYRILLIC_JSON_ESCAPE_RE.is_match(text) {
        return LanguageProfile::CyrillicInJsonEscape;
    }
    if text.chars().any(is_cyrillic) {
        return LanguageProfile::CyrillicProse;
    }
    if text.chars().any(is_cjk) {
        return LanguageProfile::Cjk;
    }
    let total = text.chars().count();
    let struct_count = text.chars().filter(|c| is_json_struct(*c)).count();
    if struct_count > 0 && (struct_count as f64 / total as f64) >= 0.30 {
        return LanguageProfile::JsonStruct;
    }
    LanguageProfile::LatinProse
}

/// The chars-per-token ratio a profile is costed at.
pub fn chars_per_token(profile: LanguageProfile, rc: &RuntimeConstants) -> f64 {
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

/// Estimate the token count of `text` by partitioning it per character class.
///
/// Each character is costed at its own class's ratio rather than classifying
/// the whole blob by the first rule that matches. Whole-text classification
/// badly over-counts mixed content: one `\u04xx` escape, or one Cyrillic
/// character anywhere, used to push tens of thousands of Latin characters into
/// a bucket three times too expensive and trip compaction on healthy history.
///
/// The partition counts every character exactly once, highest-cost class
/// first: escape sequences, then remaining Cyrillic, then CJK, then structural
/// punctuation, then everything else as Latin.
pub fn estimate_tokens(text: &str, rc: &RuntimeConstants) -> i64 {
    if text.is_empty() {
        return 0;
    }

    let mut escape_chars = 0usize;
    for m in CYRILLIC_JSON_ESCAPE_RE.find_iter(text) {
        escape_chars += m.as_str().chars().count();
    }

    let mut cyrillic_chars = 0usize;
    let mut cjk_chars = 0usize;
    let mut struct_chars = 0usize;
    let mut total_chars = 0usize;
    for ch in text.chars() {
        total_chars += 1;
        if is_cyrillic(ch) {
            cyrillic_chars += 1;
        } else if is_cjk(ch) {
            cjk_chars += 1;
        } else if is_json_struct(ch) {
            struct_chars += 1;
        }
    }

    // A `\uNNNN` escape is pure ASCII, so its `\u04` hex digits are not
    // Cyrillic characters and the two counts cannot overlap. Whatever is left
    // falls through to the Latin bucket.
    let latin_chars = total_chars as f64
        - escape_chars as f64
        - cyrillic_chars as f64
        - cjk_chars as f64
        - struct_chars as f64;

    let total = escape_chars as f64 / rc.token_count_chars_per_token_cyrillic_json_escape
        + cyrillic_chars as f64 / rc.token_count_chars_per_token_cyrillic
        + cjk_chars as f64 / rc.token_count_chars_per_token_cjk
        + struct_chars as f64 / rc.token_count_chars_per_token_json_struct
        + latin_chars / rc.token_count_chars_per_token_latin;

    // Ties round to even, which is what the upstream estimator's rounding does.
    (total.round_ties_even() as i64).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_detected_in_priority_order() {
        assert_eq!(detect_profile("hello world"), LanguageProfile::LatinProse);
        assert_eq!(
            detect_profile("\u{041f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}"),
            LanguageProfile::CyrillicProse
        );
        assert_eq!(
            detect_profile(r#""\u041f\u0440\u0438""#),
            LanguageProfile::CyrillicInJsonEscape
        );
        assert_eq!(detect_profile("\u{4f60}\u{597d}"), LanguageProfile::Cjk);
        assert_eq!(
            detect_profile(r#"{"k": [1, 2, 3], "v": null}"#),
            LanguageProfile::JsonStruct
        );
        assert_eq!(detect_profile(""), LanguageProfile::LatinProse);
    }

    #[test]
    fn an_escape_is_costed_above_prose() {
        let rc = RuntimeConstants::default();
        assert!(
            chars_per_token(LanguageProfile::CyrillicInJsonEscape, &rc)
                < chars_per_token(LanguageProfile::CyrillicProse, &rc)
        );
    }

    #[test]
    fn a_pure_class_matches_its_own_ratio() {
        let rc = RuntimeConstants::default();
        assert_eq!(estimate_tokens(&"a".repeat(1000), &rc), 250);
        assert_eq!(estimate_tokens(&"\u{044f}".repeat(1000), &rc), 400);
        assert_eq!(estimate_tokens(&"\u{4f60}".repeat(1000), &rc), 667);
        assert_eq!(estimate_tokens(&r"\u0440".repeat(1000), &rc), 5000);
        assert_eq!(estimate_tokens("", &rc), 0);
    }

    #[test]
    fn one_stray_character_does_not_reclassify_the_blob() {
        let rc = RuntimeConstants::default();
        let latin = "a".repeat(40_000);
        let pure = estimate_tokens(&latin, &rc);
        let with_escape = estimate_tokens(&format!(r"{latin}\u0440"), &rc);
        let with_cyrillic = estimate_tokens(&format!("{latin}\u{044f}"), &rc);
        assert!(with_escape <= pure + 20);
        assert!(with_cyrillic <= pure + 20);
    }

    #[test]
    fn an_estimate_is_never_zero_for_non_empty_text() {
        let rc = RuntimeConstants::default();
        assert!(estimate_tokens("h", &rc) >= 1);
    }
}
