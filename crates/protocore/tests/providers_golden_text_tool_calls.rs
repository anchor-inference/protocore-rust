// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The text tool-call guard and the DSML grammar against the reference's
//! answers.
//!
//! `export/gate/golden/text_tool_calls.jsonl` is recorded on the pinned
//! module by `export/gate/golden_cases/text_tool_calls.py`: chunked streams
//! fed to a guard (what each `feed` released, `holding` after it, and
//! `finish()`), held texts parsed by the grammar, and values asked whether
//! they look like JSON. This test replays every case on the crate.

use protocore::providers::text_tool_calls::{
    DsmlGrammar, ParsedText, canonical, dsml_guard, looks_like_json,
};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/text_tool_calls.jsonl"
));

fn parsed(parsed: Option<&ParsedText>) -> Value {
    match parsed {
        None => Value::Null,
        Some(parsed) => json!({
            "prose": parsed.prose,
            "calls": parsed
                .calls
                .iter()
                .map(|call| json!([call.name, call.arguments_json()]))
                .collect::<Vec<_>>(),
        }),
    }
}

fn replay(case: &Value) -> Value {
    match case["kind"].as_str().expect("a kind") {
        "guard" => {
            let mut guard = dsml_guard(case["hold_limit"].as_i64().expect("a limit"))
                .expect("a positive limit");
            let mut observed = Vec::new();
            for chunk in case["chunks"].as_array().expect("chunks") {
                let shown = guard
                    .feed(chunk.as_str().expect("a chunk"))
                    .expect("the DSML grammar does not fail");
                observed.push(json!([shown, guard.holding()]));
            }
            let finished = guard.finish().expect("the DSML grammar does not fail");
            observed.push(parsed(Some(&finished)));
            Value::Array(observed)
        }
        "parse" => {
            let held = case["held"].as_str().expect("held text");
            let result = DsmlGrammar::parse_held(held).expect("no parameter nests too deep");
            json!([
                parsed(result.as_ref()),
                DsmlGrammar::is_block(held),
                canonical(held)
            ])
        }
        "json" => json!(looks_like_json(case["value"].as_str().expect("a value"))),
        other => panic!("unknown case kind {other}"),
    }
}

#[test]
fn every_case_answers_as_the_reference() {
    let mut cases = 0;
    let mut failures = Vec::new();
    for line in GOLDEN.lines().filter(|l| !l.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).expect("a JSON case");
        cases += 1;
        let observed = replay(&case);
        if observed != case["observed"] {
            failures.push(format!(
                "{}: expected {}\n  got {}",
                case["case"], case["observed"], observed
            ));
        }
    }
    assert!(cases > 400, "the golden file holds {cases} cases");
    assert!(
        failures.is_empty(),
        "{} of {cases} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
