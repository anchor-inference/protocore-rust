// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `build_tool_surface` and the functions around it over an engine: the
//! order of the surface, what is held back, the discovered tools after the
//! base, the seed and the decision kept for the run.

#[path = "integration/harness.rs"]
pub mod harness;

use std::collections::BTreeSet;
use std::sync::Arc;

use protocore::exec::lock::{Level, LevelLock};

use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::types::{Message, ToolDefinition};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{GroupDeclaration, Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::context::manager::ContextManager;
use protocore::runtime::query_engine::{QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_deferral::{
    DeferralSlots, DeferralState, SurfaceEngine, build_tool_surface, ensure_tool_deferral,
    seed_tool_groups, tool_catalogue_block, tools_loaded_this_step,
};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value};

struct FakeTool {
    name: String,
    group: Option<String>,
    discovers: bool,
    always: bool,
}

impl Tool for FakeTool {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.name.clone())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(serde_json::json!({
            "name": self.name,
            "description": format!("{} tool", self.name),
            "parameters": {"type": "object", "properties": {}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        _: protocore::ports::contract::ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, protocore::ports::contract::ToolResult> {
        ready(Err(PortError::exception(
            ["builtins.NotImplementedError"],
            "unused",
        )))
    }
    fn tool_group(&self, _: &CallCx) -> Result<Option<String>, PortError> {
        Ok(self.group.clone())
    }
    fn discovers_tools(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.discovers)
    }
    fn always_loaded(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.always)
    }
}

struct Fixture {
    engine: QueryEngine,
    registry: Arc<ToolRegistry>,
    manager: Arc<ContextManager>,
    state: LevelLock<(DeferralState, DeferralSlots)>,
    cx: CallCx,
    _pull: Box<dyn std::any::Any>,
}

impl SurfaceEngine for Fixture {
    fn config(&self) -> Arc<QueryEngineConfig> {
        self.engine.config()
    }
    fn tools(&self) -> Arc<dyn ToolRegistryPort> {
        self.registry.clone()
    }
    fn context_manager(&self) -> Arc<ContextManager> {
        self.manager.clone()
    }
    fn effective_tool_policy(&self, _: &CallCx) -> Result<ToolVisibilityPolicy, PortError> {
        // The engine folds the discovered tools into `pinned`.
        let mut policy = self.engine.effective_tool_policy();
        policy.pinned.extend(self.manager.discovered_tool_names());
        Ok(policy)
    }
    fn effective_subagent_tool_allowlist(&self) -> Option<Vec<String>> {
        self.engine.effective_subagent_tool_allowlist()
    }
    fn latest_user_message(&self) -> Option<Message> {
        self.engine.latest_user_message().map(|m| (*m).clone())
    }
    fn with_deferral<R>(&self, f: impl FnOnce(&mut DeferralState, &mut DeferralSlots) -> R) -> R {
        self.state.with(|(state, slots)| f(state, slots))
    }
}

fn fixture(
    tools: &[(&str, Option<&str>, bool)],
    configure: impl FnOnce(&mut QueryEngineConfig),
) -> Fixture {
    let registry = Arc::new(ToolRegistry::new(LexiconChoice::Off, None));
    let ports = Ports::new(
        Arc::new(InMemoryLLMProvider::new()),
        registry.clone(),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    configure(&mut config);
    let engine = QueryEngine::new(config, ports).unwrap();
    let (drive, pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    for (name, group, discovers) in tools {
        registry
            .register(
                &cx,
                Arc::new(FakeTool {
                    name: (*name).to_owned(),
                    group: group.map(str::to_owned),
                    discovers: *discovers,
                    always: false,
                }),
            )
            .unwrap();
    }
    let config = engine.config();
    let manager = Arc::new(ContextManager::new(
        config.rc.clone(),
        Arc::new(InMemoryBlobStore::new()),
        None,
        None,
        config.tool_roles.clone(),
    ));
    let mark = engine.with_state_host(|s| s.deferral.tool_rules_mark.clone());
    Fixture {
        engine,
        registry,
        manager,
        state: LevelLock::new(
            Level::Cell,
            (
                DeferralState {
                    tool_rules_mark: mark,
                    ..DeferralState::default()
                },
                DeferralSlots::default(),
            ),
        ),
        cx,
        _pull: Box::new(pull),
    }
}

fn names(surface: &[ToolDefinition]) -> Vec<&str> {
    surface.iter().map(|d| d.name.as_str()).collect()
}

#[test]
fn the_base_surface_is_the_registrys_in_name_order() {
    let f = fixture(&[("Zeta", None, false), ("Alpha", None, false)], |_| {});
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    assert_eq!(names(&surface), ["Alpha", "Zeta"]);
    assert_eq!(tool_catalogue_block(&f), "");
}

#[test]
fn the_discovery_tool_is_left_off_while_everything_is_on_the_surface() {
    let f = fixture(
        &[("Alpha", None, false), ("ToolSearch", None, true)],
        |_| {},
    );
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    assert_eq!(names(&surface), ["Alpha"]);
}

#[test]
fn a_discovery_tool_the_host_pinned_stays() {
    let f = fixture(&[("Alpha", None, false), ("ToolSearch", None, true)], |c| {
        c.tool_visibility_policy.pinned.insert("ToolSearch".into());
    });
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    assert_eq!(names(&surface), ["Alpha", "ToolSearch"]);
}

#[test]
fn a_loaded_tool_follows_the_base_in_discovery_order() {
    let f = fixture(
        &[
            ("Alpha", None, false),
            ("Bravo", None, false),
            ("Charlie", None, false),
        ],
        |c| {
            c.tool_visibility_policy.visible = ["Alpha".to_owned()].into();
        },
    );
    f.manager.discover_tool("Charlie", "");
    f.manager.discover_tool("Bravo", "");
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    assert_eq!(names(&surface), ["Alpha", "Charlie", "Bravo"]);
}

#[test]
fn a_loaded_tool_the_policy_blocks_is_not_advertised() {
    let f = fixture(&[("Alpha", None, false), ("Bravo", None, false)], |c| {
        c.tool_visibility_policy.visible = ["Alpha".to_owned()].into();
        c.tool_visibility_policy.blocked = ["Bravo".to_owned()].into();
    });
    f.manager.discover_tool("Bravo", "");
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    assert_eq!(names(&surface), ["Alpha"]);
}

#[test]
fn the_advertised_limit_keeps_the_most_recently_used_loaded_entries() {
    let f = fixture(
        &[
            ("Base", None, false),
            ("L1", None, false),
            ("L2", None, false),
            ("L3", None, false),
        ],
        |c| {
            c.tool_visibility_policy.visible = ["Base".to_owned()].into();
            c.rc = Arc::new(
                c.rc.with_update(
                    serde_json::json!({"max_advertised_tools": 3})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap(),
            );
        },
    );
    for name in ["L1", "L2", "L3"] {
        f.manager.discover_tool(name, "");
    }
    f.manager.note_tool_used("L2");
    f.manager.note_tool_used("L1");
    // Room for two: the two used last, L1 and L2, in discovery order.
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    assert_eq!(names(&surface), ["Base", "L1", "L2"]);
}

#[test]
fn a_group_loaded_whole_is_carried_whole_or_not_at_all() {
    let f = fixture(
        &[
            ("Base", None, false),
            ("G_a", Some("g"), false),
            ("G_b", Some("g"), false),
            ("Solo", None, false),
        ],
        |c| {
            c.tool_visibility_policy.visible = ["Base".to_owned()].into();
            c.rc = Arc::new(
                c.rc.with_update(
                    serde_json::json!({"max_advertised_tools": 3})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap(),
            );
        },
    );
    f.manager.discover_tool("G_a", "g");
    f.manager.discover_tool("G_b", "g");
    f.manager.discover_tool("Solo", "");
    // Room for two; the group is older than Solo but fits whole after it:
    // Solo (newest) takes one, the group of two no longer fits.
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    assert_eq!(names(&surface), ["Base", "Solo"]);
}

#[test]
fn the_decision_is_kept_until_the_catalogue_changes() {
    let f = fixture(
        &[("Alpha", None, false), ("ToolSearch", None, true)],
        |_| {},
    );
    let first = ensure_tool_deferral(&f, &f.cx, None).unwrap();
    assert!(first.deferred_groups.is_empty());
    f.with_deferral(|state, _| state.tool_deferral.as_mut().unwrap().catalogue = "marker".into());
    // Same key: the kept decision, marker and all.
    assert_eq!(
        ensure_tool_deferral(&f, &f.cx, None).unwrap().catalogue,
        "marker"
    );
    f.registry
        .register(
            &f.cx,
            Arc::new(FakeTool {
                name: "Bravo".into(),
                group: None,
                discovers: false,
                always: false,
            }),
        )
        .unwrap();
    // A new tool changes the key: decided again.
    assert_eq!(ensure_tool_deferral(&f, &f.cx, None).unwrap().catalogue, "");
}

#[test]
fn a_declared_group_over_the_count_limit_is_held_back_and_named() {
    let f = fixture(
        &[
            ("Base", None, false),
            ("ToolSearch", None, true),
            ("Srv_a", None, false),
            ("Srv_b", None, false),
        ],
        |c| {
            c.rc = Arc::new(
                c.rc.with_update(
                    serde_json::json!({"max_advertised_tools": 2})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap(),
            );
        },
    );
    let mut group = GroupDeclaration::new("srv", "A server");
    group.prefix = Some("Srv_".into());
    f.registry.declare_group(&f.cx, group).unwrap();
    let surface = build_tool_surface(&f, &f.cx).unwrap();
    let held = tool_catalogue_block(&f);
    assert!(held.contains("srv"), "{held}");
    assert!(!names(&surface).contains(&"Srv_a"));
    assert!(names(&surface).contains(&"Base"));
    assert!(names(&surface).contains(&"ToolSearch"));
}

#[test]
fn a_seeded_group_loads_whole_once_and_only_what_dispatch_admits() {
    let f = fixture(
        &[
            ("Base", None, false),
            ("Srv_a", None, false),
            ("Srv_b", None, false),
            ("Srv_c", None, false),
        ],
        |c| {
            c.tool_visibility_policy.blocked = ["Srv_c".to_owned()].into();
        },
    );
    let mut group = GroupDeclaration::new("Srv", "A server");
    group.prefix = Some("Srv_".into());
    f.registry.declare_group(&f.cx, group).unwrap();
    f.with_deferral(|state, _| state.pending_seed_tool_groups = vec!["SRV".into(), "srv".into()]);
    seed_tool_groups(&f, &f.cx).unwrap();
    let loaded: BTreeSet<String> = f.manager.discovered_tool_names().into_iter().collect();
    assert_eq!(loaded, ["Srv_a".to_owned(), "Srv_b".to_owned()].into());
    assert_eq!(
        f.manager
            .discovered_tool_groups()
            .get("Srv_a")
            .map(String::as_str),
        Some("Srv")
    );
    f.with_deferral(|state, _| {
        assert!(state.pending_seed_tool_groups.is_empty());
        assert_eq!(state.seeded_tool_names, ["Srv_a", "Srv_b"]);
    });
    // A second call finds nothing to do.
    seed_tool_groups(&f, &f.cx).unwrap();
}

#[test]
fn tools_loaded_after_the_request_was_built_are_the_next_ones() {
    let f = fixture(
        &[
            ("Alpha", None, false),
            ("Bravo", None, false),
            ("Charlie", None, false),
        ],
        |c| {
            c.tool_visibility_policy.visible = ["Alpha".to_owned()].into();
        },
    );
    // No request built yet: nothing to carry.
    assert!(tools_loaded_this_step(&f, &f.cx).unwrap().is_empty());
    f.with_deferral(|_, slots| {
        slots.advertised_tool_names = Some(["Alpha".to_owned()].into());
    });
    f.manager.discover_tool("Bravo", "");
    let loaded = tools_loaded_this_step(&f, &f.cx).unwrap();
    assert_eq!(loaded, ["Bravo".to_owned()].into());
}

#[test]
fn the_crates_engine_builds_its_surface_with_the_deferral_in_its_state() {
    let f = fixture(
        &[
            ("Base", None, false),
            ("ToolSearch", None, true),
            ("Srv_a", None, false),
            ("Srv_b", None, false),
            ("Srv_c", None, false),
        ],
        |c| {
            c.rc = Arc::new(
                c.rc.with_update(
                    serde_json::json!({"max_advertised_tools": 3})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap(),
            );
        },
    );
    let mut group = GroupDeclaration::new("srv", "A server");
    group.prefix = Some("Srv_".into());
    f.registry.declare_group(&f.cx, group).unwrap();
    // The engine itself: its registry, its manager, its state.
    let engine = &f.engine;
    let surface = build_tool_surface(engine, &f.cx).unwrap();
    assert!(!names(&surface).contains(&"Srv_a"));
    assert!(tool_catalogue_block(engine).contains("srv"));
    // The decision is where the snapshot reads it.
    let held =
        engine.with_state_host(|s| s.deferral.tool_deferral.clone().unwrap().deferred_groups);
    assert_eq!(held, ["srv"]);
    // A tool loaded through the engine's manager follows the base.
    engine.context_manager().discover_tool("Srv_b", "srv");
    let surface = build_tool_surface(engine, &f.cx).unwrap();
    assert_eq!(names(&surface).last().copied(), Some("Srv_b"));
}

mod announcing {
    use super::*;
    use protocore::contracts::types::ToolCall;
    use protocore::runtime::tool_deferral::{
        calls_held_for_rules, hold_call_for_rules, observe_dispatched_tool, seed_group_events,
    };
    use protocore::runtime::tool_dispatch::DispatchOutcome;

    fn call(id: &str, name: &str) -> ToolCall {
        serde_json::from_value(serde_json::json!({"id": id, "name": name, "arguments": {}}))
            .unwrap()
    }

    /// A group `srv` with rules, three tools, and a discovery tool.
    fn ruled() -> Fixture {
        let f = fixture(
            &[
                ("Base", None, false),
                ("ToolSearch", None, true),
                ("Srv_a", None, false),
                ("Srv_b", None, false),
            ],
            |_| {},
        );
        let mut group = GroupDeclaration::new("srv", "A server");
        group.prefix = Some("Srv_".into());
        group.instructions = "Ask before you write.".into();
        f.registry.declare_group(&f.cx, group).unwrap();
        f.with_deferral(|_, slots| {
            slots.advertised_tool_names = Some(["Base".to_owned(), "ToolSearch".to_owned()].into());
        });
        f
    }

    fn payload(event: &protocore::runtime::events::envelope::TurnEvent) -> serde_json::Value {
        serde_json::Value::Object(event.payload.clone())
    }

    #[test]
    fn a_discovery_result_loads_what_it_names_and_announces_it() {
        let f = ruled();
        let mut outcome = DispatchOutcome::new(call("c1", "ToolSearch"), true, "ok", false);
        outcome.metadata = Some(
            serde_json::json!({
                "protocore.tools_loaded": ["Srv_a", "Srv_b", "Nope"],
                "protocore.tool_groups_loaded": ["srv"],
                "protocore.tool_group_rules": ["srv"],
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let events = observe_dispatched_tool(&f, &f.cx, "ToolSearch", "c1", &outcome).unwrap();
        let kinds: Vec<_> = events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["tool_discovered", "tool_group_loaded"]);
        assert_eq!(
            payload(&events[0])["loaded_tool_names"],
            serde_json::json!(["Srv_a", "Srv_b"])
        );
        assert_eq!(payload(&events[1])["via"], "group");
        assert_eq!(f.manager.discovered_tool_names(), ["Srv_a", "Srv_b"]);
        f.with_deferral(|state, _| assert!(state.tool_group_rules_given.contains("srv")));
    }

    #[test]
    fn an_errored_discovery_result_loads_nothing() {
        let f = ruled();
        let mut outcome = DispatchOutcome::new(call("c1", "ToolSearch"), false, "no", true);
        outcome.metadata = Some(
            serde_json::json!({"protocore.tools_loaded": ["Srv_a"]})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert!(
            observe_dispatched_tool(&f, &f.cx, "ToolSearch", "c1", &outcome)
                .unwrap()
                .is_empty()
        );
        assert!(f.manager.discovered_tool_names().is_empty());
    }

    #[test]
    fn a_call_of_an_unadvertised_tool_loads_it_for_the_next_call() {
        let f = ruled();
        let outcome = DispatchOutcome::new(call("c2", "Srv_a"), true, "done", false);
        let events = observe_dispatched_tool(&f, &f.cx, "Srv_a", "c2", &outcome).unwrap();
        let kinds: Vec<_> = events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["tool_unadvertised_call", "tool_group_loaded"]);
        assert_eq!(payload(&events[0])["executed"], true);
        assert_eq!(payload(&events[0])["loaded"], true);
        assert_eq!(payload(&events[1])["via"], "direct_call");
        // An advertised tool is not announced.
        let outcome = DispatchOutcome::new(call("c3", "Base"), true, "done", false);
        assert!(
            observe_dispatched_tool(&f, &f.cx, "Base", "c3", &outcome)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_blind_call_of_a_ruled_group_is_held_and_answered_with_the_rules() {
        let f = ruled();
        let calls = [
            call("c1", "Srv_a"),
            call("c2", "Base"),
            call("c3", "Missing"),
        ];
        let held = calls_held_for_rules(&f, &f.cx, &calls).unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held["c1"], "srv");
        let (answer, events) = hold_call_for_rules(&f, &f.cx, &calls[0], "srv").unwrap();
        assert!(answer.contains("Ask before you write."), "{answer}");
        assert!(answer.contains("Srv_a is loaded now"), "{answer}");
        assert!(answer.contains("Srv_b"), "{answer}");
        assert_eq!(events[0].kind.as_str(), "tool_unadvertised_call");
        assert_eq!(payload(&events[0])["executed"], false);
        assert_eq!(f.manager.discovered_tool_names(), ["Srv_a", "Srv_b"]);
        // The rules are given now: the same call is no longer held.
        assert!(calls_held_for_rules(&f, &f.cx, &calls).unwrap().is_empty());
        // Nothing is held before a request was built.
        let g = ruled();
        g.with_deferral(|_, slots| slots.advertised_tool_names = None);
        assert!(calls_held_for_rules(&g, &g.cx, &calls).unwrap().is_empty());
    }

    #[test]
    fn the_seed_is_announced_once_by_group() {
        let f = ruled();
        f.with_deferral(|state, _| state.pending_seed_tool_groups = vec!["srv".into()]);
        seed_tool_groups(&f, &f.cx).unwrap();
        let events = seed_group_events(&f, &f.cx).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(payload(&events[0])["via"], "seed");
        assert_eq!(
            payload(&events[0])["tools"],
            serde_json::json!(["Srv_a", "Srv_b"])
        );
        assert!(seed_group_events(&f, &f.cx).unwrap().is_empty());
    }
}
