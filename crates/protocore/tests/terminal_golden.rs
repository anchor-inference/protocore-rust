// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pure functions of the terminal area against the reference's answers.
//!
//! `export/gate/golden/terminal.jsonl` is recorded on the pinned package by
//! `export/gate/golden_cases/terminal.py`. Every case is replayed here on the
//! crate and every answer compared.

use std::collections::BTreeSet;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::runtime::answer_narration::leading_narration_span;
use protocore::runtime::longfile_convergence::{FormatValue, finalize_floor, format_map};
use protocore::runtime::pending_reads::{declared_paths, normalise, same_file};
use protocore::runtime::soft_stop::{notification_text, outcome_of, restricted_policy};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/terminal.jsonl"
));

fn strings(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .expect("a list")
        .iter()
        .map(|v| v.as_str().expect("a string").to_string())
        .collect()
}

fn answer(function: &str, input: &Value) -> Value {
    match function {
        "narration" => {
            let span = leading_narration_span(
                input["text"].as_str().unwrap(),
                input["scan_chars"].as_i64().unwrap(),
                input["complete"].as_bool().unwrap(),
            );
            json!({"length": span.length, "settled": span.settled})
        }
        "normalise" => json!(normalise(input["path"].as_str().unwrap())),
        "same_file" => json!(same_file(
            input["declared"].as_str().unwrap(),
            input["read"].as_str().unwrap()
        )),
        "declared_paths" => {
            let metadata = input["metadata"].as_object();
            json!(declared_paths(metadata))
        }
        "format_map" => {
            let fields = &input["fields"];
            let text = |key: &str| fields[key].as_str().unwrap().to_string();
            let int = |key: &str| fields[key].as_i64().unwrap();
            let (path, tail) = (text("path"), text("tail"));
            let given = [
                ("path", FormatValue::Str(&path)),
                ("file_bytes", FormatValue::Int(int("file_bytes"))),
                ("file_lines", FormatValue::Int(int("file_lines"))),
                (
                    "expected_floor_bytes",
                    FormatValue::Int(int("expected_floor_bytes")),
                ),
                ("tail", FormatValue::Str(&tail)),
            ];
            match format_map(input["template"].as_str().unwrap(), &given) {
                Ok(text) => json!(text),
                Err(error) => json!({"error": error.0}),
            }
        }
        "finalize_floor" => {
            let rc = LoopConstants {
                longfile_expected_floor_bytes: input["longfile_expected_floor_bytes"]
                    .as_i64()
                    .unwrap(),
                longfile_min_finalize_fraction: input["longfile_min_finalize_fraction"]
                    .as_f64()
                    .unwrap(),
                ..LoopConstants::default()
            };
            json!(finalize_floor(&rc))
        }
        "notification_text" => json!(notification_text(
            &LoopConstants::default(),
            input["cause"].as_str().unwrap()
        )),
        "outcome_of" => json!(outcome_of(input["cause"].as_str().unwrap()).as_str()),
        "restricted_policy" => {
            let policy = &input["policy"];
            let policy = ToolVisibilityPolicy {
                visible: strings(&policy["visible"]),
                blocked: strings(&policy["blocked"]),
                run_disabled: Default::default(),
                pinned: strings(&policy["pinned"]),
                forced_pinned: strings(&policy["forced_pinned"]),
            };
            let narrowed = restricted_policy(&policy, &strings(&input["allowed"]));
            json!({
                "visible": narrowed.visible,
                "blocked": narrowed.blocked,
                "run_disabled": narrowed.run_disabled.keys().collect::<Vec<_>>(),
                "pinned": narrowed.pinned,
                "forced_pinned": narrowed.forced_pinned,
            })
        }
        other => panic!("unknown golden function {other}"),
    }
}

#[test]
fn every_golden_case_answers_as_the_reference() {
    let mut failures = Vec::new();
    let mut count = 0;
    for line in GOLDEN.lines().filter(|l| !l.trim().is_empty()) {
        let item: Value = serde_json::from_str(line).expect("a golden line");
        count += 1;
        let got = answer(item["fn"].as_str().unwrap(), &item["input"]);
        if got != item["output"] {
            failures.push(format!(
                "{}: expected {} got {}",
                item["case"], item["output"], got
            ));
        }
    }
    assert!(count > 500, "the golden file has {count} cases");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
