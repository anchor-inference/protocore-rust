// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The leading process narration on a delegating leader's answer.
//!
//! A run that farmed its work out to subagents opens its reply by saying where
//! its own work has got to — "now I have all the material, let me write the
//! review" — and only then answers. The narration and the answer are one block
//! by construction, because the terminal tool carries no answer field and the
//! reply is therefore prose; the first sentence of that prose is the first
//! thing a reader sees.
//!
//! This measures the narration and nothing more. The caller splits the block
//! at the offset and marks the first half collapsed; no text is ever dropped.
//!
//! Reading text to decide visibility is otherwise refused throughout the
//! runtime, and for a good reason: a person asking about a config format gets
//! an answer that looks exactly like a model thinking aloud about one, so a
//! shape rule eats real answers. Three things keep this narrow enough anyway.
//! The caller applies it only to a run that actually delegated, where the
//! shape is near-universal rather than merely common. The verdict needs BOTH
//! halves in the leading sentences — a first-person claim about the material
//! gathered, and an announcement of intent to produce the deliverable —
//! because either half alone is ordinary prose. And the scan stops at the
//! first sentence that is not narration, never leaves the first paragraph and
//! never reaches past the ceiling, so the worst case is a leading sentence
//! rendered as a chip rather than a missing reply.
//!
//! An opener that frames the answer's own scope is deliberately a different
//! thing and does not match: it is about the subject, in the third person, and
//! addresses the reader.

use std::sync::LazyLock;

use regex::Regex;

/// The speaker referring to itself.
pub const SELF_PATTERN: &str = r"(?:^|\W)(?:у\s+меня|я\s|мне\s|мною|i\s|i'll|i'm|i've|let\s+me|let's|we\s)";

static SELF_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i){SELF_PATTERN}"))
        .expect("self reference")
});

/// The claim that the gathering is finished.
///
/// Narration says the work is complete; an answer says what is true.
pub const ENOUGH_PATTERN: &str = r"(?:достаточно|хватает|\bвс(?:е|ё|ю|я|ем|ех|еми|его|ей)\b|\bвесь\b|полн|целиком|enough|sufficient|all\s|good\s|comprehensive|rich\s|complete|full\s)";

static ENOUGH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        &format!("(?i){ENOUGH_PATTERN}"),
    )
    .expect("completion claim")
});

/// What was gathered — raw work material, never the deliverable itself.
///
/// The Russian stems stop short of the fill vowel so they survive inflection.
pub const MATERIAL_PATTERN: &str = r"(?:материал|источник|данны|информаци|файл|подбор|сниппет|наход|выдерж|картин|аспект|раздел|source|material|data|file|finding|snippet|excerpt|reference|collection|set\s+of)";

static MATERIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        &format!("(?i){MATERIAL_PATTERN}"),
    )
    .expect("work material")
});

/// The same completion claim made without a pronoun.
pub const DONE_PATTERN: &str = r"(?:прочитан|собран|получен|найден|проверен|изучен|просмотрен|gathered|collected|retrieved|reviewed)";

static DONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        &format!("(?i){DONE_PATTERN}"),
    )
    .expect("done claim")
});

/// A first-person past act opening a sentence.
///
/// Anchored at the start because these forms are also ordinary narrative prose
/// in the middle of a sentence about somebody else.
pub const ACT_1SG_PATTERN: &str = r"^\W*(?:получил|прочитал|собрал|наш[её]л|изучил|просмотрел|проверил|сверил)";

static ACT_1SG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i){ACT_1SG_PATTERN}"))
        .expect("first person act")
});

/// The announcement half of the shape.
pub const INTENT_VERB_PATTERN: &str = r"(?:^|\W)(?:соста[вб][а-яё]*|напиш[уy][а-яё]*|сформулиру[юe][а-яё]*|подготовл[юe][а-яё]*|собер[уy][а-яё]*|сформиру[юe][а-яё]*|формиру[юe][а-яё]*|приступа[юe][а-яё]*|начина[юe][а-яё]*|начну|перейд[уy][а-яё]*|изложу|оформл[юe][а-яё]*|свед[уy]|представл[юe][а-яё]*|отвечу|прочита[юe][а-яё]*|проверю|сверю|использую|перенесу|напишем|составим|let\s+me\s+\w+|let's\s+\w+|i(?:'ll|\s+will|\s+am\s+going\s+to)\s+\w+)";

static INTENT_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        &format!("(?i){INTENT_VERB_PATTERN}"),
    )
    .expect("intent verb")
});

/// The same announcement carried by a purpose phrase instead of a verb.
pub const PURPOSE_PATTERN: &str = r"(?:для\s+\w+|чтобы\s+\w+|to\s+(?:write|compile|compose|produce|deliver|synthesi[sz]e|summari[sz]e|assemble|answer))";

static PURPOSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        &format!("(?i){PURPOSE_PATTERN}"),
    )
    .expect("purpose phrase")
});

/// The thing being produced, as the narration names it.
pub const DELIVERABLE_PATTERN: &str = r"(?:обзор|стать|ответ|текст|подбор|резюме|article|review|answer|text|response|summary)";

static DELIVERABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i){DELIVERABLE_PATTERN}"))
        .expect("deliverable")
});

/// A sentence that hands the answer to the reader.
///
/// It is part of the answer however much it resembles an announcement, so it
/// ends the scan rather than being consumed by it.
pub const PRESENTATIVE_PATTERN: &str = r"^\W*(?:вот|ниже|здесь|итак|here|below)\b";

static PRESENTATIVE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){PRESENTATIVE_PATTERN}")).expect("presentative"));

/// A digit anywhere in the sentence.
static DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d").expect("digit"));

/// A sentence longer than this cannot be the bare completion claim; at that
/// length it is carrying content.
pub const MAX_STATE_SENTENCE_CHARS: usize = 90;

/// …and the bare announcement is shorter still.
pub const MAX_INTENT_SENTENCE_CHARS: usize = 60;

/// How much leading narration the text has, and whether that can still grow.
///
/// `settled` is the streaming half of the contract. A caller reading a live
/// stream sees a prefix of the final text, and the answer to "how long is the
/// narration" can only ever GROW as more sentences arrive, so acting on an
/// unsettled span would cut the run of narration in half. It is true exactly
/// when more text cannot change the length: the scan ended on a paragraph
/// break, on a sentence that is not narration, or at the ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NarrationSpan {
    pub length: usize,
    pub settled: bool,
}

impl NarrationSpan {
    pub fn found(&self) -> bool {
        self.length > 0
    }
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// The byte offset of a character index, or the end of the text.
fn byte_at(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map(|(offset, _)| offset)
        .unwrap_or(text.len())
}

/// The first `count` characters.
fn head(text: &str, count: usize) -> &str {
    &text[..byte_at(text, count)]
}

/// Where `needle` next stands in `haystack`, as a character index.
fn char_find(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    let start = byte_at(haystack, from);
    haystack[start..]
        .find(needle)
        .map(|offset| from + char_len(&haystack[start..start + offset]))
}

/// Split a window into sentences on terminal punctuation.
///
/// Intra-line whitespace after a full stop separates; a newline deliberately
/// does not, because the scan never crosses a paragraph break and a single
/// newline inside one belongs to the sentence it interrupts.
fn sentences(window: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = window.char_indices().collect();
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0_usize;
    let mut index = 0_usize;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        let spaced = ch == ' ' || ch == '\t';
        let after_stop = index > 0 && matches!(chars[index - 1].1, '.' | '!' | '?' | '…');
        if spaced && after_stop {
            let mut end = index;
            while end < chars.len() && matches!(chars[end].1, ' ' | '\t') {
                end += 1;
            }
            parts.push(&window[start..offset]);
            start = if end < chars.len() {
                chars[end].0
            } else {
                window.len()
            };
            index = end;
            continue;
        }
        index += 1;
    }
    parts.push(&window[start..]);
    parts
}

/// The run claiming its own gathering is complete.
pub fn is_state(sentence: &str) -> bool {
    if !MATERIAL.is_match(sentence) {
        return false;
    }
    if SELF_REF.is_match(sentence) && ENOUGH.is_match(sentence) {
        return true;
    }
    // The pronoun-free form. Kept short and required to name no deliverable so
    // it cannot swallow a sentence where the material appears in a subordinate
    // phrase and the sentence is really about the review it is handing over.
    char_len(sentence) <= MAX_STATE_SENTENCE_CHARS
        && !DELIVERABLE.is_match(sentence)
        && (DONE.is_match(sentence) || ACT_1SG.is_match(sentence))
}

/// The run announcing that it is about to write the deliverable.
pub fn is_intent(sentence: &str, after_state: bool) -> bool {
    if PRESENTATIVE.is_match(sentence) {
        return false;
    }
    if !DELIVERABLE.is_match(sentence) {
        return false;
    }
    if INTENT_VERB.is_match(sentence) || PURPOSE.is_match(sentence) {
        return true;
    }
    // Once the state claim has been made, a short sentence naming the
    // deliverable and nothing else IS the announcement, whatever verb it uses
    // — which is what keeps a mistyped one from leaving half the narration on
    // the reader's surface. A digit disqualifies it: a count or a size is a
    // claim about the work, not an intention.
    after_state && char_len(sentence) <= MAX_INTENT_SENTENCE_CHARS && !DIGIT.is_match(sentence)
}

/// Measure the run of process narration at the head of `text`.
///
/// `complete` says whether `text` is the whole block. A live stream passes
/// false: a trailing fragment with no terminal punctuation is then ignored —
/// it may still turn into a narration sentence, or into the answer — and the
/// span reports itself unsettled. History passes true, where the last sentence
/// may legitimately lack a full stop and nothing can change.
///
/// Returns a zero-length span unless BOTH halves of the shape are present in
/// the leading sentences. The caller still has to check that enough answer
/// survives after the prefix; this does not know how long the block will be.
pub fn leading_narration_span(text: &str, scan_chars: usize, complete: bool) -> NarrationSpan {
    let mut window = head(text, scan_chars);
    let paragraph_end = char_find(window, "\n\n", 0);
    let mut truncated = char_len(text) > scan_chars;
    if let Some(end) = paragraph_end {
        window = head(window, end);
        truncated = false;
    }
    if window.trim().is_empty() {
        return NarrationSpan {
            length: 0,
            settled: complete || truncated,
        };
    }

    let mut consumed = 0_usize;
    let mut saw_state = false;
    let mut saw_intent = false;
    let mut stopped_early = false;
    for sentence in sentences(window) {
        let terminated = sentence
            .trim_end()
            .ends_with(['.', '!', '?', '…']);
        if !terminated && !complete {
            // The block is still streaming and this is its open sentence. It
            // has no verdict yet, and guessing one would cut the narration
            // mid-run.
            break;
        }
        let state = is_state(sentence);
        let intent = is_intent(sentence, saw_state);
        if !state && !intent {
            stopped_early = true;
            break;
        }
        let Some(start) = char_find(text, sentence, consumed) else {
            stopped_early = true;
            break;
        };
        consumed = start + char_len(sentence);
        saw_state = saw_state || state;
        saw_intent = saw_intent || intent;
    }

    // Settled once nothing arriving later can lengthen the run: the scan met a
    // non-narration sentence, ran into the paragraph break or the ceiling, or
    // the text is already whole.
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
    fn a_blank_window_finds_nothing() {
        let span = leading_narration_span("   ", 400, true);
        assert!(!span.found());
        assert!(span.settled);
    }

    #[test]
    fn both_halves_together_are_narration() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор. Первое: ...";
        let span = leading_narration_span(text, 400, true);
        assert!(span.found());
        assert_eq!(
            head(text, span.length),
            "Теперь у меня есть все материалы. Составлю итоговый обзор."
        );
    }

    #[test]
    fn the_state_half_alone_is_ordinary_prose() {
        let text = "У меня есть все данные, которые вы просили. Вот они.";
        assert!(!leading_narration_span(text, 400, true).found());
    }

    #[test]
    fn the_intent_half_alone_is_ordinary_prose() {
        let text = "Составлю обзор. Начнём.";
        assert!(!leading_narration_span(text, 400, true).found());
    }

    #[test]
    fn a_presentative_opener_is_part_of_the_answer() {
        let text = "Собраны все материалы. Ниже — полный связный обзор.";
        assert!(!leading_narration_span(text, 400, true).found());
    }

    #[test]
    fn an_english_opener_measures_the_same_way() {
        let text = "Now I have a good collection of sources. Let me compile the article. First, ...";
        let span = leading_narration_span(text, 400, true);
        assert!(span.found());
        assert!(head(text, span.length).ends_with("article."));
    }

    #[test]
    fn a_streaming_open_sentence_is_left_unsettled() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый";
        let span = leading_narration_span(text, 400, false);
        assert!(!span.settled);
        assert!(!span.found());
    }

    #[test]
    fn a_paragraph_break_settles_the_scan() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор.\n\nПервое.";
        let span = leading_narration_span(text, 400, false);
        assert!(span.settled);
        assert!(span.found());
    }

    #[test]
    fn the_ceiling_settles_the_scan() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор. Дальше очень много текста.";
        let span = leading_narration_span(text, 58, false);
        assert!(span.settled);
    }

    #[test]
    fn the_length_counts_characters_not_bytes() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор.";
        let span = leading_narration_span(text, 400, true);
        assert_eq!(span.length, 58);
        assert_eq!(span.length, text.chars().count());
        assert!(text.len() > span.length, "the byte length is larger");
    }

    #[test]
    fn a_bare_deliverable_after_the_state_claim_is_still_the_announcement() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор. Ответ.";
        let span = leading_narration_span(text, 400, true);
        assert_eq!(span.length, 65);
    }

    #[test]
    fn sentences_split_on_intra_line_whitespace_only() {
        assert_eq!(sentences("One. Two.\nThree."), vec!["One.", "Two.\nThree."]);
        assert_eq!(sentences("One.  Two."), vec!["One.", "Two."]);
        assert_eq!(sentences("no stops here"), vec!["no stops here"]);
    }
}
