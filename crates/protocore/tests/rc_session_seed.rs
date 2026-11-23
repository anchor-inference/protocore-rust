// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The session-memory and session-seed fields of `LoopConstants`: their
//! defaults and bounds, the two rules relating them, and the three fields the
//! pin no longer declares.

use protocore::contracts::runtime_constants::{FIELD_NAMES, LoopConstants};
use serde_json::{Map, Value, json};

fn document(pairs: Value) -> Map<String, Value> {
    pairs.as_object().unwrap().clone()
}

fn refused(pairs: Value) -> String {
    LoopConstants::from_document(document(pairs))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default()
}

#[test]
fn the_new_fields_have_the_pins_defaults() {
    let rc = LoopConstants::default();
    assert_eq!(rc.session_memory_fold_max_output_tokens, 1000);
    assert_eq!(rc.session_memory_pending_max_items, 10);
    assert_eq!(rc.session_memory_registry_max_tokens, 2000);
    assert_eq!(rc.session_memory_registry_head_chars, 240);
    assert_eq!(rc.session_memory_head_protect_turns, 1);
    assert_eq!(rc.session_memory_head_max_tokens, 3000);
    assert_eq!(rc.session_seed_full_turns, 1);
    assert_eq!(rc.session_seed_mask_batch_turns, 1);
    assert_eq!(rc.session_seed_mask_min_chars, 600);
    assert_eq!(rc.session_seed_mask_preview_chars, 300);
    assert_eq!(rc.session_seed_mask_arg_max_chars, 400);
    assert_eq!(rc.session_seed_mask_arg_preview_chars, 120);
    assert_eq!(rc.session_seed_mask_identifier_lines, 8);
    assert_eq!(rc.session_seed_fold_trigger_ratio, 0.9);
    assert_eq!(rc.session_seed_fold_min_turns_between, 1);
    assert_eq!(rc.session_seed_fold_cuts_before_pin, 2);
    assert_eq!(rc.session_seed_pin_release_runs, 20);
    assert_eq!(rc.session_seed_budget_ratio, 0.75);
    assert_eq!(rc.session_seed_run_reserve_min_tokens, 6000);
    assert_eq!(rc.session_seed_fold_target_ratio, 0.6);
    assert_eq!(rc.session_memory_running_summary_token_cap, 1900);
}

#[test]
fn the_removed_fields_are_undeclared() {
    for name in [
        "session_memory_tail_budget_fraction",
        "session_memory_head_protect_messages",
        "session_memory_fold_min_tokens",
    ] {
        assert!(!FIELD_NAMES.contains(&name), "{name}");
        assert!(!refused(json!({ name: 1 })).is_empty(), "{name}");
    }
}

#[test]
fn the_bounds_are_the_pins() {
    for pairs in [
        json!({"session_memory_fold_max_output_tokens": 0}),
        json!({"session_memory_pending_max_items": 0}),
        json!({"session_seed_mask_batch_turns": 0}),
        json!({"session_seed_mask_arg_max_chars": 0}),
        json!({"session_seed_fold_trigger_ratio": 0.0}),
        json!({"session_seed_fold_trigger_ratio": 1.01}),
        json!({"session_seed_fold_cuts_before_pin": 0}),
        json!({"session_seed_pin_release_runs": 0}),
        json!({"session_seed_budget_ratio": 0.0}),
        json!({"session_seed_fold_target_ratio": 1.0}),
        json!({"session_seed_fold_target_ratio": -0.1}),
        json!({"session_seed_run_reserve_min_tokens": -1}),
    ] {
        assert!(!refused(pairs.clone()).is_empty(), "{pairs}");
    }
    assert!(
        LoopConstants::from_document(document(json!({"session_seed_fold_trigger_ratio": 1.0})))
            .is_ok()
    );
}

#[test]
fn the_fold_target_sits_below_its_trigger() {
    let error = refused(json!({
        "session_seed_fold_target_ratio": 0.7,
        "session_seed_fold_trigger_ratio": 0.7,
    }));
    assert!(
        error.contains("session_seed_fold_target_ratio must be < session_seed_fold_trigger_ratio"),
        "{error}"
    );
    assert!(
        LoopConstants::from_document(document(json!({
            "session_seed_fold_target_ratio": 0.69,
            "session_seed_fold_trigger_ratio": 0.7,
        })))
        .is_ok()
    );
}

#[test]
fn a_folds_output_bound_fits_the_summary_cap_when_one_is_set() {
    let error = refused(json!({
        "session_memory_running_summary_token_cap": 500,
        "session_memory_fold_max_output_tokens": 501,
    }));
    assert!(
        error.contains(
            "session_memory_fold_max_output_tokens must be <= \
             session_memory_running_summary_token_cap when the cap is set"
        ),
        "{error}"
    );
    for pairs in [
        json!({"session_memory_running_summary_token_cap": 500, "session_memory_fold_max_output_tokens": 500}),
        json!({"session_memory_running_summary_token_cap": 0, "session_memory_fold_max_output_tokens": 50_000}),
    ] {
        assert!(
            LoopConstants::from_document(document(pairs.clone())).is_ok(),
            "{pairs}"
        );
    }
}
