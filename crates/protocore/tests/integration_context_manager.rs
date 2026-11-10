// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's own context manager, built as `QueryEngine.__init__` builds
//! it (`query_engine.py:1838-1849`): the config's rc, the blob store, the
//! summariser, the prompt provider and the tool roles, then the host's
//! `discovered_tools` seed cut to the cap. A calibration reaches its rc
//! (`update_rc`, `:4462`) and a re-arm unloads what is over the cap
//! (`:2684`).

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use protocore::contracts::llm::LLMRequest;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::Ports;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::llm::{LlmProvider, Summariser};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::config::{DiscoveredTool, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

fn ports(llm: Arc<dyn LlmProvider>) -> Ports {
    Ports::new(
        llm,
        Arc::new(ToolRegistry::new(LexiconChoice::Off, None)),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    )
}

fn config_with(rc: Map<String, Value>, seed: Vec<DiscoveredTool>) -> QueryEngineConfig {
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    config.rc = Arc::new(LoopConstants::default().with_update(rc).unwrap());
    config.discovered_tools = seed;
    config
}

fn row(value: Value) -> DiscoveredTool {
    DiscoveredTool::Entry(value.as_object().cloned().unwrap())
}

fn same(a: &Arc<dyn LlmProvider>, b: &Arc<dyn LlmProvider>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

#[test]
fn the_manager_reads_the_engines_config_and_ports() {
    let llm: Arc<dyn LlmProvider> = Arc::new(InMemoryLLMProvider::new());
    let config = config_with(Map::new(), Vec::new());
    let rc = config.rc.clone();
    let p = ports(llm.clone());
    let blobs = p.blobs.clone();
    let engine = QueryEngine::new(config, p).unwrap();
    let manager = engine.context_manager();
    assert!(Arc::ptr_eq(&manager.rc(), &rc));
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(manager.blob_store()),
        Arc::as_ptr(&blobs)
    ));
    // No summariser configured: the run's own provider.
    assert!(same(&manager.compaction_llm().unwrap(), &llm));
    assert!(manager.discovered_tool_names().is_empty());
    // The same manager on every read.
    assert!(Arc::ptr_eq(&manager, &engine.context_manager()));
    // No provider in the config: the bundled templates render.
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    let rendered = manager
        .prompts()
        .unwrap()
        .render(&cx, "tool_result_interrupted", None)
        .unwrap();
    assert_eq!(
        rendered,
        engine
            .prompt_text(&cx, "tool_result_interrupted", Map::new())
            .unwrap()
    );
}

#[tokio::test]
async fn the_summariser_is_the_compaction_provider_then_the_ladder() {
    let llm: Arc<dyn LlmProvider> = Arc::new(InMemoryLLMProvider::new());
    let small: Arc<dyn LlmProvider> = Arc::new(InMemoryLLMProvider::new());
    let mut p = ports(llm.clone());
    p.compaction_provider = Some(small.clone());
    let engine = QueryEngine::new(config_with(Map::new(), Vec::new()), p.clone()).unwrap();
    assert!(same(
        &engine.context_manager().compaction_llm().unwrap(),
        &small
    ));

    // With a ladder: a `SummariserLadder` over its rungs, falling back to
    // the run's provider as the drive's ports have it at the call.
    let rung_mem = InMemoryLLMProvider::new();
    rung_mem.queue_response("summary", StopReason::EndTurn, 1, 1);
    let rung: Arc<dyn LlmProvider> = Arc::new(rung_mem.clone());
    p.compaction_providers = Arc::from(vec![Summariser {
        provider: rung.clone(),
        model: "s".into(),
        label: String::new(),
    }]);
    let engine = QueryEngine::new(config_with(Map::new(), Vec::new()), p).unwrap();
    let summariser = engine.context_manager().compaction_llm().unwrap();
    assert!(!same(&summariser, &rung));
    assert!(!same(&summariser, &llm));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    let request = LLMRequest::new("m", vec![Message::text_message(MessageRole::User, "sum")]);

    let answered = summariser.complete_text(&cx, request).await.unwrap();
    assert_eq!(answered.message.text(), "summary");
    assert_eq!(rung_mem.calls().len(), 1);
}

#[test]
fn the_seed_is_loaded_in_order_and_cut_to_the_cap() {
    let mut rc = Map::new();
    rc.insert("pinned_tool_max_count".into(), json!(2));
    let seed = vec![
        DiscoveredTool::Name("Oldest".into()),
        row(json!({"name": "Grouped", "last_used": 7, "group": "g", "called": false})),
        row(json!({"name": "Ticked", "last_used": true})),
        row(json!({"name": ""})),
        row(json!({"last_used": 3})),
    ];
    let engine = QueryEngine::new(
        config_with(rc, seed),
        ports(Arc::new(InMemoryLLMProvider::new())),
    )
    .unwrap();
    let manager = engine.context_manager();
    // "Oldest" was used at tick 1, "Ticked" at 0 (a bool is not a tick):
    // the cap of two keeps "Grouped" (7) and "Oldest" (1).
    assert_eq!(
        manager.discovered_tool_names(),
        vec!["Oldest".to_string(), "Grouped".to_string()]
    );
    let state = manager.discovered_tool_state();
    assert!(state[0].called);
    assert!(!state[1].called);
    assert_eq!(state[1].group.as_deref(), Some("g"));
    assert_eq!(state[1].last_used, 7);
}

#[test]
fn a_calibration_reaches_the_managers_rc() {
    let engine = QueryEngine::new(
        config_with(Map::new(), Vec::new()),
        ports(Arc::new(InMemoryLLMProvider::new())),
    )
    .unwrap();
    engine.set_token_estimate_calibration(1.5, "m");
    assert_eq!(
        engine.context_manager().rc().token_estimate_calibration,
        1.5
    );
    assert!(Arc::ptr_eq(
        &engine.context_manager().rc(),
        &engine.config().rc
    ));
}

#[test]
fn a_rearm_unloads_what_is_over_the_cap() {
    let mut rc = Map::new();
    rc.insert("pinned_tool_max_count".into(), json!(1));
    let engine = QueryEngine::new(
        config_with(rc, Vec::new()),
        ports(Arc::new(InMemoryLLMProvider::new())),
    )
    .unwrap();
    let manager = engine.context_manager();
    manager.discover_tool("A", "");
    manager.discover_tool("B", "");
    assert_eq!(manager.discovered_tool_names().len(), 2);
    engine.transition_to(LoopState::Running).unwrap();
    engine.transition_to(LoopState::Completed).unwrap();
    engine.rearm().unwrap();
    assert_eq!(
        engine.context_manager().discovered_tool_names(),
        vec!["B".to_string()]
    );
}

/// `effective_tool_policy` (`query_engine.py:2475-2513`): the circuit-broken
/// tools join `blocked`, and a discovered tool joins `pinned` only when the
/// host's policy admits it on its own, under the floor and those blocks.
#[test]
fn the_policy_pins_admitted_discovered_tools_and_blocks_broken_ones() {
    let mut config = config_with(Map::new(), Vec::new());
    config.tool_visibility_policy.visible = ["Search".to_string(), "Fetch".to_string()]
        .into_iter()
        .collect();
    let engine = QueryEngine::new(config, ports(Arc::new(InMemoryLLMProvider::new()))).unwrap();
    let manager = engine.context_manager();
    for name in ["Search", "Fetch", "Hidden"] {
        manager.discover_tool(name, "");
    }
    engine.with_state_host(|s| s.circuit_broken_tools.insert("Fetch".to_string()));
    let policy = engine.effective_tool_policy();
    assert!(policy.blocked.contains("Fetch"));
    assert!(policy.pinned.contains("Search"));
    assert!(
        !policy.pinned.contains("Fetch"),
        "a broken tool is not pinned back"
    );
    assert!(
        !policy.pinned.contains("Hidden"),
        "loading is no way past `visible`"
    );
    // The rc floor is still there.
    assert!(policy.forced_pinned.contains("Read"));
}
