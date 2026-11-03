// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The window's hot functions at 1 000 and 3 000 messages, timed on the
//! crate. The histories are those of `tests/window/bench_reference.py`,
//! which times the pinned package; both print one JSON line per
//! measurement. Ignored by default:
//!
//! ```sh
//! cargo test --release -p protocore --test window_bench -- --ignored --nocapture
//! ```

use std::collections::HashSet;
use std::time::Instant;

use protocore::contracts::llm::CacheControlType;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, ToolResultBlock, ToolUseBlock,
};
use protocore::ports::engine_view::HistorySnapshot;
use protocore::runtime::prompt_caching::apply_system_and_3;
use protocore::runtime::stale_result_trim::trim_stale_results;
use protocore::runtime::tool_result_split::project_result_content;
use protocore::runtime::untrusted_output::{Render, bundled_render};

const RESULT_CHARS: usize = 6000;
const RUNS: usize = 30;

/// One timed case: its name and the work.
type Case<'a> = (&'static str, Box<dyn FnMut() + 'a>);

fn history(n: usize) -> HistorySnapshot {
    let mut out = HistorySnapshot::new();
    out.push(Message::text_message(MessageRole::System, "system prompt"));
    out.push(Message::text_message(MessageRole::User, "task"));
    let mut i = 0;
    while out.len() < n {
        out.push(Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: format!("c{i}"),
                name: "Read".into(),
                arguments_json: format!("{{\"path\": \"f{i}\"}}"),
            })],
        ));
        if out.len() < n {
            let body = format!("Source: file {i}\n")
                + &format!("{}\n", "x".repeat(79)).repeat(RESULT_CHARS / 80);
            out.push(Message::new(
                MessageRole::Tool,
                vec![ContentBlock::ToolResult(ToolResultBlock::new(
                    format!("c{i}"),
                    body,
                ))],
            ));
        }
        i += 1;
    }
    out
}

fn measure(mut f: impl FnMut()) -> (f64, f64) {
    let mut times: Vec<f64> = (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    times.sort_by(f64::total_cmp);
    (times[0], times[RUNS / 2])
}

#[test]
#[ignore = "a timing run, not a check: run it with --ignored --release"]
fn window_hot_functions() {
    let rc = LoopConstants {
        tool_result_stale_trim_enabled: true,
        ..LoopConstants::default()
    };
    let render: Render<'_> = &bundled_render;
    let roles = ToolRoleMap::default();
    let none = HashSet::new();
    for n in [1000usize, 3000] {
        let h = history(n);
        let (view, sticky) =
            trim_stale_results(&h, &rc, render, &none, HashSet::new(), &roles).unwrap();
        let mut cases: Vec<Case<'_>> = vec![
            (
                "apply_system_and_3",
                Box::new(|| {
                    std::hint::black_box(apply_system_and_3(&h, CacheControlType::FiveMinutes));
                }),
            ),
            (
                "trim_stale_results.first",
                Box::new(|| {
                    std::hint::black_box(
                        trim_stale_results(&h, &rc, render, &none, HashSet::new(), &roles).unwrap(),
                    );
                }),
            ),
            (
                "trim_stale_results.sticky",
                Box::new(|| {
                    std::hint::black_box(
                        trim_stale_results(&h, &rc, render, &none, sticky.clone(), &roles).unwrap(),
                    );
                }),
            ),
            (
                "project_result_content.all",
                Box::new(|| {
                    for message in &view {
                        for block in &message.content_blocks {
                            if let ContentBlock::ToolResult(result) = block {
                                std::hint::black_box(project_result_content(
                                    &result.content,
                                    &rc,
                                    None,
                                ));
                            }
                        }
                    }
                }),
            ),
        ];
        for (name, f) in cases.iter_mut() {
            let (best, median) = measure(f);
            println!(
                "{{\"impl\": \"crate\", \"fn\": \"{name}\", \"messages\": {n}, \"trimmed\": {}, \"best_us\": {best:.1}, \"median_us\": {median:.1}, \"runs\": {RUNS}}}",
                sticky.len()
            );
        }
    }
}

#[test]
#[ignore = "a timing run, not a check: run it with --ignored --release"]
fn window_pointer_render_cost() {
    let mut context = serde_json::Map::new();
    context.insert("kept_chars".into(), 2000.into());
    context.insert("dropped_chars".into(), 4000.into());
    context.insert("fresh_count".into(), 6.into());
    let (best, median) = measure(|| {
        for _ in 0..1000 {
            std::hint::black_box(bundled_render("result_stale_trim", &context).unwrap());
        }
    });
    println!(
        "{{\"impl\": \"crate\", \"fn\": \"render result_stale_trim x1000\", \"best_us\": {best:.1}, \"median_us\": {median:.1}, \"runs\": {RUNS}}}"
    );
}
