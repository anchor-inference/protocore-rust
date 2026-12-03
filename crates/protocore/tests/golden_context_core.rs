// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The context area's history functions against the reference's answers.
//!
//! `export/gate/golden/context_core.jsonl` is recorded on the pinned package
//! by `export/gate/golden_cases/context_core.py`; every case is replayed here
//! on the crate and every answer compared.

use std::collections::{BTreeMap, HashSet};

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{ContentBlock, ContractModel, Message};
use protocore::ports::history::HistorySnapshot;
use protocore::prompts::bundled_prompt_provider;
use protocore::runtime::result_eviction as ev;
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/context_core.jsonl"
));

fn history_of(value: &Value) -> HistorySnapshot {
    let mut history = HistorySnapshot::new();
    for item in value.as_array().expect("a history") {
        history.push(Message::from_json(item.clone()).expect("a message of the pin"));
    }
    history
}

fn role_map(value: &Value) -> ToolRoleMap {
    let roles = value["roles"]
        .as_object()
        .expect("roles")
        .iter()
        .map(|(name, held)| {
            let held: Vec<ToolRole> = held
                .as_array()
                .expect("a role list")
                .iter()
                .map(|r| ToolRole::from_value(r.as_str().unwrap()).expect("a role"))
                .collect();
            (name.clone(), held)
        })
        .collect::<Vec<_>>();
    let aliases = value["aliases"]
        .as_object()
        .expect("aliases")
        .iter()
        .map(|(slot, names)| {
            let names: Vec<String> = names
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap().to_string())
                .collect();
            (ToolArgumentSlot::from_value(slot).expect("a slot"), names)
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

fn string_set(value: &Value) -> HashSet<String> {
    value
        .as_array()
        .expect("a list")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

fn sorted(set: &HashSet<String>) -> Vec<String> {
    let mut out: Vec<String> = set.iter().cloned().collect();
    out.sort();
    out
}

fn render(name: &str, context: &Map<String, Value>) -> Result<String, protocore::ports::PortError> {
    bundled_prompt_provider().render_json(name, Some(context))
}

fn eviction_case(case: &str, history: &HistorySnapshot, input: &Value, observed: &Value) {
    let roles = role_map(&input["roles"]);
    let pinned = string_set(&input["pinned"]);
    let invalidated = ev::pins_invalidated_by_writes(history, &roles);
    assert_eq!(
        json!(sorted(&invalidated)),
        observed["invalidated"],
        "{case}: invalidated"
    );
    let names: BTreeMap<&str, &str> = ev::tool_names_by_call_id(history.iter())
        .into_iter()
        .collect();
    let expected: BTreeMap<String, String> =
        serde_json::from_value(observed["tool_names"].clone()).unwrap();
    let expected: BTreeMap<&str, &str> = expected
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(names, expected, "{case}: tool names");
    let mut is_pinned = Map::new();
    for message in history.iter() {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(block) = block {
                is_pinned.insert(
                    block.tool_call_id.clone(),
                    json!([
                        ev::is_pinned_result(block, &pinned, true, &invalidated),
                        ev::is_pinned_result(block, &pinned, false, &invalidated),
                    ]),
                );
            }
        }
    }
    assert_eq!(
        Value::Object(is_pinned),
        observed["is_pinned"],
        "{case}: is_pinned"
    );
    for (variant, expected) in observed["evictions"].as_object().unwrap() {
        let rc = rc_with(&expected["rc"]);
        let (view, evicted) =
            ev::evict_history_for_llm(history, &rc, &mut render, &pinned, &roles).expect("renders");
        assert_eq!(
            json!(evicted),
            expected["evicted"],
            "{case}/{variant}: evicted"
        );
        assert_eq!(
            json!(view.len()),
            expected["length"],
            "{case}/{variant}: length"
        );
        let rewritten: Vec<Value> = view
            .iter()
            .enumerate()
            .filter(|(i, m)| !std::sync::Arc::ptr_eq(m, history.get_shared(*i).unwrap()))
            .map(|(i, m)| json!([i, m.to_json()]))
            .collect();
        assert_eq!(
            json!(rewritten),
            expected["rewritten"],
            "{case}/{variant}: rewritten"
        );
        let evictable: Vec<String> = ev::evictable_tool_names(&rc, &roles).into_iter().collect();
        assert_eq!(
            json!(evictable),
            expected["evictable"],
            "{case}/{variant}: evictable"
        );
    }
}

fn line_cap_case(case: &str, input: &Value, observed: &Value) {
    let text = input["text"].as_str().unwrap();
    for (cap, expected) in observed.as_object().unwrap() {
        let cap: i64 = cap.parse().unwrap();
        assert_eq!(
            ev::apply_line_cap(text, cap),
            expected.as_str().unwrap(),
            "{case}: cap {cap}"
        );
    }
}

fn carrier_case(case: &str, input: &Value, observed: &Value) {
    use protocore::runtime::context::carrier::read_carrier;
    let rc = LoopConstants::default();
    let reply = input["reply"].as_str().unwrap();
    for expected in observed.as_array().unwrap() {
        let instruction = if expected["instruction"].as_bool().unwrap() {
            "Summarise the transcript below for a later turn of the same agent. Keep every exact value. Short."
        } else {
            ""
        };
        let carrier = read_carrier(
            reply,
            expected["budget"].as_i64().unwrap(),
            &rc,
            expected["truncated"].as_bool().unwrap(),
            instruction,
        );
        let got = json!({
            "budget": expected["budget"], "truncated": expected["truncated"],
            "instruction": expected["instruction"], "text": carrier.text, "tokens": carrier.tokens,
            "sections": carrier.sections, "headed": carrier.headed, "clamped": carrier.clamped,
            "recovered": carrier.recovered, "echoed_lines": carrier.echoed_lines,
        });
        assert_eq!(&got, expected, "{case}");
    }
}

fn identifiers_case(case: &str, input: &Value, observed: &Value) {
    use protocore::runtime::context::ledger::{distinct_lines, extract_identifiers};
    let text = input["text"].as_str().unwrap();
    let pairs = |found: Vec<(&str, String)>| -> Value {
        json!(
            found
                .into_iter()
                .map(|(k, v)| json!([k, v]))
                .collect::<Vec<_>>()
        )
    };
    assert_eq!(
        pairs(extract_identifiers(text, true)),
        observed["tool"],
        "{case}: tool"
    );
    assert_eq!(
        pairs(extract_identifiers(text, false)),
        observed["model"],
        "{case}: model"
    );
    assert_eq!(
        json!(distinct_lines(text, 3)),
        observed["distinct"],
        "{case}: distinct"
    );
}

fn ledger_case(case: &str, history: &HistorySnapshot, input: &Value, observed: &Value) {
    use protocore::runtime::context::ledger::Ledger;
    let roles = role_map(&input["roles"]);
    let rc = LoopConstants::default();
    let mut ledger = Ledger::default();
    ledger.absorb(
        history.iter(),
        &roles,
        &|_| true,
        &|_| false,
        None,
        "the session transcript",
    );
    assert_eq!(ledger.to_dict(), observed["state"], "{case}: state");
    for (budget, expected) in observed["renders"].as_object().unwrap() {
        let budget: i64 = budget.parse().unwrap();
        assert_eq!(
            ledger.render(&rc, Some(budget)),
            expected.as_str().unwrap(),
            "{case}: render {budget}"
        );
    }
    assert_eq!(
        ledger.render(&rc, None),
        observed["default_render"].as_str().unwrap(),
        "{case}: default"
    );
    let mut merged = Ledger::from_dict(&ledger.to_dict()).unwrap();
    merged.merge(
        &Ledger::from_dict(
            &json!({"files": {"z": "read"}, "errors": ["x: y"], "operator": ["old words"]}),
        )
        .unwrap(),
    );
    assert_eq!(merged.to_dict(), observed["merged"], "{case}: merged");
}

fn small_case(case: &str, kind: &str, input: &Value, observed: &Value) {
    use protocore::runtime::context::carrier::{
        carrier_header, request_max_tokens, summary_output_budget,
    };
    match kind {
        "carrier_header" => {
            let kind = input["kind"].as_str().unwrap();
            let got = json!([
                carrier_header(3, kind, ""),
                carrier_header(3, kind, "blob x")
            ]);
            assert_eq!(&got, observed, "{case}");
        }
        _ => {
            let rc = LoopConstants::default();
            for row in observed.as_array().unwrap() {
                let (b, c) = (row[0].as_i64().unwrap(), row[1].as_i64().unwrap());
                let got = json!([
                    b,
                    c,
                    summary_output_budget(b, &rc, c),
                    request_max_tokens(b)
                ]);
                assert_eq!(&got, row, "{case}");
            }
        }
    }
}

#[test]
fn every_case_answers_as_the_pin() {
    let mut last_history = HistorySnapshot::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).expect("a case");
        let name = case["case"].as_str().unwrap();
        let kind = case["kind"].as_str().unwrap();
        let input = &case["input"];
        if !input["history"].is_null() {
            last_history = history_of(&input["history"]);
        }
        match kind {
            "eviction" => eviction_case(name, &last_history, input, &case["observed"]),
            "apply_line_cap" => line_cap_case(name, input, &case["observed"]),
            "carrier" => carrier_case(name, input, &case["observed"]),
            "identifiers" => identifiers_case(name, input, &case["observed"]),
            "ledger" => ledger_case(name, &last_history, input, &case["observed"]),
            "carrier_header" | "summary_budget" => small_case(name, kind, input, &case["observed"]),
            // Replayed by ctx_golden_tiers.rs, over scripted ports.
            "tiers" | "floor" | "clip_middle" | "seeds_first" | "seeded_ledger" => {}
            other => panic!("unknown kind {other}"),
        }
        *counts.entry(kind.to_string()).or_default() += 1;
    }
    for (kind, least) in [
        ("eviction", 100),
        ("carrier", 14),
        ("ledger", 10),
        ("identifiers", 6),
    ] {
        assert!(
            counts.get(kind).copied().unwrap_or(0) >= least,
            "{kind}: {counts:?}"
        );
    }
}
