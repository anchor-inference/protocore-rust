// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The history of the request after a tool round against the reference's
//! `_llm_history` (`export/gate/golden/llm_history.jsonl`, recorded on the
//! pin by `export/gate/golden_cases/llm_history.py`): every step of every
//! case is built on one native engine, as the requests of one run are, and
//! the view, the evicted ids and the sticky trim set must be the pin's,
//! message for message, byte for byte.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{ContractModel, Message};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::compact_checkpoint::CompactCheckpoint;
use protocore::runtime::query::request::llm_history;
use protocore::runtime::query_engine::QueryEngine;
use serde_json::Value;

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/llm_history.jsonl"
));

fn messages(value: &Value) -> Vec<Message> {
    value
        .as_array()
        .expect("a message list")
        .iter()
        .map(|item| Message::from_json(item.clone()).expect("a message of the pin"))
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("a list")
        .iter()
        .map(|v| v.as_str().expect("a string").to_string())
        .collect()
}

fn role_map(value: &Value) -> ToolRoleMap {
    let roles = value["roles"]
        .as_object()
        .expect("roles")
        .iter()
        .map(|(name, held)| {
            let held: Vec<ToolRole> = strings(held)
                .iter()
                .map(|r| ToolRole::from_value(r).expect("a role"))
                .collect();
            (name.clone(), held)
        })
        .collect::<Vec<_>>();
    let aliases = value["aliases"]
        .as_object()
        .expect("aliases")
        .iter()
        .map(|(slot, names)| {
            (
                ToolArgumentSlot::from_value(slot).expect("a slot"),
                strings(names),
            )
        })
        .collect::<Vec<_>>();
    ToolRoleMap::declare(roles, aliases)
}

fn rc_with(overrides: &Value) -> LoopConstants {
    let mut base = serde_json::to_value(LoopConstants::default()).expect("constants dump");
    for (key, value) in overrides.as_object().expect("overrides") {
        base[key] = value.clone();
    }
    serde_json::from_value(base).expect("constants with overrides")
}

/// A native engine configured as the case's.
fn engine_for(case: &Value) -> QueryEngine {
    let rig = harness::rig();
    let engine = rig.engine;
    let mut config = (*engine.config()).clone();
    config.rc = Arc::new(rc_with(&case["rc"]));
    if !case["roles"].is_null() {
        config.tool_roles = role_map(&case["roles"]);
    }
    engine.set_config(config);
    // What `QueryEngine.__init__` seeds from `config.trimmed_tool_result_ids`.
    let trimmed = strings(&case["trimmed"]);
    engine.with_state_host(|s| s.trimmed_tool_result_ids = trimmed.into_iter().collect());
    if let Some(raw) = case["checkpoint"].as_object() {
        let checkpoint = CompactCheckpoint::from_dict(raw);
        engine.with_state_host(|s| s.compact_checkpoint = Some(checkpoint));
    }
    for id in strings(&case["pinned"]) {
        engine.pin_tool_result(&id);
    }
    engine
}

/// The view as the pin dumped it; a checkpoint's summary is stamped when it
/// is built, so its time is not compared.
fn dumped(view: &[Arc<Message>], checkpoint: bool) -> Vec<Value> {
    let mut out: Vec<Value> = view.iter().map(|m| m.to_json()).collect();
    if checkpoint && let Some(first) = out.first_mut() {
        first["created_at"] = Value::Null;
    }
    out
}

#[test]
fn every_step_builds_the_pins_view() {
    let mut steps = 0;
    let mut cases = 0;
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["case"].as_str().unwrap();
        let engine = engine_for(&case);
        let (drive, _pull) = NativeDrive::open();
        let cx = engine.call_cx(drive, DriveId::next());
        let mut history = HistorySnapshot::new();
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            for message in messages(&step["append"]) {
                history.push(message);
            }
            engine.set_history(history.clone());
            let built = llm_history(&engine, &cx, &engine.history())
                .unwrap_or_else(|e| panic!("{name} step {index}: {e}"));
            let want: Vec<Value> = step["view"].as_array().unwrap().clone();
            let got = dumped(&built.view, !case["checkpoint"].is_null());
            assert_eq!(got.len(), want.len(), "{name} step {index}: view length");
            for (i, (g, w)) in got.iter().zip(&want).enumerate() {
                // Byte for byte: the JSON text of each message.
                assert_eq!(
                    serde_json::to_string(g).unwrap(),
                    serde_json::to_string(w).unwrap(),
                    "{name} step {index}: message {i}"
                );
            }
            assert_eq!(
                built.evicted,
                strings(&step["evicted"]),
                "{name} step {index}: evicted"
            );
            assert_eq!(
                engine.trimmed_tool_result_ids(),
                strings(&step["trimmed"]),
                "{name} step {index}: trimmed"
            );
            // The engine's history is never rewritten.
            assert!(
                engine.history().ptr_eq(&history),
                "{name} step {index}: history touched"
            );
            steps += 1;
        }
        cases += 1;
    }
    assert!(cases >= 15 && steps >= 20, "{cases} cases, {steps} steps");
}

/// A message no pass rewrites is the history's own allocation.
#[test]
fn unrewritten_messages_are_shared() {
    let case: Value = GOLDEN
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|c| c["case"] == "split")
        .unwrap();
    let engine = engine_for(&case);
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    let history: HistorySnapshot = messages(&case["steps"][0]["append"]).into_iter().collect();
    engine.set_history(history.clone());
    let built = llm_history(&engine, &cx, &history).unwrap();
    let mut shared = 0;
    for (i, message) in built.view.iter().enumerate() {
        if Arc::ptr_eq(message, history.get_shared(i).unwrap()) {
            shared += 1;
        }
    }
    // The two long results are projected; the rest is shared.
    assert_eq!(shared, built.view.len() - 2);
}
