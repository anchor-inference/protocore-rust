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
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use protocore::contracts::evidence::VerificationDelivery;
use protocore::contracts::llm::LLMStreamEvent;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::snapshot::python_compact_json;
use protocore::contracts::types::{ContractModel, Message, StopReason};
use protocore::exec::clock::Clock;
use protocore::ports::Ports;
use protocore::ports::history::HistorySnapshot;
use protocore::ports::tools::ToolRegistry as ToolRegistryPort;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot};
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
    let provider: Arc<dyn protocore::ports::llm::LlmProvider> =
        match case.get("provider_raises").and_then(Value::as_str) {
            Some(message) => Arc::new(Raises(message.to_owned())),
            None => Arc::new(llm.clone()),
        };
    let registry = Arc::new(ToolRegistry::new(LexiconChoice::Off, None));
    let ports = Ports::new(
        provider,
        registry.clone(),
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
    if let Some(tools) = case.get("tools").and_then(Value::as_array) {
        let (drive, _pull) = protocore::ports::drive::NativeDrive::open();
        let cx = engine.call_cx(drive, protocore::ports::drive::DriveId::next());
        for tool in tools {
            assert_eq!(tool.as_str(), Some("Sandbox"), "tool {tool} not mapped");
            ToolRegistryPort::register(registry.as_ref(), &cx, Arc::new(Sandbox)).unwrap();
        }
    }
    if let Some(history) = case.get("history").and_then(Value::as_array) {
        let mut h = HistorySnapshot::new();
        for m in history {
            h.push(Message::from_json(m.clone()).unwrap());
        }
        engine.set_history(h);
    }
    (engine, clock)
}

/// A tool of the `sandbox` side-effect class: with no command spelling
/// declared, the shell safety policy sends every call of it for approval.
struct Sandbox;

impl protocore::ports::tools::Tool for Sandbox {
    fn name(
        &self,
        _: &protocore::ports::drive::CallCx,
    ) -> Result<String, protocore::ports::PortError> {
        Ok("Sandbox".to_owned())
    }
    fn definition(
        &self,
        _: &protocore::ports::drive::CallCx,
    ) -> Result<protocore::contracts::types::ToolDefinition, protocore::ports::PortError> {
        Ok(serde_json::from_value(serde_json::json!({
            "name": "Sandbox",
            "description": "runs a command",
            "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn side_effect_class(
        &self,
        _: &protocore::ports::drive::CallCx,
    ) -> Result<Option<String>, protocore::ports::PortError> {
        Ok(Some("sandbox".to_owned()))
    }
    fn invoke<'a>(
        &'a self,
        _: &protocore::ports::drive::CallCx,
        _: protocore::ports::contract::ToolContext,
        _: Map<String, Value>,
    ) -> protocore::ports::PortFuture<'a, protocore::contracts::types::ToolResult> {
        protocore::ports::ready(Ok(protocore::contracts::types::ToolResult::new("", "ran")))
    }
}

/// `int_<hex>` / `op_<hex>` / `res_<hex>` as zeros of the same shape, as
/// the generator writes the ids the core mints at random.
fn zeros(minted: &Value) -> Value {
    let minted = minted.as_str().unwrap();
    let (prefix, digits) = minted.split_once('_').unwrap();
    Value::from(format!("{prefix}_{}", "0".repeat(digits.len())))
}

fn stable(snapshot: &mut Value) {
    if let Some(interrupts) = snapshot["pending_interrupts"].as_array_mut() {
        for interrupt in interrupts {
            interrupt["interrupt_id"] = zeros(&interrupt["interrupt_id"]);
        }
    }
    if let Some(intents) = snapshot["open_intents"].as_array_mut() {
        for intent in intents {
            intent["operation_id"] = zeros(&intent["operation_id"]);
            let reserved: Vec<Value> = intent["reserved_result_ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(zeros)
                .collect();
            intent["reserved_result_ids"] = Value::Array(reserved);
        }
    }
}

/// A provider whose stream raises `RuntimeError` with the case's message.
struct Raises(String);

impl protocore::ports::llm::LlmProvider for Raises {
    fn stream_with_tools<'a>(
        &'a self,
        _: &protocore::ports::drive::CallCx,
        _: protocore::contracts::llm::LLMRequest,
    ) -> protocore::ports::PortFuture<'a, protocore::ports::llm::ProviderStream> {
        protocore::ports::ready(Err(protocore::ports::PortError::exception(
            [
                "builtins.RuntimeError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            self.0.clone(),
        )))
    }
    fn complete_structured<'a>(
        &'a self,
        _: &protocore::ports::drive::CallCx,
        _: protocore::contracts::llm::LLMRequest,
        _: Map<String, Value>,
    ) -> protocore::ports::PortFuture<'a, protocore::contracts::llm::LLMResponse> {
        protocore::ports::native(std::future::pending())
    }
    fn complete_text<'a>(
        &'a self,
        _: &protocore::ports::drive::CallCx,
        _: protocore::contracts::llm::LLMRequest,
    ) -> protocore::ports::PortFuture<'a, protocore::contracts::llm::LLMResponse> {
        protocore::ports::native(std::future::pending())
    }
    fn count_tokens(
        &self,
        _: &protocore::ports::drive::CallCx,
        text: &str,
        _: Option<&str>,
    ) -> Result<i64, protocore::ports::PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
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

/// The created_at the generator stamps on messages a turn made.
fn mask_created_at(snapshot: &mut Value) {
    let created = Value::from(CREATED);
    for message in snapshot["history"].as_array_mut().unwrap() {
        message["created_at"] = created.clone();
    }
}

const CREATED: &str = "2026-01-02T03:04:05.123456Z";

async fn run_case(case: &Map<String, Value>) -> Result<Value, TurnError> {
    let actions: Vec<String> = case
        .get("actions")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(s).collect())
        .unwrap_or_default();
    let llm = InMemoryLLMProvider::new();
    let (engine, clock) = build(case, &llm);
    let mut turned = false;
    for action in &actions {
        match action.as_str() {
            "admit" => {
                let _ = engine.admit(Some(message(case))).unwrap();
            }
            "stop" => engine.stop(),
            "rearm" => engine.rearm().unwrap(),
            "turn" => {
                if case.contains_key("provider_raises") {
                    // The provider raises on its own; nothing to queue.
                } else if let Some(script) = case.get("script").and_then(Value::as_array) {
                    llm.queue_scripted_stream(
                        script
                            .iter()
                            .map(|e| LLMStreamEvent::from_json(e.clone()).unwrap())
                            .collect(),
                    );
                } else {
                    llm.queue_response(case["reply"].as_str().unwrap(), StopReason::EndTurn, 0, 0);
                }
                let admitted = engine.admit(Some(message(case))).unwrap();
                let (mut pull, task) = harness::start(&engine, admitted);
                let _ = harness::collect(&mut pull).await;
                task.await.unwrap()?;
                turned = true;
            }
            "reserve" => {
                let config = engine.config();
                for entry in case["reserve"].as_array().unwrap() {
                    let record = protocore::runtime::intent::commit_intent(
                        entry[0].as_str().unwrap(),
                        entry[1].as_str().unwrap(),
                        &config.rc,
                        &entry[2],
                        protocore::runtime::intent::RESERVED,
                        &config.tool_roles,
                    );
                    engine.with_state_host(|s| s.open_intents.push(record));
                }
            }
            "set" => {
                for (key, value) in case["set"].as_object().unwrap() {
                    set_field(&engine, key, value);
                }
            }
            "records" => set_records(&engine, case["records"].as_object().unwrap()),
            other => panic!("action {other}"),
        }
    }
    later(case, &clock);
    let mut native = Value::Object(snapshot(&engine)?);
    // The engine's seam (with its history cache, warmed by the turn's own
    // snapshots) answers the same.
    let mut seamed = engine.seams().snapshot.clone().unwrap().snapshot(&engine)?;
    // The shared form the turn persists (its history dumped when read)
    // materializes to the same payload, byte for byte.
    let (drive, _pull) = protocore::ports::drive::NativeDrive::open();
    let cx = engine.call_cx(drive, protocore::ports::drive::DriveId::next());
    let shared = engine
        .seams()
        .snapshot
        .clone()
        .unwrap()
        .snapshot_shared(&cx, &engine)?;
    assert!(
        shared.is_deferred(),
        "the engine's snapshot defers its history"
    );
    let mut materialized = Value::Object(shared.materialize());
    if turned {
        mask_created_at(&mut seamed);
        mask_created_at(&mut native);
        mask_created_at(&mut materialized);
    }
    for payload in [&mut native, &mut seamed, &mut materialized] {
        stable(payload);
    }
    assert_eq!(native, seamed, "the cached snapshot is the uncached one");
    assert_eq!(
        python_compact_json(&native),
        python_compact_json(&materialized),
        "the shared snapshot materializes to the whole one"
    );
    Ok(native)
}

/// `setattr(engine, f"_{key}", value)` of the generator's `set` action.
fn set_field(engine: &QueryEngine, key: &str, value: &Value) {
    use protocore::runtime::query::terminal::SelfVerifyState;
    match key {
        "terminal_candidate" => engine
            .slots()
            .with_unwitnessed(|s: &mut SelfVerifyState| s.candidate = value.as_object().cloned()),
        "terminal_candidate_reveto_used" => {
            engine.slots().with_unwitnessed(|s: &mut SelfVerifyState| {
                s.candidate_reveto_used = value.as_bool().unwrap()
            })
        }
        "pre_dispatch_terminal_verify_used" => {
            engine.slots().with_unwitnessed(|s: &mut SelfVerifyState| {
                s.pre_dispatch_used = value.as_bool().unwrap()
            })
        }
        "live_thinking_enabled" => {
            engine.with_state_host(|s| s.live_thinking_enabled = value.as_bool())
        }
        other => panic!("field {other} not mapped"),
    }
}

/// `setattr(engine, key, [Record(**row) ...])` of the generator's
/// `records` action: the run's continuity records, as the crate's types.
fn set_records(engine: &QueryEngine, records: &serde_json::Map<String, Value>) {
    use protocore::runtime::lanes::Lane;
    use protocore::runtime::permission_widen::CommandGrant;
    use protocore::runtime::rules_activation::RuleFile;
    use protocore::runtime::telemetry::Span;
    use protocore::runtime::usage_ledger::UsageRow;
    let rows = |key: &str| -> Vec<serde_json::Map<String, Value>> {
        records[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row.as_object().unwrap().clone())
            .collect()
    };
    let text =
        |row: &serde_json::Map<String, Value>, key: &str| row[key].as_str().unwrap().to_owned();
    engine.with_state_host(|s| {
        s.active_rule_paths = records["active_rule_paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().to_owned())
            .collect();
        s.discovered_rules = rows("discovered_rules")
            .iter()
            .map(|r| RuleFile {
                path: text(r, "path"),
                body: text(r, "body"),
                origin: text(r, "origin"),
            })
            .collect();
        s.session_grants = rows("session_grants")
            .iter()
            .map(|r| CommandGrant::new(text(r, "kind"), text(r, "value")).into())
            .collect();
        s.profile_audit = rows("profile_audit");
        s.spans = rows("spans")
            .iter()
            .map(|r| Span {
                name: text(r, "name"),
                attributes: r["attributes"].as_object().unwrap().clone(),
            })
            .collect();
        s.usage_rows = rows("usage_rows")
            .iter()
            .map(|r| UsageRow {
                seq: r["seq"].as_i64().unwrap(),
                kind: text(r, "kind"),
                run_id: text(r, "run_id"),
                operation_id: r["operation_id"].as_str().map(str::to_owned),
                input_tokens: r["input_tokens"].as_i64().unwrap(),
                output_tokens: r["output_tokens"].as_i64().unwrap(),
                success: r["success"].as_bool().unwrap(),
            })
            .collect();
        s.lanes = rows("lanes")
            .iter()
            .map(|r| Lane {
                lane_id: text(r, "lane_id"),
                cursor: r["cursor"].as_i64().unwrap(),
                model: text(r, "model"),
                toolset: r["toolset"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_str().unwrap().to_owned())
                    .collect(),
                locked_by: r["locked_by"].as_str().map(str::to_owned),
                diverged: r["diverged"].as_bool().unwrap(),
            })
            .collect();
    });
}

/// Every case: the same payload as the pin, byte for byte.
#[tokio::test]
async fn the_native_snapshot_is_the_pins_byte_for_byte() {
    let mut failures = Vec::new();
    for case in cases() {
        let native = run_case(&case).await.unwrap();
        let (n, p) = (
            python_compact_json(&native),
            python_compact_json(&case["snapshot"]),
        );
        if n != p {
            let diff: Vec<String> = native
                .as_object()
                .unwrap()
                .iter()
                .filter(|(k, v)| case["snapshot"].get(k.as_str()) != Some(v))
                .map(|(k, v)| format!("{k}: native {v} pin {}", case["snapshot"][k.as_str()]))
                .collect();
            failures.push(format!("{}: {diff:?}", case["name"]));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(
        cases().len(),
        17,
        "every case of the golden file is compared"
    );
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

/// A repeated snapshot reuses the dump of the unchanged prefix only: an
/// append, a replaced message, a shortened history and a replaced history
/// all come out as an uncached dump does.
#[test]
fn the_history_cache_follows_every_change() {
    use protocore::contracts::types::MessageRole;
    use protocore::runtime::query_engine::snapshot::HistoryJsonCache;
    let case = case("history_long");
    let llm = InMemoryLLMProvider::new();
    let (engine, _) = build(&case, &llm);
    let cache = HistoryJsonCache::default();
    let fresh = |h: &HistorySnapshot| h.iter().map(ContractModel::to_json).collect::<Vec<_>>();
    let mut h = engine.history();
    assert_eq!(cache.dump(&h), fresh(&h));
    assert_eq!(cache.dump(&h), fresh(&h));
    h.push(Message::text_message(MessageRole::User, "appended"));
    assert_eq!(cache.dump(&h), fresh(&h));
    let mut replaced = HistorySnapshot::new();
    for (i, m) in h.iter().enumerate() {
        if i == 7 {
            replaced.push(Message::text_message(
                MessageRole::Assistant,
                "changed in the middle",
            ));
        } else {
            replaced.push(h.get_shared(i).unwrap().clone());
        }
        let _ = m;
    }
    assert_eq!(cache.dump(&replaced), fresh(&replaced));
    let mut short = HistorySnapshot::new();
    for i in 0..5 {
        short.push(replaced.get_shared(i).unwrap().clone());
    }
    assert_eq!(cache.dump(&short), fresh(&short));
    let empty = HistorySnapshot::new();
    assert_eq!(cache.dump(&empty), fresh(&empty));
    assert_eq!(cache.dump(&h), fresh(&h));
}

/// The reasoning-cut counter is the engine's, not a constant: the pin
/// writes `self._reasoning_length_cut_count` (`query_engine.py:3352`) so a
/// resumed run does not get its recovery budget back.
#[tokio::test]
async fn the_reasoning_cut_count_is_read_from_the_state() {
    let llm = InMemoryLLMProvider::new();
    let (engine, _clock) = build(&case("fresh"), &llm);
    engine.with_state_host(|s| s.reasoning_length_cut_count = 2);
    let native = snapshot(&engine).unwrap();
    assert_eq!(native["reasoning_length_cut_count"], Value::from(2));
}
