// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What `pyre` costs and what it answers on long texts and large patterns.
//!
//! A pattern with `\b`, `\B` or `$` runs in `fancy-regex`'s backtracking
//! machine, whose step budget is one per search: the crate's default (10^6)
//! gave up on a text of 600 000 characters, and a give-up read as no match,
//! where Python's `re` finds it. The budget now grows with the text
//! (`STEPS_PER_BYTE`, from `BACKTRACK_LIMIT`), and a search the engine still
//! gives up on is a `MatchError` - for the
//! keep-reads pattern of the compaction, a record kept and said - never a
//! made-up "no match". The translation reads a `{` as `re`'s parser does (digits
//! and one comma), so a pattern of unclosed braces translates in linear
//! time, and a translation that spells out past `MAX_TRANSLATED_BYTES` is
//! refused before the engine compiles it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{ContentBlock, Message, MessageRole, ToolUseBlock};
use protocore::runtime::context::compaction::kept_read_ids;
use protocore::runtime::context::ledger::SIGNATURE_PATTERN;
use protocore::runtime::text_analysis::pyre;

/// Longer than the 10^6 steps the engine's default budget gave up after.
fn long_text(tail: &str) -> String {
    let mut text = "x ".repeat(700_000);
    text.push_str(tail);
    text
}

#[test]
fn a_word_boundary_search_reads_a_long_text_to_its_end() {
    let re = pyre::compile(r"\bREADME\b", false).expect("compiles");
    let text = long_text("README");
    assert_eq!(re.try_is_match(&text), Ok(true));
    assert!(re.is_match(&text));
    let hit = re.find(&text).expect("found");
    assert_eq!(hit.start(), text.len() - "README".len());
    let dollar = pyre::compile(r"README$", false).expect("compiles");
    assert!(dollar.is_match(&text));
}

#[test]
fn the_signature_pattern_finds_every_number_of_a_long_line() {
    let re = pyre::compile(SIGNATURE_PATTERN, false).expect("compiles");
    let mut text = "word ".repeat(300_000);
    text.push_str("deadbeef 42");
    let found: Vec<&str> = re.find_iter(&text).iter().map(|m| m.as_str()).collect();
    assert_eq!(found, ["deadbeef", "42"]);
}

#[test]
fn the_keep_reads_pattern_keeps_a_call_at_the_end_of_a_long_write() {
    let rc = LoopConstants::default();
    let arguments = format!(
        "{{\"path\": \"notes.txt\", \"content\": \"{}\", \"also\": \"see AGENTS.md\"}}",
        "x ".repeat(700_000)
    );
    let history = vec![Arc::new(Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: "c1".into(),
            name: "Write".into(),
            arguments_json: arguments,
        })],
    ))];
    let kept = kept_read_ids(&history, &rc).expect("read");
    assert!(kept.contains("c1"), "{kept:?}");
}

/// A pattern whose search takes exponential time in a backtracking engine
/// (Python's `re` included): the look-ahead puts it in the machine.
const EXPONENTIAL: &str = r"((?=a)a|(?=a)aa)*c";

#[test]
fn a_search_the_engine_gives_up_on_is_an_error_not_an_answer() {
    let re = pyre::compile(EXPONENTIAL, false).expect("compiles");
    let text = "a".repeat(64);
    let error = re.try_is_match(&text).expect_err("gives up");
    let said = error.to_string();
    assert!(said.contains("gave up on a text of 64 bytes"), "{said}");
    assert!(said.contains("no answer is made up"), "{said}");
    assert!(re.try_find(&text).is_err());
    assert!(re.try_find_iter(&text).is_err());
    assert!(re.try_replace_all(&text, "-").is_err());
}

#[test]
fn the_keep_reads_search_an_engine_gives_up_on_keeps_that_record() {
    let rc = LoopConstants {
        compaction_mask_keep_reads_pattern: EXPONENTIAL.to_string(),
        ..LoopConstants::default()
    };
    let history = vec![Arc::new(Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: "c1".into(),
            name: "Write".into(),
            arguments_json: "a".repeat(64),
        })],
    ))];
    // No answer about the record: its call is kept (said with a WARNING),
    // and the tier is not failed for it.
    let kept = kept_read_ids(&history, &rc).expect("a give-up is no error of the tier");
    assert!(kept.contains("c1"), "{kept:?}");
}

#[test]
fn unclosed_braces_translate_in_linear_time() {
    let pattern = "{".repeat(200_000) + "a";
    let started = Instant::now();
    let re = pyre::compile(&pattern, false).expect("compiles");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        pyre::translate(&pattern, pyre::Flags::NONE).expect("translates"),
        r"\{".repeat(200_000) + "a"
    );
    assert!(!re.is_match("x"));
    // `re`'s own reading of what follows a brace.
    for (source, text, expected) in [
        ("a{2}", "aa", true),
        ("a{,2}x", "x", true),
        ("a{2,}", "aa", true),
        ("a{2,3}", "a", false),
        ("a{x}", "a{x}", true),
        ("a{1,2,3}", "a{1,2,3}", true),
        ("a{}", "a{}", true),
        ("a{ 2}", "a{ 2}", true),
    ] {
        let re = pyre::compile(source, false).expect(source);
        assert_eq!(re.is_match(text), expected, "{source} on {text}");
    }
}

#[test]
fn a_pattern_that_spells_out_past_the_limit_is_refused_before_it_compiles() {
    let pattern = r"\w".repeat(100_000);
    let started = Instant::now();
    let error = pyre::compile(&pattern, false).expect_err("too large");
    assert!(!error.refused_by_re(), "{error}");
    assert!(
        error.to_string().contains("spells out to more than"),
        "{error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(pyre::MAX_TRANSLATED_BYTES, 16 << 20);
}
