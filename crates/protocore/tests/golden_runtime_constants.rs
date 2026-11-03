// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `LoopConstants`, its budgets and the token estimate against the answers
//! of the pinned reference (`export/gate/golden/runtime_constants.jsonl`,
//! written by `export/gate/golden_cases/runtime_constants.py`): the defaults,
//! documents accepted and what they read as, documents refused with
//! Pydantic's errors (field, type, message), `long_run()`, the derived
//! budgets and the estimate.

use serde_json::{Map, Value};

use protocore::contracts::runtime_constants::{LoopConstants, long_run_loop_guard};
use protocore::runtime::context::budgets::derive_budgets;
use protocore::runtime::token_counting::{TokenRatios, estimate_tokens_with};

const GOLDEN: &str = include_str!("../../../export/gate/golden/runtime_constants.jsonl");

fn cases(kind: &str) -> Vec<Value> {
    let found: Vec<Value> = GOLDEN
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a golden line is JSON"))
        .filter(|case| case["case"] == kind)
        .collect();
    assert!(!found.is_empty(), "no golden case {kind}");
    found
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().expect("an object").clone()
}

/// Two documents equal field by field, a float written as an int on one
/// side (`1` against `1.0`) counting as the same number.
fn assert_same_document(native: &Map<String, Value>, reference: &Map<String, Value>, what: &str) {
    assert_eq!(native.len(), reference.len(), "{what}: field count");
    for ((name, mine), (theirs_name, theirs)) in native.iter().zip(reference) {
        assert_eq!(name, theirs_name, "{what}: field order");
        let same = match (mine.as_f64(), theirs.as_f64()) {
            (Some(a), Some(b)) => a == b,
            _ => mine == theirs,
        };
        assert!(
            same,
            "{what}: {name} is {mine}, the reference reads {theirs}"
        );
    }
}

#[test]
fn the_defaults_are_the_reference_s() {
    let case = &cases("defaults")[0];
    assert_same_document(
        &LoopConstants::default().to_document(),
        &object(&case["document"]),
        "defaults",
    );
    assert_eq!(LoopConstants::default().validate(), Ok(()));
}

#[test]
fn the_long_run_preset_and_its_overrides_are_the_reference_s() {
    assert_eq!(
        Value::Object(long_run_loop_guard()),
        cases("long_run_loop_guard")[0]["preset"]
    );
    for case in cases("long_run") {
        let value =
            LoopConstants::long_run(object(&case["overrides"])).expect("the preset is valid");
        assert_same_document(&value.to_document(), &object(&case["document"]), "long_run");
    }
}

#[test]
fn an_accepted_document_reads_as_the_reference_reads_it() {
    for case in cases("accepted") {
        let value = LoopConstants::from_document(object(&case["input"]))
            .unwrap_or_else(|error| panic!("{} refused: {error}", case["input"]));
        assert_same_document(
            &value.to_document(),
            &object(&case["document"]),
            &case["input"].to_string(),
        );
    }
}

#[test]
fn a_refused_document_reports_the_reference_s_errors() {
    for case in cases("refused") {
        let error = LoopConstants::from_document(object(&case["input"]))
            .expect_err(&format!("{} was accepted", case["input"]));
        let native: Vec<(String, String, String)> = error
            .0
            .iter()
            .map(|e| {
                let message = match e.kind {
                    "value_error" => format!("Value error, {}", e.message),
                    _ => e.message.clone(),
                };
                (
                    e.field.clone().unwrap_or_default(),
                    e.kind.to_string(),
                    message,
                )
            })
            .collect();
        let reference: Vec<(String, String, String)> = case["errors"]
            .as_array()
            .expect("errors")
            .iter()
            .map(|e| {
                let loc: Vec<&str> = e["loc"]
                    .as_array()
                    .expect("loc")
                    .iter()
                    .map(|p| p.as_str().expect("part"))
                    .collect();
                (
                    loc.join("."),
                    e["type"].as_str().expect("type").to_string(),
                    e["msg"].as_str().expect("msg").to_string(),
                )
            })
            .collect();
        assert_eq!(native, reference, "{}", case["input"]);
    }
}

#[test]
fn a_snapshot_is_validated_when_it_is_deserialised() {
    // An invalid snapshot never reaches the code that relies on its bounds:
    // a plateau over zero mutations would divide by zero there.
    let error = serde_json::from_str::<LoopConstants>(r#"{"longfile_plateau_min_mutations": 0}"#)
        .expect_err("a zero minimum is refused");
    assert!(
        error.to_string().contains("longfile_plateau_min_mutations"),
        "{error}"
    );
    // A partial document is a snapshot with the defaults elsewhere.
    let partial: LoopConstants =
        serde_json::from_str(r#"{"model_context_window": 100000}"#).expect("partial");
    assert_eq!(partial.model_context_window, 100_000);
    assert_eq!(
        partial.compaction_trigger_ratio,
        LoopConstants::default().compaction_trigger_ratio
    );
}

#[test]
fn an_update_is_written_unchecked_and_leaves_the_snapshot_alone() {
    let shared = LoopConstants::default().shared();
    let mut update = Map::new();
    update.insert("longfile_plateau_min_mutations".into(), Value::from(0));
    let copy = shared.with_update(update).expect("the type is right");
    assert_eq!(copy.longfile_plateau_min_mutations, 0);
    assert!(copy.validate().is_err());
    assert_eq!(shared.longfile_plateau_min_mutations, 2);
}

#[test]
fn the_budgets_are_the_reference_s() {
    for case in cases("budgets") {
        let rc = LoopConstants::from_document(object(&case["input"])).expect("valid");
        let budgets = derive_budgets(&rc);
        let mut native = object(&serde_json::to_value(&budgets).expect("budgets serialise"));
        native.insert(
            "fixed_overhead_tokens".into(),
            Value::from(budgets.fixed_overhead_tokens()),
        );
        assert_eq!(Value::Object(native), case["budgets"], "{}", case["input"]);
    }
}

#[test]
fn the_estimate_is_the_reference_s() {
    for case in cases("estimate") {
        let ratios: Vec<f64> = case["ratios"]
            .as_array()
            .expect("ratios")
            .iter()
            .map(|r| r.as_f64().expect("a ratio"))
            .collect();
        let ratios = TokenRatios {
            latin: ratios[0],
            cyrillic: ratios[1],
            cyrillic_json_escape: ratios[2],
            cjk: ratios[3],
            json_struct: ratios[4],
        };
        let text = case["text"].as_str().expect("text");
        assert_eq!(
            estimate_tokens_with(text, &ratios),
            Ok(case["tokens"].as_i64().expect("tokens")),
            "{text:?} under {ratios:?}"
        );
    }
}
