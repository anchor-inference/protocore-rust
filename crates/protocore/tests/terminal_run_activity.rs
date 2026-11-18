// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The predicates of a run's end read from the activity kept with the
//! history answer what a pass over the whole history answers, on any
//! history: results before their calls, ids called twice, calls that never
//! come, seeded turns, results named by their own metadata, partial
//! attempts, refusals of an answer, soft-stop notices - and after anything
//! done to the list: appended to, rebuilt, cut, a message replaced or
//! removed, a prefix compacted away.

use std::sync::Arc;

use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    SESSION_HISTORY_SEED_METADATA_KEY, SYNTHETIC_RECOVERY_METADATA_KEY,
    SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY, SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    SYNTHETIC_RECOVERY_SOFT_STOP, TERMINAL_TOOL_METADATA_KEY, TextBlock, ThinkingBlock,
    ToolResultBlock, ToolUseBlock,
};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query::terminal::{
    history_has_terminal_tool_result, history_has_terminal_tool_result_by_pass, prose_after_work,
    prose_after_work_by_pass, run_did_non_terminal_work, run_did_non_terminal_work_by_pass,
};
use protocore::runtime::soft_stop::{has_notice, has_notice_by_pass, without_notices};
use serde_json::{Value, json};

/// The entries of `integration_history_run_boundary.rs`'s registry that a
/// test of this file pins: each is a function that reaches the session
/// transcript and answers about one run, and the registry names the test
/// back. The two sides must agree.
#[allow(
    dead_code,
    reason = "read as text by integration_history_run_boundary.rs"
)]
const PINNED_ENTRIES: &[(&str, &[&str])] = &[(
    "the_kept_activity_answers_what_a_pass_over_the_history_answers",
    &[
        "runtime/query/mod.rs::has_terminal_tool_result",
        "runtime/query/mod.rs::pointer_evidence",
        "runtime/query/mod.rs::run_ceilings",
        "runtime/query/terminal.rs::finalize_prose_gate_applies",
        "runtime/query/terminal.rs::forced_terminal_working_again",
        "runtime/query/terminal.rs::has_visible_assistant_prose_after_work",
        "runtime/query/terminal.rs::history_has_terminal_tool_result",
        "runtime/query/terminal.rs::plain_stop_answer_floor_applies",
        "runtime/query/terminal.rs::pointer_answer_evidence",
        "runtime/query/terminal.rs::prose_after_work",
        "runtime/query/terminal.rs::release_pointer_answer_repair",
        "runtime/query/terminal.rs::run_did_non_terminal_work",
        "runtime/query/terminal.rs::suppress_terminal_only_meta_text",
        "runtime/query/terminal.rs::terminal_answer_delivered",
        "runtime/query/terminal.rs::terminal_call_gate",
        "runtime/query/terminal.rs::terminal_only_blocks",
        "runtime/query/terminal.rs::terminal_tool_nudge_required",
        "runtime/query/terminal.rs::visible_answer_after_work",
    ],
)];

/// A small generator of the same numbers on every run.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n.max(1)).unwrap()).unwrap()
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }
}

const TOOLS: [&str; 6] = [
    "Finalize",
    "tool:Finalize",
    "Read",
    "tool:Read",
    "Write",
    "Other",
];
/// Few ids, so that results come before their calls, ids repeat and some
/// are never called.
const IDS: [&str; 9] = ["c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8"];
const TEXTS: [&str; 7] = [
    "",
    "   ",
    "ok",
    "  padded answer  ",
    "a longer answer with some words in it",
    "\u{2003}wide space around\u{2003}",
    "the final answer, long enough for any floor the tests ask about, more or less",
];

fn block(numbers: &mut Numbers) -> ContentBlock {
    match numbers.below(8) {
        0 | 1 => ContentBlock::Text(TextBlock::new(numbers.pick(&TEXTS))),
        2 => ContentBlock::Thinking(ThinkingBlock {
            text: "thinking".into(),
        }),
        3 | 4 => ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: numbers.pick(&IDS).into(),
            name: numbers.pick(&TOOLS).into(),
            arguments_json: "{}".into(),
        }),
        _ => {
            let mut result = ToolResultBlock::new(numbers.pick(&IDS), "result");
            result.is_error = numbers.one_in(4);
            if numbers.one_in(3) {
                result.metadata.insert(
                    TERMINAL_TOOL_METADATA_KEY.into(),
                    Value::Bool(numbers.one_in(4).eq(&false)),
                );
            }
            if numbers.one_in(12) {
                // A mark that is not the boolean `true` is no mark.
                result
                    .metadata
                    .insert(TERMINAL_TOOL_METADATA_KEY.into(), json!("true"));
            }
            match numbers.below(8) {
                0 => {
                    result
                        .metadata
                        .insert("tool_name".into(), json!(numbers.pick(&TOOLS)));
                }
                // A name that is not a string names nothing.
                1 => {
                    result.metadata.insert("tool_name".into(), json!(7));
                }
                _ => {}
            }
            ContentBlock::ToolResult(result)
        }
    }
}

fn message(numbers: &mut Numbers) -> Arc<Message> {
    let role = match numbers.below(4) {
        0 => MessageRole::User,
        1 => MessageRole::Tool,
        _ => MessageRole::Assistant,
    };
    let blocks = (0..numbers.below(4)).map(|_| block(numbers)).collect();
    let mut message = Message::new(role, blocks);
    if numbers.one_in(5) {
        message.metadata.insert(
            SESSION_HISTORY_SEED_METADATA_KEY.into(),
            Value::Bool(numbers.one_in(6).eq(&false)),
        );
    }
    if numbers.one_in(8) {
        message.metadata.insert(
            PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY.into(),
            Value::Bool(true),
        );
    }
    if numbers.one_in(6) {
        let kind = [
            SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
            SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
            SYNTHETIC_RECOVERY_SOFT_STOP,
            "something_else",
        ][numbers.below(4)];
        message
            .metadata
            .insert(SYNTHETIC_RECOVERY_METADATA_KEY.into(), json!(kind));
    }
    Arc::new(message)
}

fn shared(history: &HistorySnapshot) -> Vec<Arc<Message>> {
    (0..history.len())
        .map(|i| history.get_shared(i).unwrap().clone())
        .collect()
}

/// Versions of lists made the ways the engine makes them.
fn versions(seed: u64, steps: usize) -> Vec<HistorySnapshot> {
    let mut numbers = Numbers(seed);
    let mut pool: Vec<HistorySnapshot> = vec![HistorySnapshot::new()];
    for _ in 0..steps {
        let from = pool[numbers.below(pool.len())].clone();
        let messages = shared(&from);
        let made: HistorySnapshot = match numbers.below(10) {
            0..=5 => {
                let mut next = from;
                let run = if numbers.one_in(5) {
                    30 + numbers.below(70)
                } else {
                    1 + numbers.below(3)
                };
                for _ in 0..run {
                    next.push(message(&mut numbers));
                }
                next
            }
            6 => messages.into_iter().collect(),
            7 => {
                let keep = numbers.below(messages.len() + 1);
                messages.into_iter().take(keep).collect()
            }
            8 => {
                let at = numbers.below(messages.len().max(1));
                let replaced = message(&mut numbers);
                messages
                    .into_iter()
                    .enumerate()
                    .map(|(i, m)| if i == at { replaced.clone() } else { m })
                    .collect()
            }
            _ => {
                let keep_from = numbers.below(messages.len() + 1);
                std::iter::once(message(&mut numbers))
                    .chain(messages.into_iter().skip(keep_from))
                    .collect()
            }
        };
        pool.push(made);
    }
    pool
}

fn check(history: &HistorySnapshot, what: &str) {
    for tool in ["Finalize", "Read", "", "Absent"] {
        assert_eq!(
            run_did_non_terminal_work(history, tool),
            run_did_non_terminal_work_by_pass(history, tool),
            "run_did_non_terminal_work({tool:?}) of {what}"
        );
        for floor in [-3, 0, 1, 2, 3, 15, 16, 17, 40, 77, 78, 1000] {
            assert_eq!(
                prose_after_work(history, tool, floor),
                prose_after_work_by_pass(history, tool, floor),
                "prose_after_work({tool:?}, {floor}) of {what}"
            );
        }
    }
    for expected in [
        None,
        Some("Finalize"),
        Some("tool:Finalize"),
        Some("Read"),
        Some("Absent"),
    ] {
        assert_eq!(
            history_has_terminal_tool_result(history, expected),
            history_has_terminal_tool_result_by_pass(history, expected),
            "history_has_terminal_tool_result({expected:?}) of {what}"
        );
    }
    assert_eq!(
        has_notice(history),
        has_notice_by_pass(history),
        "has_notice of {what}"
    );
    // `leave`: the list without its notices, the same messages in order.
    let (kept, removed) = without_notices(history);
    let notice = |m: &Arc<Message>| {
        m.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
            == Some(&json!(SYNTHETIC_RECOVERY_SOFT_STOP))
    };
    let wanted: Vec<Arc<Message>> = shared(history).into_iter().filter(|m| !notice(m)).collect();
    assert_eq!(
        removed,
        history.len() - wanted.len(),
        "notices removed from {what}"
    );
    let got = shared(&kept);
    assert_eq!(got.len(), wanted.len());
    assert!(
        got.iter().zip(&wanted).all(|(a, b)| Arc::ptr_eq(a, b)),
        "the kept messages of {what}"
    );
}

/// The two parts run one after the other: the second counts the messages
/// every kept fact of the process takes.
#[test]
fn the_kept_activity_answers_what_a_pass_over_the_history_answers() {
    on_any_version_of_any_list();
    across_the_appends_of_one_run();
}

fn on_any_version_of_any_list() {
    for seed in 1..=40u64 {
        let pool = versions(seed.wrapping_mul(0x9E37_79B9), 60);
        let mut numbers = Numbers(seed ^ 0xD1B5_4A32_D192_ED03);
        // In the order they were made (each append extends the fact kept
        // for the list), then in any order: an older version after a newer
        // one, a diverged sibling, a rebuilt copy.
        let order: Vec<usize> = (0..pool.len())
            .chain((0..2 * pool.len()).map(|_| numbers.below(pool.len())))
            .collect();
        for at in order {
            check(&pool[at], &format!("seed {seed}, version {at}"));
        }
    }
}

fn across_the_appends_of_one_run() {
    // One long run, asked after every message, as a turn's rounds ask.
    let mut numbers = Numbers(0xC0FF_EE00_1234_5678);
    let mut history = HistorySnapshot::new();
    for round in 0..1500 {
        history = history.clone().pushed(message(&mut numbers));
        if round % 7 == 0 || round > 1450 {
            check(&history, &format!("round {round}"));
        }
    }
    let before = protocore::ports::history::fact_messages_taken();
    let read = history.clone();
    history = read.pushed(message(&mut numbers));
    assert_eq!(
        run_did_non_terminal_work(&history, "Finalize"),
        run_did_non_terminal_work_by_pass(&history, "Finalize")
    );
    assert_eq!(
        prose_after_work(&history, "Finalize", 16),
        prose_after_work_by_pass(&history, "Finalize", 16)
    );
    assert_eq!(
        history_has_terminal_tool_result(&history, Some("Finalize")),
        history_has_terminal_tool_result_by_pass(&history, Some("Finalize"))
    );
    assert_eq!(has_notice(&history), has_notice_by_pass(&history));
    // The activity took the one message, and so did the notices: two facts.
    let taken = protocore::ports::history::fact_messages_taken() - before;
    assert_eq!(taken, 2, "an append is one message for each kept fact");
}
