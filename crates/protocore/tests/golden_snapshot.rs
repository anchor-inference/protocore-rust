// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The snapshot chain against the reference's answers.
//!
//! `export/gate/golden/snapshot.jsonl` is recorded on the pinned package by
//! `export/gate/golden_cases/snapshot.py` from the payloads of
//! `export/gate/snapshots/corpus.jsonl` (the pin's own tests' snapshots),
//! their older shapes and hand-written edge cases. Every case is migrated by
//! the crate and compared by the SHA-256 of the compact JSON the reference
//! writes (every value and every key order), or by the refusal's message.

use protocore::contracts::snapshot::{
    SnapshotError, migrate_snapshot, python_compact_json, read_json_schema_version,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/snapshot.jsonl"
));
const CORPUS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/snapshots/corpus.jsonl"
));

/// Cases a `serde_json::Value` cannot state as the reference reads them: an
/// integer past `u64` parses as a float (the workspace has no
/// `arbitrary_precision`), so the crate refuses it as "not an integer"
/// where the reference refuses it as too new or too low. Both refuse; the
/// binding, which reads the Python `int`, gives the reference's message.
const JSON_INTEGER_RANGE_CASES: [&str; 2] = ["edge:version_huge", "edge:version_huge_negative"];

/// `apply_ops` of the generator: `set` replaces in place or appends,
/// `remove` deletes.
fn apply_ops(mut payload: Value, ops: &[Value]) -> Value {
    for op in ops {
        let op = op.as_array().expect("an edit");
        let path = op[1].as_array().expect("a path");
        let (last, parents) = path.split_last().expect("a non-empty path");
        let mut node = &mut payload;
        for step in parents {
            node = match step {
                Value::String(key) => node.get_mut(key.as_str()).expect("a key on the path"),
                Value::Number(index) => {
                    let index =
                        usize::try_from(index.as_u64().expect("an index")).expect("an index");
                    node.get_mut(index).expect("an index on the path")
                }
                other => panic!("a path step {other}"),
            };
        }
        let key = last.as_str().expect("edits end on a key");
        let entries = node.as_object_mut().expect("edits change a mapping");
        match op[0].as_str().expect("an edit name") {
            "set" => {
                entries.insert(key.to_owned(), op[2].clone());
            }
            "remove" => {
                entries.shift_remove(key).expect("a removed key exists");
            }
            other => panic!("unknown edit {other}"),
        }
    }
    payload
}

fn digest(value: &Value) -> String {
    Sha256::digest(python_compact_json(value).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn the_chain_answers_every_case_as_the_reference() {
    let corpus: Vec<Value> = CORPUS
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a corpus row")["payload"].clone())
        .collect();
    let mut checked = 0;
    let mut refused = 0;
    let mut failures = Vec::new();
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).expect("a golden case");
        let name = case["case"].as_str().expect("a case name");
        let base = match case.get("input") {
            Some(input) => input.clone(),
            None => corpus[usize::try_from(case["row"].as_u64().expect("a row")).expect("a row")]
                .clone(),
        };
        let given = apply_ops(base, case["ops"].as_array().expect("edits"));
        let result = migrate_snapshot(given);
        checked += 1;
        match (result, case.get("error")) {
            (Ok(out), None) => {
                if digest(&out) != case["sha256"].as_str().expect("a digest") {
                    failures.push(format!(
                        "{name}: {}",
                        match case.get("output") {
                            Some(expected) => format!(
                                "expected {}, got {}",
                                python_compact_json(expected),
                                python_compact_json(&out)
                            ),
                            None => "the output differs".to_owned(),
                        }
                    ));
                } else if let Some(expected) = case.get("output") {
                    assert_eq!(python_compact_json(expected), python_compact_json(&out));
                }
            }
            (Err(SnapshotError::Schema(_)), Some(_))
                if JSON_INTEGER_RANGE_CASES.contains(&name) =>
            {
                refused += 1;
            }
            (Err(error), Some(expected)) => {
                refused += 1;
                let kind = match error {
                    SnapshotError::Schema(_) => "SnapshotSchemaError",
                    _ => "other",
                };
                if kind != expected["type"] || error.to_string() != expected["message"] {
                    failures.push(format!(
                        "{name}: refused with {kind} {error}, expected {expected}"
                    ));
                }
            }
            (Ok(out), Some(expected)) => failures.push(format!(
                "{name}: migrated to {}, expected the refusal {expected}",
                python_compact_json(&out)
            )),
            (Err(error), None) => failures.push(format!("{name}: refused: {error}")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        checked > 1_000 && refused > 0,
        "{checked} cases, {refused} refusals"
    );
}

#[test]
fn a_current_snapshot_round_trips_by_value_and_key_order() {
    for line in CORPUS.lines() {
        let row: Value = serde_json::from_str(line).expect("a corpus row");
        if row["kind"] != "engine" {
            continue;
        }
        let payload = row["payload"].clone();
        assert_eq!(read_json_schema_version(&payload).expect("a version"), 11);
        let text = python_compact_json(&payload);
        let reparsed: Value = serde_json::from_str(&text).expect("compact JSON parses");
        let migrated = migrate_snapshot(payload).expect("the current version is read");
        assert_eq!(python_compact_json(&migrated), text);
        assert_eq!(python_compact_json(&reparsed), text);
    }
}
