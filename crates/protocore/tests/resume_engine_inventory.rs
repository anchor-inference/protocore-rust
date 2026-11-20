// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a re-arm keeps, a cold resume keeps as well - against the pin's lists.
//!
//! The reference's `test_snapshot_state_inventory.py` walks the source of
//! `QueryEngine.snapshot` and of the resume to list the `self.X` they touch,
//! and requires every attribute of `_REARM_PRESERVED_ATTRS` to be carried
//! by the snapshot and assigned back, or named process-local with a reason.
//! The native engine has no Python source, so the same property is held
//! here against the pin's own lists, recorded from the pinned checkout into
//! `export/gate/golden/engine_inventory.json` (`golden_cases/
//! engine_inventory.py --check` in the gate):
//!
//! * every preserved attribute of the pin is classified natively - carried
//!   under named snapshot keys, or process-local - and nothing is classified
//!   that the pin does not preserve;
//! * the native process-local list is the pin's `_PROCESS_LOCAL`, and the
//!   carried attributes are the pin's preserved ∩ `snapshot()` reads;
//! * every key the native snapshot writes is a key of the pin's snapshot
//!   (the golden file `resume_snapshot.jsonl`), every carried key is one of
//!   them, and every carried key is restored, refused or derived by the
//!   native resume;
//! * a carried attribute is assigned back by the pin's resume or named in
//!   its `_RESTORED_BY_HELPER`.

#[path = "integration/harness.rs"]
pub mod harness;

use std::collections::BTreeSet;

use serde_json::Value;

use protocore::runtime::query_engine::resume::{
    IDENTITY_FIELDS, NOT_RESTORED_FIELDS, REQUIRED_CONTINUITY_FIELDS, RESTORED_FIELDS,
    unheld_fields,
};

fn golden(name: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join("export/gate/golden").join(name))
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn pin_list(key: &str) -> BTreeSet<String> {
    let inventory: Value = serde_json::from_str(&golden("engine_inventory.json")).unwrap();
    inventory[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not in the inventory"))
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

/// The keys of the pin's snapshot of a fresh engine (`resume_snapshot.jsonl`).
fn pin_snapshot_keys() -> BTreeSet<String> {
    let fresh = golden("resume_snapshot.jsonl");
    let first: Value = serde_json::from_str(fresh.lines().next().unwrap()).unwrap();
    first["snapshot"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

/// Every preserved attribute the native snapshot carries, with the keys it
/// is carried under.
const CARRIED: &[(&str, &[&str])] = &[
    ("_follow_up_queue", &["follow_up_queue"]),
    ("_last_request_manifest", &["last_request_manifest"]),
    ("_last_step_settings", &["last_step_settings"]),
    ("_live_model_name", &["live_model_name"]),
    ("_live_reasoning_effort", &["live_reasoning_effort"]),
    ("_live_thinking_enabled", &["live_thinking_enabled"]),
    ("_pinned_tool_result_ids", &["pinned_tool_result_ids"]),
    (
        "_request_overhead_tokens_raw",
        &["request_overhead_tokens_raw"],
    ),
    ("_restored_deferred_groups", &["deferred_tool_groups"]),
    ("_skill_catalog_block", &["skill_catalog_block_sha256"]),
    ("_steer_queue", &["steer_queue"]),
    (
        "_token_estimate_calibration_model",
        &[
            "token_estimate_calibration_model",
            "token_estimate_calibration",
        ],
    ),
    ("_tool_deferral", &["deferred_tool_groups"]),
    ("_tool_group_rules_given", &["tool_group_rules_given"]),
    ("_tool_rules_mark", &["tool_group_rules_mark"]),
    ("_trimmed_tool_result_ids", &["trimmed_tool_result_ids"]),
    ("active_rule_paths", &["active_rule_paths"]),
    ("compact_checkpoint", &["compact_checkpoint"]),
    ("compaction_state", &["compaction"]),
    (
        "config",
        &[
            "run_id",
            "tenant_id",
            "session_id",
            "subagent_id",
            "parent_run_id",
            "root_run_id",
            "verification_delivery",
            "model_name",
        ],
    ),
    ("context_manager", &["discovered_tools"]),
    ("discovered_rules", &["discovered_rules"]),
    ("history", &["history"]),
    ("lanes", &["lanes"]),
    ("last_heartbeat_ms", &["last_heartbeat_ms"]),
    (
        "last_observed_prompt_tokens",
        &["last_observed_prompt_tokens"],
    ),
    ("open_intents", &["open_intents"]),
    ("profile_audit", &["profile_audit"]),
    (
        "provider_chain",
        &["provider_chain_advances", "provider_chain_model_name"],
    ),
    ("run_state", &["run_scoped_state"]),
    ("session_grants", &["session_grants"]),
    ("spans", &["spans"]),
    ("usage_rows", &["usage_rows"]),
];

/// Preserved attributes the native snapshot does not carry, each a process
/// object or a cache a new process rebuilds (the pin's `_PROCESS_LOCAL`).
const PROCESS_LOCAL: &[&str] = &[
    "_catalogue_takes_loaded_rules",
    "_dispatched_history",
    "_exact_token_counts",
    "_pending_seed_tool_groups",
    "_persisted_history",
    "_persisted_history_epoch",
    "_prompt_anchor",
    "_queue_sync",
    "_restored_model_change",
    "_resumed_background_task_ids",
    "_resumed_skill_catalog_sha256",
    "_seeded_tool_names",
    "_token_estimate_calibration_baseline",
    "_tool_call_ids_used",
    "_tool_deferral_key",
    "_tool_shared_state_lock",
    "background_pool",
    "blobs",
    "compaction_llm",
    "events",
    "hooks",
    "lifecycle_hooks",
    "llm",
    "skills",
    "tool_outcome_store",
    "tool_safety_policies",
    "tools",
    "turn_policies",
];

fn set(items: impl IntoIterator<Item = impl Into<String>>) -> BTreeSet<String> {
    items.into_iter().map(Into::into).collect()
}

#[test]
fn every_preserved_attribute_is_carried_or_process_local() {
    let preserved = pin_list("preserved");
    let carried = set(CARRIED.iter().map(|(attr, _)| *attr));
    let local = set(PROCESS_LOCAL.iter().copied());
    assert!(
        carried.is_disjoint(&local),
        "both carried and process-local: {:?}",
        carried.intersection(&local).collect::<Vec<_>>()
    );
    let classified: BTreeSet<String> = carried.union(&local).cloned().collect();
    assert_eq!(
        preserved.difference(&classified).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "preserved by the pin and classified nowhere natively"
    );
    assert_eq!(
        classified.difference(&preserved).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "classified natively but not preserved by the pin"
    );
}

#[test]
fn the_classification_is_the_pins() {
    let preserved = pin_list("preserved");
    let reads = pin_list("snapshot_reads");
    let pin_carried: BTreeSet<String> = preserved.intersection(&reads).cloned().collect();
    assert_eq!(set(CARRIED.iter().map(|(attr, _)| *attr)), pin_carried);
    assert_eq!(
        set(PROCESS_LOCAL.iter().copied()),
        pin_list("process_local")
    );
}

#[test]
fn every_carried_attribute_comes_back_on_the_pin_and_natively() {
    let restored_by_pin: BTreeSet<String> = pin_list("restore_targets")
        .union(&pin_list("restored_by_helper"))
        .cloned()
        .collect();
    let unheld: Vec<&str> = unheld_fields().into_iter().map(|(k, _)| k).collect();
    for (attr, keys) in CARRIED {
        assert!(
            restored_by_pin.contains(*attr),
            "{attr} is not restored by the pin"
        );
        for key in *keys {
            assert!(
                RESTORED_FIELDS.contains(key)
                    || IDENTITY_FIELDS.contains(key)
                    || REQUIRED_CONTINUITY_FIELDS.contains(key)
                    || NOT_RESTORED_FIELDS.contains(key)
                    || unheld.contains(key),
                "{attr}: the key {key} is not accounted for by the native resume"
            );
        }
    }
}

#[test]
fn the_native_snapshot_writes_the_pins_keys_and_carries_them() {
    let pin_keys = pin_snapshot_keys();
    let engine = harness::rig().engine;
    let (drive, _pull) = protocore::ports::drive::NativeDrive::open();
    let cx = engine.call_cx(drive, protocore::ports::drive::DriveId::next());
    let native = protocore::runtime::query_engine::snapshot::snapshot_with(&cx, &engine).unwrap();
    let native_keys: BTreeSet<String> = native.keys().cloned().collect();
    assert_eq!(
        native_keys.difference(&pin_keys).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "keys the native snapshot writes that the pin's does not"
    );
    assert_eq!(
        pin_keys.difference(&native_keys).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "keys of the pin's snapshot the native one does not write"
    );
    for (attr, keys) in CARRIED {
        for key in *keys {
            assert!(
                pin_keys.contains(*key),
                "{attr}: {key} is not a key of the pin's snapshot"
            );
        }
    }
}
