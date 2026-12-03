// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the model is told when the wind-down refuses its call: the bound that
//! ended the run, each text a run constant, a blank text the default.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::rig;
use protocore::contracts::runtime_constants::{LoopConstants, override_text};
use protocore::runtime::query::terminal::terminal_only_error_message;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::soft_stop::{
    self, CAUSE_DEADLINE, CAUSE_MAX_TURNS, CAUSE_MODEL_NO_PROGRESS, CAUSE_OUTPUT_TOKEN_BUDGET,
    CAUSE_PROVIDER_ERROR, CAUSE_TOOL_CALL_BUDGET, CAUSES,
};

fn wound_down(rc: LoopConstants, terminal: Option<&str>, cause: &str) -> QueryEngine {
    let rig = rig();
    let mut config = (*rig.engine.config()).clone();
    config.rc = Arc::new(rc);
    config.expected_terminal_tool = terminal.map(str::to_owned);
    rig.engine.set_config(config);
    soft_stop::enter(&rig.engine, cause, "", None).unwrap();
    rig.engine
}

#[test]
fn the_refusal_names_the_bound_that_ended_the_run() {
    for (cause, expected) in [
        (CAUSE_TOOL_CALL_BUDGET, "tool-call budget spent"),
        (CAUSE_MAX_TURNS, "turn limit reached"),
        (CAUSE_OUTPUT_TOKEN_BUDGET, "output-token budget spent"),
        (CAUSE_DEADLINE, "wall-clock deadline reached"),
        (CAUSE_PROVIDER_ERROR, "the model provider stopped answering"),
        (CAUSE_MODEL_NO_PROGRESS, "the run stopped making progress"),
    ] {
        let engine = wound_down(LoopConstants::default(), Some("final_answer"), cause);
        assert_eq!(
            terminal_only_error_message(&engine, "PageReader"),
            format!(
                "tool 'PageReader' execution blocked: [terminal-only mode: {expected} — call \
                 final_answer now with your best-evidence answer]"
            ),
            "{cause}"
        );
    }
}

#[test]
fn only_a_deadline_is_called_a_deadline() {
    for cause in CAUSES.into_iter().filter(|c| *c != CAUSE_DEADLINE) {
        let engine = wound_down(LoopConstants::default(), Some("final_answer"), cause);
        assert!(
            !terminal_only_error_message(&engine, "Read").contains("deadline"),
            "{cause}"
        );
    }
}

#[test]
fn every_cause_has_its_own_refusal_wording() {
    let reasons = soft_stop::cause_refusal_reasons();
    let mut names: Vec<&str> = reasons.iter().map(|(name, _)| *name).collect();
    let mut causes = CAUSES.to_vec();
    names.sort_unstable();
    causes.sort_unstable();
    assert_eq!(names, causes);
    let mut distinct: Vec<&String> = reasons.iter().map(|(_, reason)| reason).collect();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), CAUSES.len());
    assert!(soft_stop::refusal_reason_unknown().starts_with("the run is winding down"));
}

#[test]
fn a_run_can_reword_one_cause_without_touching_the_others() {
    let reworded = || LoopConstants {
        soft_stop_refusal_reason_max_turns: "out of rounds".into(),
        ..LoopConstants::default()
    };
    let engine = wound_down(reworded(), Some("final_answer"), CAUSE_MAX_TURNS);
    assert!(
        terminal_only_error_message(&engine, "Read")
            .contains("[terminal-only mode: out of rounds — call final_answer")
    );
    let other = wound_down(reworded(), Some("final_answer"), CAUSE_DEADLINE);
    assert!(terminal_only_error_message(&other, "Read").contains("wall-clock deadline reached"));
}

#[test]
fn a_run_can_reword_the_whole_refusal() {
    let rc = LoopConstants {
        soft_stop_refusal_text: "no {tool}: {reason}; use {terminal_tool}".into(),
        ..LoopConstants::default()
    };
    let engine = wound_down(rc, Some("final_answer"), CAUSE_MAX_TURNS);
    assert_eq!(
        terminal_only_error_message(&engine, "Read"),
        "no Read: turn limit reached; use final_answer"
    );
}

#[test]
fn a_run_with_no_terminal_tool_is_told_to_answer_now() {
    for terminal in [None, Some("")] {
        let engine = wound_down(LoopConstants::default(), terminal, CAUSE_TOOL_CALL_BUDGET);
        assert_eq!(
            terminal_only_error_message(&engine, "Read"),
            "tool 'Read' execution blocked: [the run is finishing (tool-call budget spent) and no \
             tools remain — answer now, in plain text, with what you have already gathered]"
        );
    }
}

#[test]
fn a_blank_text_is_the_default_not_silence() {
    for blank in ["", "  \n\t "] {
        let rc = LoopConstants {
            soft_stop_refusal_text: blank.into(),
            ..LoopConstants::default()
        };
        let default = LoopConstants::default().soft_stop_refusal_text;
        assert_eq!(override_text(&rc, "soft_stop_refusal_text"), default);
        assert!(!default.trim().is_empty());
    }
}

#[test]
fn a_cleared_cause_reason_is_that_causes_own_default() {
    let rc = LoopConstants {
        soft_stop_refusal_reason_deadline: String::new(),
        soft_stop_refusal_reason: "winding down by order".into(),
        ..LoopConstants::default()
    };
    let engine = wound_down(rc, Some("final_answer"), CAUSE_DEADLINE);
    assert_eq!(
        soft_stop::refusal_reason(&engine),
        "wall-clock deadline reached"
    );
    let blank = LoopConstants {
        soft_stop_refusal_reason_max_turns: "   ".into(),
        ..LoopConstants::default()
    };
    let engine = wound_down(blank, Some("final_answer"), CAUSE_MAX_TURNS);
    assert_eq!(soft_stop::refusal_reason(&engine), "turn limit reached");
}

#[test]
fn override_text_reads_the_one_field_and_tells_a_text_from_a_name_without_one() {
    use protocore::contracts::runtime_constants::text_or_default;
    let rc = LoopConstants {
        soft_stop_refusal_text: "mine".into(),
        ..LoopConstants::default()
    };
    assert_eq!(override_text(&rc, "soft_stop_refusal_text"), "mine");
    assert_eq!(override_text(&rc, "max_data_nesting_depth"), "");
    assert_eq!(override_text(&rc, "no_such_field"), "");
    assert_eq!(
        text_or_default(Some(" \n"), "soft_stop_refusal_text"),
        LoopConstants::default().soft_stop_refusal_text
    );
}

/// A refused call reads a handful of texts; each used to render every
/// constant to read one. The cost of a whole refusal is held under the cost
/// of rendering the document once, whatever the machine's load.
#[test]
fn a_refused_call_does_not_render_the_whole_document() {
    let engine = wound_down(
        LoopConstants::default(),
        Some("final_answer"),
        CAUSE_DEADLINE,
    );
    let rc = engine.rc();
    let started = std::time::Instant::now();
    for _ in 0..200 {
        std::hint::black_box(rc.to_document());
    }
    let document = started.elapsed() / 200;
    let started = std::time::Instant::now();
    for _ in 0..200 {
        std::hint::black_box(terminal_only_error_message(&engine, "Read"));
    }
    let refusal = started.elapsed() / 200;
    eprintln!("document {document:?}, refusal {refusal:?}");
    assert!(
        refusal < document,
        "a refusal took {refusal:?}, rendering the constants once takes {document:?}"
    );
}
