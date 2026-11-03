// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `LoopConstants::with_update` reads only the fields an update names and
//! keeps every other one of the snapshot it updates: the same answer as
//! reading the whole document with the update written over it.

use protocore::contracts::runtime_constants::LoopConstants;
use serde_json::{Map, Value};

fn whole_document_answer(
    base: &LoopConstants,
    update: &Map<String, Value>,
) -> Result<LoopConstants, String> {
    let mut document = base.to_document();
    for (name, value) in update {
        document.insert(name.clone(), value.clone());
    }
    LoopConstants::read_document(document).map_err(|error| error.to_string())
}

fn update(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

#[test]
fn an_update_keeps_the_fields_it_does_not_name() {
    let mut base_doc = Map::new();
    base_doc.insert("max_turns_per_run".into(), Value::from(17));
    base_doc.insert(
        "compaction_tracked_tool_names".into(),
        Value::from(vec!["Read", "Bash"]),
    );
    base_doc.insert("tool_deferral_mode".into(), Value::from("off"));
    let base = LoopConstants::read_document(base_doc).expect("valid");
    let updates = [
        update(&[]),
        update(&[("model_context_window", Value::from(100_000))]),
        update(&[
            ("compaction_trigger_ratio", Value::from(0.5)),
            ("tool_deferral_mode", Value::from("auto")),
            ("compaction_mask_keep_reads_pattern", Value::from("x")),
        ]),
        // Lax reading, as the whole document reads it.
        update(&[("max_turns_per_run", Value::from("9"))]),
    ];
    for update in updates {
        let quick = base
            .with_update(update.clone())
            .expect("the types are right");
        let whole = whole_document_answer(&base, &update).expect("the types are right");
        assert_eq!(quick, whole, "{update:?}");
    }
}

#[test]
fn an_update_refuses_what_the_whole_document_refuses() {
    let base = LoopConstants::default();
    let refused = [
        update(&[("max_turns_per_run", Value::from("many"))]),
        update(&[("no_such_field", Value::from(1))]),
        update(&[
            ("tool_deferral_mode", Value::from("sometimes")),
            ("max_turns_per_run", Value::from(3)),
        ]),
    ];
    for update in refused {
        let quick = base.with_update(update.clone()).map_err(|e| e.to_string());
        let whole = whole_document_answer(&base, &update);
        assert!(quick.is_err(), "{update:?}");
        assert_eq!(quick.unwrap_err(), whole.unwrap_err(), "{update:?}");
    }
}

#[test]
fn a_long_update_is_read_as_the_whole_document_reads_it() {
    // More fields than a short document holds: looked up by name.
    let base = LoopConstants::default();
    let mut long = Map::new();
    for (index, name) in [
        "max_turns_per_run",
        "model_context_window",
        "tool_search_max_results",
        "tool_search_autoload_count",
        "compaction_keep_recent_turns",
        "compaction_fold_min_messages",
        "compaction_fold_min_tokens",
        "compaction_fold_keep_operator_turns",
        "compaction_fold_max_spans_per_pass",
        "compaction_mask_keep_recent_results",
    ]
    .iter()
    .enumerate()
    {
        long.insert((*name).to_string(), Value::from(10 + index as i64));
    }
    let quick = base.with_update(long.clone()).expect("valid types");
    assert_eq!(
        quick,
        whole_document_answer(&base, &long).expect("valid types")
    );
}

#[test]
fn checking_an_update_answers_as_writing_it() {
    let base = LoopConstants::default();
    let updates = [
        update(&[]),
        update(&[("max_turns_per_run", Value::from(4))]),
        update(&[("max_turns_per_run", Value::from("many"))]),
        update(&[("no_such_field", Value::from(1))]),
        update(&[("tool_deferral_mode", Value::from("sometimes"))]),
        update(&[
            ("compaction_tracked_tool_names", Value::from(vec![1, 2])),
            ("compaction_trigger_ratio", Value::from("high")),
        ]),
    ];
    for update in updates {
        let checked = LoopConstants::check_update(&update).map_err(|e| e.to_string());
        let written = base
            .with_update(update.clone())
            .map(|_| ())
            .map_err(|e| e.to_string());
        assert_eq!(checked, written, "{update:?}");
    }
}
