// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/answer_narration.py @ 5e0f073.
//!
//! Find the leading process narration on a delegating leader's answer: the
//! «Теперь у меня есть все материалы. Составлю итоговый обзор.» that opens a
//! reply before the answer itself. This module only measures it; the caller
//! splits the block at the returned offset and marks the first half
//! `collapsed`. No text is ever dropped.
//!
//! Offsets and lengths are counted in characters (code points), as the
//! reference's `str` indices are, so a caller slicing the Python string gets
//! the same cut.
//!
//! Regular expressions are the reference's patterns under the `regex` crate
//! with `(?i)`; the one look-behind (`_SENTENCE_END`) is a hand-written split.
//! Known differences of the character classes (`\s`, `\w`, `\W` and
//! case folding are Unicode in both engines, but the tables differ at the
//! edges: Python's `\s` also matches U+001C..U+001F, and Python's
//! IGNORECASE folds `i` with U+0130/U+0131) are listed in
//! `docs/native/terminal.md`.

use std::sync::LazyLock;

use regex::Regex;

/// `re.compile(pattern)`, with Python's tables (`pyre`).
fn compile(pattern: &str) -> Regex {
    crate::runtime::text_analysis::pyre::compile(pattern, false)
        .expect("a pattern of the reference compiles")
}

/// `re.compile(pattern, re.IGNORECASE)`, with Python's folding (`pyre`).
fn compile_ignorecase(pattern: &str) -> Regex {
    crate::runtime::text_analysis::pyre::compile(pattern, true)
        .expect("a pattern of the reference compiles")
}

/// The reference's pattern text of `_SELF` (`answer_narration.py:54`).
pub const SELF_PATTERN: &str =
    r#"(?:^|\W)(?:у\s+меня|я\s|мне\s|мною|i\s|i'll|i'm|i've|let\s+me|let's|we\s)"#;

static SELF_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(SELF_PATTERN));

/// The reference's pattern text of `_ENOUGH` (`answer_narration.py:61`).
pub const ENOUGH_PATTERN: &str = r#"(?:достаточно|хватает|\bвс(?:е|ё|ю|я|ем|ех|еми|его|ей)\b|\bвесь\b|полн|целиком|enough|sufficient|all\s|good\s|comprehensive|rich\s|complete|full\s)"#;

static ENOUGH_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(ENOUGH_PATTERN));

/// The reference's pattern text of `_MATERIAL` (`answer_narration.py:71`).
pub const MATERIAL_PATTERN: &str = r#"(?:материал|источник|данны|информаци|файл|подбор|сниппет|наход|выдерж|картин|аспект|раздел|source|material|data|file|finding|snippet|excerpt|reference|collection|set\s+of)"#;

static MATERIAL_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(MATERIAL_PATTERN));

/// The reference's pattern text of `_DONE` (`answer_narration.py:79`).
pub const DONE_PATTERN: &str = r#"(?:прочитан|собран|получен|найден|проверен|изучен|просмотрен|gathered|collected|retrieved|reviewed)"#;

static DONE_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(DONE_PATTERN));

/// The reference's pattern text of `_ACT_1SG` (`answer_narration.py:88`).
pub const ACT_1SG_PATTERN: &str =
    r#"^\W*(?:получил|прочитал|собрал|наш[её]л|изучил|просмотрел|проверил|сверил)"#;

static ACT_1SG_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(ACT_1SG_PATTERN));

/// The reference's pattern text of `_INTENT_VERB` (`answer_narration.py:94`).
pub const INTENT_VERB_PATTERN: &str = r#"(?:^|\W)(?:соста[вб][а-яё]*|напиш[уy][а-яё]*|сформулиру[юe][а-яё]*|подготовл[юe][а-яё]*|собер[уy][а-яё]*|сформиру[юe][а-яё]*|формиру[юe][а-яё]*|приступа[юe][а-яё]*|начина[юe][а-яё]*|начну|перейд[уy][а-яё]*|изложу|оформл[юe][а-яё]*|свед[уy]|представл[юe][а-яё]*|отвечу|прочита[юe][а-яё]*|проверю|сверю|использую|перенесу|напишем|составим|let\s+me\s+\w+|let's\s+\w+|i(?:'ll|\s+will|\s+am\s+going\s+to)\s+\w+)"#;

static INTENT_VERB_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(INTENT_VERB_PATTERN));

/// The reference's pattern text of `_PURPOSE` (`answer_narration.py:107`).
pub const PURPOSE_PATTERN: &str = r#"(?:для\s+\w+|чтобы\s+\w+|to\s+(?:write|compile|compose|produce|deliver|synthesi[sz]e|summari[sz]e|assemble|answer))"#;

static PURPOSE_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(PURPOSE_PATTERN));

/// The reference's pattern text of `_DELIVERABLE` (`answer_narration.py:114`).
pub const DELIVERABLE_PATTERN: &str =
    r#"(?:обзор|стать|ответ|текст|подбор|резюме|article|review|answer|text|response|summary)"#;

static DELIVERABLE_RE: LazyLock<Regex> = LazyLock::new(|| compile_ignorecase(DELIVERABLE_PATTERN));

/// The reference's pattern text of `_PRESENTATIVE` (`answer_narration.py:123`).
pub const PRESENTATIVE_PATTERN: &str = r#"^\W*(?:вот|ниже|здесь|итак|here|below)\b"#;

static PRESENTATIVE_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_ignorecase(PRESENTATIVE_PATTERN));

/// `re.search(r"\d", sentence)` (`:178`).
static DIGIT_RE: LazyLock<Regex> = LazyLock::new(|| compile(r"\d"));

/// `_MAX_STATE_SENTENCE_CHARS` (`:127`): a longer sentence carries content.
pub const MAX_STATE_SENTENCE_CHARS: usize = 90;

/// `_MAX_INTENT_SENTENCE_CHARS` (`:130`).
pub const MAX_INTENT_SENTENCE_CHARS: usize = 60;

/// The characters that end a sentence (`[.!?…]`).
const SENTENCE_TERMINATORS: [char; 4] = ['.', '!', '?', '…'];

/// `NarrationSpan` (`:133`): how much leading narration the text has, in
/// characters, and whether more text can still change that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct NarrationSpan {
    /// The narration's length, in characters.
    pub length: usize,
    /// Whether more text cannot change it.
    pub settled: bool,
}

impl NarrationSpan {
    /// `found`: some narration was measured.
    pub fn found(&self) -> bool {
        self.length > 0
    }
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// `_is_state` (`:149`): the run claiming its own gathering is complete.
pub fn is_state(sentence: &str) -> bool {
    if !MATERIAL_RE.is_match(sentence) {
        return false;
    }
    if SELF_RE.is_match(sentence) && ENOUGH_RE.is_match(sentence) {
        return true;
    }
    char_len(sentence) <= MAX_STATE_SENTENCE_CHARS
        && !DELIVERABLE_RE.is_match(sentence)
        && (DONE_RE.is_match(sentence) || ACT_1SG_RE.is_match(sentence))
}

/// `_is_intent` (`:165`): the run announcing the deliverable.
pub fn is_intent(sentence: &str, after_state: bool) -> bool {
    if PRESENTATIVE_RE.is_match(sentence) {
        return false;
    }
    if !DELIVERABLE_RE.is_match(sentence) {
        return false;
    }
    if INTENT_VERB_RE.is_match(sentence) || PURPOSE_RE.is_match(sentence) {
        return true;
    }
    after_state && char_len(sentence) <= MAX_INTENT_SENTENCE_CHARS && !DIGIT_RE.is_match(sentence)
}

/// `_SENTENCE_END.split(window)`: split at every run of spaces and tabs
/// that follows a sentence terminator; the run itself is dropped.
fn split_sentences(window: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut previous: Option<char> = None;
    let mut chars = window.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let blank = ch == ' ' || ch == '\t';
        if blank && previous.is_some_and(|p| SENTENCE_TERMINATORS.contains(&p)) {
            let mut end = at + ch.len_utf8();
            while let Some(&(next_at, next)) = chars.peek() {
                if next != ' ' && next != '\t' {
                    break;
                }
                end = next_at + next.len_utf8();
                chars.next();
            }
            parts.push(&window[start..at]);
            start = end;
            previous = Some(' ');
            continue;
        }
        previous = Some(ch);
    }
    parts.push(&window[start..]);
    parts
}

/// The byte offset of the `chars`-th character of `text` (its length when
/// `text` is shorter).
fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(at, _)| at)
}

/// `str.find(sub, start)` in characters.
fn find_from(text: &str, sub: &str, start_chars: usize) -> Option<usize> {
    let from = byte_at(text, start_chars);
    text[from..]
        .find(sub)
        .map(|at| start_chars + char_len(&text[from..from + at]))
}

/// `leading_narration_span(text, *, scan_chars, complete)` (`:184`).
///
/// A `scan_chars` below zero is the reference's negative slice bound: the
/// window ends that many characters before the end of the text.
pub fn leading_narration_span(text: &str, scan_chars: i64, complete: bool) -> NarrationSpan {
    let total = char_len(text);
    // `text[:scan_chars]`.
    let window_chars = if scan_chars >= 0 {
        usize::try_from(scan_chars).unwrap_or(usize::MAX).min(total)
    } else {
        total.saturating_sub(usize::try_from(scan_chars.unsigned_abs()).unwrap_or(usize::MAX))
    };
    let mut window = &text[..byte_at(text, window_chars)];
    // `len(text) > scan_chars`.
    let mut truncated = i64::try_from(total).unwrap_or(i64::MAX) > scan_chars;
    let paragraph_end = window.find("\n\n");
    if let Some(end) = paragraph_end {
        window = &window[..end];
        truncated = false;
    }
    if window.trim().is_empty() {
        return NarrationSpan {
            length: 0,
            settled: complete || truncated,
        };
    }

    let mut consumed = 0usize;
    let mut saw_state = false;
    let mut saw_intent = false;
    let mut stopped_early = false;
    for sentence in split_sentences(window) {
        let terminated = sentence.trim_end().ends_with(SENTENCE_TERMINATORS);
        if !terminated && !complete {
            // The block is still streaming and this is its open sentence.
            break;
        }
        let state = is_state(sentence);
        let intent = is_intent(sentence, saw_state);
        if !state && !intent {
            stopped_early = true;
            break;
        }
        let Some(start) = find_from(text, sentence, consumed) else {
            // Defensive, as in the reference: the window is a prefix of text.
            stopped_early = true;
            break;
        };
        consumed = start + char_len(sentence);
        saw_state = saw_state || state;
        saw_intent = saw_intent || intent;
    }

    let settled = complete || stopped_early || paragraph_end.is_some() || truncated;
    if !(saw_state && saw_intent) {
        return NarrationSpan { length: 0, settled };
    }
    NarrationSpan {
        length: consumed,
        settled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_after_terminators_only() {
        assert_eq!(
            split_sentences("A b. C d!\tE?  F… G"),
            vec!["A b.", "C d!", "E?", "F…", "G"]
        );
        assert_eq!(split_sentences("a.b c"), vec!["a.b c"]);
        assert_eq!(split_sentences("end. "), vec!["end.", ""]);
    }

    #[test]
    fn measures_russian_narration_in_characters() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор.\n\nОтвет.";
        let span = leading_narration_span(text, 600, true);
        assert_eq!(
            span.length,
            "Теперь у меня есть все материалы. Составлю итоговый обзор."
                .chars()
                .count()
        );
        assert!(span.settled);
    }

    #[test]
    fn one_half_alone_is_not_narration() {
        let span = leading_narration_span("У меня есть все данные, которые вы просили.", 600, true);
        assert_eq!(span.length, 0);
    }

    #[test]
    fn an_open_sentence_of_a_stream_is_not_judged() {
        let span = leading_narration_span(
            "Now I have a good collection of sources. Let me compile the art",
            600,
            false,
        );
        assert_eq!(
            span,
            NarrationSpan {
                length: 0,
                settled: false
            }
        );
    }

    #[test]
    fn presentative_ends_the_scan() {
        let span = leading_narration_span(
            "Все материалы собраны. Ниже — полный связный обзор.",
            600,
            true,
        );
        assert_eq!(span.length, 0);
        assert!(span.settled);
    }

    #[test]
    fn negative_scan_is_a_slice_from_the_end() {
        let text = "Все материалы собраны. Составлю обзор.";
        let span = leading_narration_span(text, -1, true);
        assert_eq!(
            span.length,
            "Все материалы собраны. Составлю обзор".chars().count()
        );
    }
}
