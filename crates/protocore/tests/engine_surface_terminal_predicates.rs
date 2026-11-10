// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The plain-stop answer floor's pieces over a history, as the reference
//! computes them (`runtime/query.py:7752`, `:9037-9340`).

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, TERMINAL_TOOL_METADATA_KEY, TextBlock, ToolResultBlock,
    ToolUseBlock,
};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query::terminal::{
    ProseGateLatches, history_has_terminal_tool_result, pointer_answer_evidence,
    pointer_answer_repair_budget_spent, run_did_non_terminal_work,
};
use protocore::runtime::query_engine::QueryEngineConfig;
use serde_json::{Value, json};

fn history(messages: Vec<Message>) -> HistorySnapshot {
    let mut out = HistorySnapshot::new();
    for m in messages {
        out.push(Arc::new(m));
    }
    out
}

fn text(role: MessageRole, body: &str) -> Message {
    Message::new(role, vec![ContentBlock::Text(TextBlock::new(body))])
}

fn call(id: &str, name: &str, args: Value) -> Message {
    Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.into(),
            name: name.into(),
            arguments_json: args.to_string(),
        })],
    )
}

fn result(id: &str, is_error: bool, terminal: bool) -> Message {
    let mut block = ToolResultBlock::new(id, "ok");
    block.is_error = is_error;
    if terminal {
        block
            .metadata
            .insert(TERMINAL_TOOL_METADATA_KEY.into(), Value::Bool(true));
    }
    Message::new(MessageRole::User, vec![ContentBlock::ToolResult(block)])
}

fn config(visible: bool) -> QueryEngineConfig {
    let rc = LoopConstants {
        workspace_visible_to_user: visible,
        finalize_prose_gate_pointer_max_answer_fraction: 0.2,
        finalize_prose_gate_pointer_min_written_chars: 1000,
        terminal_tool_nudge_file_write_tool_names: vec!["Write".into(), "AppendFile".into()],
        ..LoopConstants::default()
    };
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    config.rc = Arc::new(rc);
    config
}

fn article_run(answer: &str, landed: bool) -> HistorySnapshot {
    let body = "x".repeat(3000);
    history(vec![
        text(MessageRole::User, "write the article"),
        call(
            "w1",
            "Write",
            json!({"path": "workspace/Article.md", "content": body}),
        ),
        result("w1", !landed, false),
        call(
            "w2",
            "AppendFile",
            json!({"path": "./workspace/Article.md", "content": "y".repeat(2000)}),
        ),
        result("w2", false, false),
        text(MessageRole::Assistant, answer),
    ])
}

#[test]
fn an_answer_that_only_names_the_file_it_wrote_is_a_pointer() {
    let run = article_run("Готово: статья сохранена в `workspace/article.md`.", true);
    let evidence = pointer_answer_evidence(&run, &config(false)).expect("a pointer");
    // Per path as written: the append went to the same file under another
    // spelling of its path, which the reference keeps as its own entry.
    assert_eq!(evidence.0, "workspace/Article.md");
    assert_eq!(evidence.2, 3000);
}

#[test]
fn a_visible_workspace_a_failed_write_or_a_real_answer_is_no_pointer() {
    let notice = "Готово: статья сохранена в `workspace/article.md`.";
    assert_eq!(
        pointer_answer_evidence(&article_run(notice, true), &config(true)),
        None
    );
    // Only the append (2 000 characters, another path spelling) landed: it
    // names `article.md` too, by its basename, and is a pointer of its own.
    let failed = pointer_answer_evidence(&article_run(notice, false), &config(false));
    assert_eq!(failed.map(|e| e.2), Some(2000));
    let long = format!("workspace/article.md: {}", "z".repeat(900));
    assert_eq!(
        pointer_answer_evidence(&article_run(&long, true), &config(false)),
        None
    );
}

#[test]
fn work_and_the_terminal_result_are_read_from_this_run() {
    let run = article_run("done", true);
    assert!(run_did_non_terminal_work(&run, ""));
    assert!(!run_did_non_terminal_work(
        &history(vec![
            text(MessageRole::User, "hi"),
            text(MessageRole::Assistant, "hello")
        ]),
        ""
    ));
    let finished = history(vec![
        text(MessageRole::User, "go"),
        call("f1", "Finalize", json!({})),
        result("f1", false, true),
    ]);
    assert!(history_has_terminal_tool_result(&finished, None));
    assert!(history_has_terminal_tool_result(
        &finished,
        Some("Finalize")
    ));
    assert!(!history_has_terminal_tool_result(&finished, Some("Other")));
}

#[test]
fn the_pointer_budget_is_spent_at_its_bound() {
    let rc = config(false).rc;
    let bound = rc.finalize_prose_gate_pointer_max_repair_attempts;
    let at = |n| ProseGateLatches {
        used: false,
        pointer_attempts: n,
    };
    assert!(!pointer_answer_repair_budget_spent(&rc, at(bound - 1)));
    assert!(pointer_answer_repair_budget_spent(&rc, at(bound)));
}
