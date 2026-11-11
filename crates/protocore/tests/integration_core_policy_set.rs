// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The core policy set of the native turn against the pin's
//! `_CORE_TURN_POLICIES`: every policy of the pin is either built into the
//! native set or refused loudly where the pin's would act, and the policies
//! the native turn used to go without act as the pin's do — the terminal
//! tool seals the run, the per-iteration gate compacts between tool rounds,
//! the answer floor asks once more for an answer nobody can read, and the
//! identical-call count is kept on every round.

#[path = "integration/harness.rs"]
pub mod harness;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use harness::{collect, start};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::turn_policy::TurnCoordinate;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY,
    SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE, SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR, StopReason,
    TERMINAL_TOOL_METADATA_KEY, ToolDefinition, ToolResult,
};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query::policies::{
    NOT_BUILT, PIN_CORE_SET, refuse_not_built, skeleton_core_policies,
};
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig, TurnError};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::runtime::turn_policies::{TURN_POLICY_ORDER, TurnPolicyRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

/// How long a run may take before the test calls it unbounded.
const RUN_DEADLINE: Duration = Duration::from_secs(20);

/// A tool that answers with `size` characters, terminal or not.
struct Sized {
    name: &'static str,
    size: usize,
    terminal: bool,
}

impl Tool for Sized {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.name.to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": self.name,
            "description": format!("{} tool", self.name),
            "parameters": {"type": "object", "properties": {"x": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let seed = arguments
            .get("x")
            .and_then(Value::as_str)
            .unwrap_or("r")
            .to_owned();
        let mut result =
            ToolResult::new(call_id, seed.repeat(self.size.max(1) / seed.len().max(1)));
        if self.terminal {
            result
                .metadata
                .insert(TERMINAL_TOOL_METADATA_KEY.into(), Value::Bool(true));
        }
        ready(Ok(result))
    }
}

fn engine_with(llm: &InMemoryLLMProvider, rc: LoopConstants, tools: Vec<Sized>) -> QueryEngine {
    let registry = Arc::new(ToolRegistry::new(LexiconChoice::Off, None));
    let ports = Ports::new(
        Arc::new(llm.clone()),
        registry.clone(),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    config.rc = Arc::new(rc);
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    for tool in tools {
        registry.register(&cx, Arc::new(tool)).unwrap();
    }
    engine
}

fn read(size: usize) -> Sized {
    Sized {
        name: "Read",
        size,
        terminal: false,
    }
}

fn args(x: &str) -> Map<String, Value> {
    let Value::Object(map) = json!({"x": x}) else {
        unreachable!()
    };
    map
}

fn plain_rc() -> LoopConstants {
    LoopConstants {
        tool_result_stale_trim_enabled: false,
        tool_result_split_enabled: false,
        tool_result_image_keep: None,
        ..LoopConstants::default()
    }
}

async fn run(engine: &QueryEngine, text: &str) -> (Vec<TurnEvent>, Result<(), TurnError>) {
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, text)))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    let events = tokio::time::timeout(RUN_DEADLINE, collect(&mut pull))
        .await
        .expect("the run ends");
    (events, task.await.unwrap())
}

fn reasons(events: &[TurnEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.kind == EventType::StateChanged)
        .filter_map(|e| e.payload.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    snapshot_with(&cx, engine).unwrap()
}

// ---- the set against the pin ------------------------------------------------

/// The names of every policy the native set builds.
fn native_names() -> BTreeSet<String> {
    let llm = InMemoryLLMProvider::new();
    let engine = engine_with(&llm, plain_rc(), Vec::new());
    skeleton_core_policies(&engine)
        .policies()
        .iter()
        .map(|p| p.name().to_owned())
        .collect()
}

/// The pin's set as recorded on the pinned package
/// (`export/gate/golden_cases/core_policy_set.py`).
fn recorded_pin_set() -> Vec<(String, u32, Vec<String>)> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../export/gate/golden/core_policy_set.jsonl"
    );
    std::fs::read_to_string(path)
        .expect("the recorded pin set")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            (
                row["name"].as_str().unwrap().to_owned(),
                u32::try_from(row["line"].as_u64().unwrap()).unwrap(),
                row["coordinates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c.as_str().unwrap().to_owned())
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn the_pin_set_in_the_crate_is_the_one_the_pin_answers() {
    let ours: Vec<(String, u32, Vec<String>)> = PIN_CORE_SET
        .iter()
        .map(|(name, line, coordinates)| {
            let mut coordinates: Vec<String> =
                coordinates.iter().map(|c| c.as_str().to_owned()).collect();
            coordinates.sort();
            ((*name).to_owned(), *line, coordinates)
        })
        .collect();
    let mut ours = ours;
    ours.sort();
    let mut theirs = recorded_pin_set();
    theirs.sort();
    assert_eq!(ours, theirs);
}

#[test]
fn every_policy_of_the_pin_is_built_or_refused_where_it_would_act() {
    let pin: BTreeSet<String> = PIN_CORE_SET
        .iter()
        .map(|(n, _, _)| (*n).to_owned())
        .collect();
    let order: BTreeSet<String> = TURN_POLICY_ORDER.iter().map(|n| (*n).to_owned()).collect();
    assert_eq!(
        pin, order,
        "the pin's set is the core's order, name for name"
    );
    let built = native_names();
    let refused: BTreeSet<String> = NOT_BUILT.iter().map(|n| n.name.to_owned()).collect();
    assert!(
        built.is_disjoint(&refused),
        "built and refused at once: {:?}",
        built.intersection(&refused).collect::<Vec<_>>()
    );
    let covered: BTreeSet<String> = built.union(&refused).cloned().collect();
    assert_eq!(
        covered,
        pin,
        "a policy of the pin with no native counterpart and no refusal: {:?}",
        pin.difference(&covered).collect::<Vec<_>>()
    );
}

#[test]
fn a_built_policy_answers_at_the_pins_coordinates() {
    let llm = InMemoryLLMProvider::new();
    let engine = engine_with(&llm, plain_rc(), Vec::new());
    for policy in skeleton_core_policies(&engine).policies() {
        let (_, _, pin) = PIN_CORE_SET
            .iter()
            .find(|(name, _, _)| *name == policy.name())
            .unwrap();
        let ours: BTreeSet<&str> = policy.coordinates().iter().map(|c| c.as_str()).collect();
        let theirs: BTreeSet<&str> = pin.iter().map(|c| c.as_str()).collect();
        assert_eq!(ours, theirs, "{}", policy.name());
    }
}

#[test]
fn an_armed_forcing_at_the_turn_start_is_refused_without_the_nudge_policy() {
    let llm = InMemoryLLMProvider::new();
    let engine = engine_with(&llm, plain_rc(), Vec::new());
    let set = skeleton_core_policies(&engine);
    refuse_not_built(&engine, &set, TurnCoordinate::TurnStart).unwrap();
    engine.with_state_host(|s| s.per_turn.terminal_call_forced = true);
    match refuse_not_built(&engine, &set, TurnCoordinate::TurnStart) {
        Err(TurnError::Unbuilt { area, what }) => {
            assert_eq!(area, "terminal");
            assert!(what.contains("TerminalNudgePolicy"), "{what}");
        }
        other => panic!("an armed forcing went past: {other:?}"),
    }
    // A host's policy under the name takes the decision over.
    let host = TurnPolicyRegistry::new(
        set.policies()
            .iter()
            .cloned()
            .chain(std::iter::once(nudge_stand_in())),
    )
    .unwrap();
    refuse_not_built(&engine, &host, TurnCoordinate::TurnStart).unwrap();
}

fn nudge_stand_in() -> Arc<dyn protocore::runtime::turn_policies::NativeTurnPolicy> {
    use futures::future::BoxFuture;
    use protocore::contracts::turn_policy::TurnContext;
    use protocore::runtime::turn_policies::{EventSink, NativeTurnPolicy, PolicyResult};
    struct Nudge;
    impl NativeTurnPolicy for Nudge {
        fn name(&self) -> &str {
            "terminal_nudge"
        }
        fn coordinates(&self) -> &[TurnCoordinate] {
            &[TurnCoordinate::TurnStart, TurnCoordinate::FinishNudge]
        }
        fn apply<'a>(
            &'a self,
            _: &'a CallCx,
            _: &'a TurnContext,
            _: &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult> {
            Box::pin(async { Ok(()) })
        }
    }
    Arc::new(Nudge)
}

// ---- the terminal tool seals the run ----------------------------------------

#[tokio::test]
async fn a_terminal_tool_result_completes_the_run_and_pairs_what_it_abandoned() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("toolu_answer".into(), "Answer".into(), args("done")),
            ("toolu_read".into(), "Read".into(), args("a")),
        ],
        "",
    );
    llm.queue_response("should not be called", StopReason::EndTurn, 1, 1);
    let engine = engine_with(
        &llm,
        plain_rc(),
        vec![
            Sized {
                name: "Answer",
                size: 4,
                terminal: true,
            },
            read(4),
        ],
    );
    let (_events, ended) = run(&engine, "go").await;
    ended.unwrap();
    assert_eq!(llm.calls().len(), 1, "no follow-up request");
    assert_eq!(engine.state(), LoopState::Completed);
    // The sibling call the run never got to has a result in the history.
    let answered: BTreeSet<String> = engine
        .history()
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some(r.tool_call_id.clone()),
            _ => None,
        })
        .collect();
    assert!(answered.contains("toolu_read"), "{answered:?}");
}

// ---- compaction between tool rounds -----------------------------------------

fn compaction_rc() -> LoopConstants {
    LoopConstants {
        model_context_window: 8_192,
        compaction_keep_recent_turns: 1,
        ..plain_rc()
    }
}

#[tokio::test]
async fn the_per_iteration_gate_compacts_between_tool_rounds() {
    let llm = InMemoryLLMProvider::new();
    for (n, seed) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
        llm.queue_tool_call_response(&format!("toolu_{n}"), "Read", Some(&args(seed)), "", 0);
    }
    llm.queue_response("finished reading", StopReason::EndTurn, 1, 1);
    let engine = engine_with(&llm, compaction_rc(), vec![read(6_000)]);
    let (events, ended) = run(&engine, "read everything").await;
    ended.unwrap();
    let started: Vec<String> = events
        .iter()
        .filter(|e| e.kind == EventType::CompactionStarted)
        .filter_map(|e| e.payload.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    assert!(
        started
            .iter()
            .any(|r| r.starts_with("proactive_per_iteration")),
        "no per-iteration pass: {started:?}, {:?}",
        reasons(&events)
    );
}

// ---- the answer floor -------------------------------------------------------

#[tokio::test]
async fn a_short_answer_after_work_gets_one_repair_turn_and_the_latch_is_kept() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response("toolu_1", "Read", Some(&args("a")), "", 0);
    llm.queue_response("ok", StopReason::EndTurn, 1, 1);
    llm.queue_response(
        "Here is the full report of what the read returned, with every detail the user asked for.",
        StopReason::EndTurn,
        1,
        1,
    );
    // An answer under the floor (`finalize_prose_gate_min_chars`).
    let rc = LoopConstants {
        finalize_prose_gate_min_chars: 40,
        ..plain_rc()
    };
    let engine = engine_with(&llm, rc, vec![read(8)]);
    let (events, ended) = run(&engine, "read it and report").await;
    ended.unwrap();
    assert_eq!(
        llm.calls().len(),
        3,
        "one repair turn after the short answer"
    );
    assert!(
        reasons(&events)
            .iter()
            .any(|r| r == "finalize_prose_gate_plain_stop_repair"),
        "{:?}",
        reasons(&events)
    );
    assert!(engine.history().iter().any(|m| {
        m.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
            == Some(&Value::from(SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR))
    }));
    assert_eq!(engine.state(), LoopState::Completed);
    // The latch is live state: the snapshot says it was spent and a resume
    // keeps it spent.
    let taken = snapshot_of(&engine);
    assert_eq!(taken["finalize_prose_gate_used"], json!(true));
    let resumed = engine_with(&InMemoryLLMProvider::new(), plain_rc(), vec![read(8)]);
    let (drive, _pull) = NativeDrive::open();
    let cx = resumed.call_cx(drive, DriveId::next());
    resume_from_snapshot(&resumed, &cx, &taken).await.unwrap();
    assert!(resumed.with_state_host(|s| s.finalize_prose_gate_used));
}

// ---- the identical-call count -----------------------------------------------

#[tokio::test]
async fn the_identical_call_count_is_kept_with_the_guard_off() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response("toolu_1", "Read", Some(&args("a")), "", 0);
    llm.queue_tool_call_response("toolu_2", "Read", Some(&args("a")), "", 0);
    llm.queue_response(
        "Both reads returned the same short text, so there is nothing more to add to it.",
        StopReason::EndTurn,
        1,
        1,
    );
    let engine = engine_with(&llm, plain_rc(), vec![read(8)]);
    let (_events, ended) = run(&engine, "read twice").await;
    ended.unwrap();
    let taken = snapshot_of(&engine);
    let counts = taken["identical_tool_counts"].as_object().unwrap();
    assert_eq!(counts.len(), 1, "{counts:?}");
    assert_eq!(counts.values().next(), Some(&json!(2)));
    let resumed = engine_with(&InMemoryLLMProvider::new(), plain_rc(), vec![read(8)]);
    let (drive, _pull) = NativeDrive::open();
    let cx = resumed.call_cx(drive, DriveId::next());
    resume_from_snapshot(&resumed, &cx, &taken).await.unwrap();
    assert_eq!(
        resumed.with_state_host(|s| s.identical_tool_counts.clone()),
        vec![(counts.keys().next().unwrap().clone(), 2)]
    );
}

// ---- an empty answer to a tool result ---------------------------------------

/// `test_the_post_tool_empty_nudge_pair_is_a_nudge`: a model that answers a
/// tool result with nothing is re-driven by the empty-completion guard - a
/// tool result that no terminal tool flagged does not count as the run's
/// answer (`_history_has_terminal_tool_result`, `query.py:7752`).
#[tokio::test]
async fn an_empty_answer_to_a_plain_tool_result_is_redriven() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response("t1", "Read", Some(&args("a")), "", 0);
    llm.queue_response("", StopReason::EndTurn, 1, 1);
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let engine = engine_with(&llm, plain_rc(), vec![read(4)]);
    let (events, ended) = run(&engine, "look").await;
    ended.unwrap();
    assert_eq!(engine.state(), LoopState::Completed);
    assert_eq!(llm.calls().len(), 3, "{:?}", reasons(&events));
    assert!(
        reasons(&events).contains(&"empty_completion_redrive".to_owned()),
        "{:?}",
        reasons(&events)
    );
    let nudges: Vec<MessageRole> = engine
        .history()
        .iter()
        .filter(|m| {
            m.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
                == Some(&Value::from(SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE))
        })
        .map(|m| m.role)
        .collect();
    assert_eq!(nudges.first(), Some(&MessageRole::Assistant), "{nudges:?}");
}
