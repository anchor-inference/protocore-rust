// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine.snapshot()` against the pin: every case of
//! `export/gate/golden/resume_snapshot.jsonl` (written by
//! `export/gate/golden_cases/resume_snapshot.py` from the pinned package)
//! built on the native engine, and the payload compared as the text
//! `json.dumps(..., ensure_ascii=False, separators=(",", ":"))` gives —
//! every value and the order of every key.

#[path = "integration/harness.rs"]
mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use protocore::contracts::evidence::VerificationDelivery;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::snapshot::python_compact_json;
use protocore::contracts::types::{ContractModel, Message, StopReason};
use protocore::exec::clock::Clock;
use protocore::ports::Ports;
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query_engine::snapshot::{
    EngineSnapshot, ROUND_FIELDS, SnapshotGap, snapshot, snapshot_gap,
};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig, TurnError};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value};

const GOLDEN: &str = include_str!("../../../export/gate/golden/resume_snapshot.jsonl");

fn cases() -> Vec<Map<String, Value>> {
    GOLDEN
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| match serde_json::from_str(l).unwrap() {
            Value::Object(m) => m,
            _ => panic!("a case is an object"),
        })
        .collect()
}

fn case(name: &str) -> Map<String, Value> {
    cases()
        .into_iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no case {name}"))
}

/// The pin's `time.monotonic()` / `time.time()` as the generator fixes them.
struct FixedClock {
    monotonic: AtomicU64,
    time: f64,
}

impl Clock for FixedClock {
    fn monotonic(&self) -> f64 {
        f64::from_bits(self.monotonic.load(Ordering::SeqCst))
    }
    fn time(&self) -> f64 {
        self.time
    }
}

fn s(v: &Value) -> String {
    v.as_str().unwrap().to_owned()
}

fn build(case: &Map<String, Value>, llm: &InMemoryLLMProvider) -> (QueryEngine, Arc<FixedClock>) {
    let config_over = case
        .get("config")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let get = |k: &str, d: &str| config_over.get(k).map_or(d.to_owned(), s);
    let mut config = QueryEngineConfig::new(
        get("run_id", "r"),
        get("tenant_id", "t"),
        get("session_id", "s"),
        get("model_name", "m"),
    );
    config.account_id = "t".into();
    config.tool_rules_mark_key = s(&case["mark_key"]);
    for (key, value) in &config_over {
        match key.as_str() {
            "run_id" | "tenant_id" | "session_id" | "model_name" => {}
            "root_run_id" => config.root_run_id = s(value),
            "parent_run_id" => config.parent_run_id = Some(s(value)),
            "subagent_id" => config.subagent_id = Some(s(value)),
            "run_depth" => config.run_depth = value.as_i64().unwrap(),
            "tool_rules_session_id" => config.tool_rules_session_id = Some(s(value)),
            "verification_delivery" => {
                config.verification_delivery = Some(match value.as_str().unwrap() {
                    "optimistic" => VerificationDelivery::Optimistic,
                    "gated" => VerificationDelivery::Gated,
                    other => panic!("delivery {other}"),
                })
            }
            "trimmed_tool_result_ids" => {
                config.trimmed_tool_result_ids = value.as_array().unwrap().iter().map(s).collect()
            }
            other => panic!("config field {other} not mapped"),
        }
    }
    let mut rc = LoopConstants::default();
    if let Some(over) = case.get("rc").and_then(Value::as_object) {
        for (key, value) in over {
            match key.as_str() {
                "token_estimate_calibration" => {
                    rc.token_estimate_calibration = value.as_f64().unwrap()
                }
                "max_subagent_runs_per_tree" => {
                    rc.max_subagent_runs_per_tree = value.as_i64().unwrap()
                }
                "max_total_tokens_per_tree" => {
                    rc.max_total_tokens_per_tree = value.as_i64().unwrap()
                }
                other => panic!("rc field {other} not mapped"),
            }
        }
    }
    config.rc = Arc::new(rc);
    let ports = Ports::new(
        Arc::new(llm.clone()),
        Arc::new(ToolRegistry::new(LexiconChoice::Off, None)),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let engine = QueryEngine::new(config, ports).unwrap();
    let clock_spec = case["clock"].as_object().unwrap();
    let clock = Arc::new(FixedClock {
        monotonic: AtomicU64::new(clock_spec["monotonic"].as_f64().unwrap().to_bits()),
        time: clock_spec["time"].as_f64().unwrap(),
    });
    engine.set_clock(Box::new(SharedClock(clock.clone())));
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    if let Some(history) = case.get("history").and_then(Value::as_array) {
        let mut h = HistorySnapshot::new();
        for m in history {
            h.push(Message::from_json(m.clone()).unwrap());
        }
        engine.set_history(h);
    }
    (engine, clock)
}

struct SharedClock(Arc<FixedClock>);

impl Clock for SharedClock {
    fn monotonic(&self) -> f64 {
        self.0.monotonic()
    }
    fn time(&self) -> f64 {
        self.0.time()
    }
}

fn message(case: &Map<String, Value>) -> Message {
    Message::from_json(case["message"].clone()).unwrap()
}

fn later(case: &Map<String, Value>, clock: &FixedClock) {
    clock.monotonic.store(
        case["clock"]["later"].as_f64().unwrap().to_bits(),
        Ordering::SeqCst,
    );
}

/// Every case the native engine answers: the same payload, byte for byte.
#[test]
fn the_native_snapshot_is_the_pins_byte_for_byte() {
    let mut checked = 0;
    for case in cases() {
        let actions: Vec<String> = case
            .get("actions")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(s).collect())
            .unwrap_or_default();
        if actions.iter().any(|a| a == "turn") {
            continue;
        }
        let llm = InMemoryLLMProvider::new();
        let (engine, clock) = build(&case, &llm);
        for action in &actions {
            match action.as_str() {
                "admit" => {
                    let _ = engine.admit(Some(message(&case))).unwrap();
                }
                "stop" => engine.stop(),
                other => panic!("action {other}"),
            }
        }
        later(&case, &clock);
        let native = Value::Object(snapshot(&engine).unwrap());
        let pin = &case["snapshot"];
        assert_eq!(
            python_compact_json(&native),
            python_compact_json(pin),
            "case {}",
            case["name"]
        );
        checked += 1;
    }
    assert_eq!(checked, cases().len() - 1);
}

/// The fields that move over a text turn on the pin are the ones the native
/// engine keeps, or the ones it refuses after a round.
#[test]
fn a_text_turn_moves_only_kept_or_refused_fields() {
    let before = case("admitted");
    let after = case("after_text_turn");
    let (b, a) = (
        before["snapshot"].as_object().unwrap(),
        after["snapshot"].as_object().unwrap(),
    );
    assert_eq!(
        b.keys().collect::<Vec<_>>(),
        a.keys().collect::<Vec<_>>(),
        "the same keys in the same order"
    );
    let kept = [
        "history",
        "state",
        "has_final_answer",
        "usage",
        "stop_requested",
    ];
    for (key, value) in a {
        if &b[key] == value {
            continue;
        }
        let refused = ROUND_FIELDS
            .iter()
            .any(|f| f == key || f.split('.').next() == Some(key.as_str()));
        assert!(
            kept.contains(&key.as_str()) || refused,
            "{key} moves over a text turn and is neither kept nor refused"
        );
    }
}

/// The closing snapshot of a native text turn is refused loudly, and so is
/// every snapshot of that engine afterwards, a re-armed one included.
#[tokio::test]
async fn after_a_round_the_snapshot_is_refused() {
    let case = case("after_text_turn");
    let llm = InMemoryLLMProvider::new();
    let (engine, _clock) = build(&case, &llm);
    llm.queue_response(case["reply"].as_str().unwrap(), StopReason::EndTurn, 0, 0);
    let admitted = engine.admit(Some(message(&case))).unwrap();
    let (mut pull, task) = harness::start(&engine, admitted);
    let _ = harness::collect(&mut pull).await;
    let err = task.await.unwrap().unwrap_err();
    match &err {
        TurnError::Unbuilt { area, what } => {
            assert_eq!(*area, "integration");
            for field in ROUND_FIELDS {
                assert!(what.contains(field), "{what} names {field}");
            }
        }
        other => panic!("expected Unbuilt, got {other:?}"),
    }
    assert_eq!(snapshot_gap(&engine), Some(SnapshotGap::AfterRound));
    let source = engine.seams().snapshot.clone().unwrap();
    engine.rearm().unwrap();
    assert_eq!(snapshot_gap(&engine), None);
    assert!(matches!(
        source.snapshot(&engine),
        Err(TurnError::Unbuilt { .. })
    ));
}

/// The turn-start snapshot of a fresh engine goes through the seam: the
/// `state_snapshot` event carries the pin's payload.
#[tokio::test]
async fn the_turn_start_snapshot_is_emitted_through_the_seam() {
    let case = case("admitted");
    let llm = InMemoryLLMProvider::new();
    let (engine, clock) = build(&case, &llm);
    let _ = engine.admit(Some(message(&case))).unwrap();
    later(&case, &clock);
    let source = engine.seams().snapshot.clone().unwrap();
    let native = source.snapshot(&engine).unwrap();
    assert_eq!(
        python_compact_json(&native),
        python_compact_json(&case["snapshot"])
    );
}

/// The history field is each message's `model_dump(mode="json")`.
#[test]
fn history_round_trips_through_the_payload() {
    let case = case("history_long");
    let llm = InMemoryLLMProvider::new();
    let (engine, _) = build(&case, &llm);
    let snap = snapshot(&engine).unwrap();
    let history = snap["history"].as_array().unwrap();
    assert_eq!(history.len(), 60);
    for (m, v) in engine.history().iter().zip(history) {
        assert_eq!(&m.to_json(), v);
    }
}
