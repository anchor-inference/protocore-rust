// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tool deferral's decisions against the reference's answers.
//!
//! `export/gate/golden/tool_deferral.jsonl` is recorded on the pinned package
//! by `export/gate/golden_cases/tool_deferral.py`; every case is replayed here
//! and every answer compared.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_registry::{ToolGroup, tool_group_of};
use protocore::contracts::types::ToolDefinition;
use protocore::runtime::tool_deferral::{
    DeferralTool, HeldCall, PlanArgs, ToolDeferral, discovery_tool_names, group_load_overflow,
    group_states, held_call_text, plan_tool_deferral, render_tool_catalogue, tool_rules_mark,
    tool_rules_scope,
};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/tool_deferral.jsonl"
));

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("a string").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn constants(value: &Value) -> LoopConstants {
    LoopConstants::from_document(value.as_object().cloned().unwrap_or_default())
        .expect("valid constants")
}

fn tool(value: &Value) -> DeferralTool {
    DeferralTool {
        name: text(&value["name"]).to_owned(),
        own_group: value["own_group"].as_str().map(str::to_owned),
        discovers_tools: value["discovers"].as_bool().unwrap_or(false),
        definition: serde_json::from_value::<ToolDefinition>(value["definition"].clone())
            .expect("a definition"),
    }
}

fn decision(found: &ToolDeferral) -> Value {
    json!({
        "deferred_groups": found.deferred_groups,
        "deferred_names": found.deferred_names.iter().collect::<Vec<_>>(),
        "catalogue": found.catalogue,
        "reasons": found.reasons,
        "group_loads": found.group_loads.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
        "ruled_groups": found.ruled_groups,
    })
}

#[test]
fn every_golden_case_answers_as_the_reference() {
    let cases: Vec<Value> = GOLDEN
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect();
    let mut catalogues: HashMap<String, Vec<DeferralTool>> = HashMap::new();
    let mut group_sets: HashMap<String, Vec<ToolGroup>> = HashMap::new();
    let mut checked: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures: Vec<String> = Vec::new();
    let mut expect = |label: String, got: Value, want: &Value| {
        if &got != want && failures.len() < 20 {
            failures.push(format!("{label}\n  got:  {got}\n  want: {want}"));
        }
    };
    for (index, case) in cases.iter().enumerate() {
        let kind = text(&case["kind"]);
        *checked.entry(kind.to_owned()).or_default() += 1;
        match kind {
            "catalogue" => {
                let tools = case["tools"].as_array().expect("tools").iter().map(tool);
                catalogues.insert(text(&case["name"]).to_owned(), tools.collect());
            }
            "groups" => {
                let groups = serde_json::from_value(case["groups"].clone()).expect("groups");
                group_sets.insert(text(&case["name"]).to_owned(), groups);
            }
            "mark" => {
                let scope = tool_rules_scope(text(&case["tenant"]), case["session"].as_str());
                expect(format!("{index} scope"), json!(scope), &case["scope"]);
                expect(
                    format!("{index} mark"),
                    json!(tool_rules_mark(&scope, text(&case["key"]))),
                    &case["mark"],
                );
            }
            "plan" => {
                let tools = &catalogues[text(&case["catalogue"])];
                let groups = &group_sets[text(&case["groups"])];
                let rc = constants(&case["rc"]);
                let args = &case["args"];
                let protected: BTreeSet<String> = strings(&args["protected"]).into_iter().collect();
                let discovery = discovery_tool_names(tools, &BTreeSet::new());
                expect(
                    format!("{index} discovery"),
                    json!(discovery.iter().collect::<Vec<_>>()),
                    &case["discovery_names"],
                );
                let restored = args.get("restored").map(strings);
                let reasons = args.get("restored_reasons").map(strings);
                let loads: Option<BTreeMap<String, String>> = args
                    .get("loads")
                    .map(|loads| serde_json::from_value(loads.clone()).expect("loads"));
                let loaded = strings(&args["loaded"]);
                let ruled = strings(&args["ruled"]);
                let found = plan_tool_deferral(
                    tools,
                    groups,
                    &rc,
                    &PlanArgs {
                        protected: &protected,
                        discovery_names: &discovery,
                        restored: restored.as_deref(),
                        restored_reasons: reasons.as_deref(),
                        loads: loads.as_ref(),
                        loaded: &loaded,
                        ruled: &ruled,
                        mark: text(&args["mark"]),
                    },
                );
                let label = format!(
                    "{index} plan {} {} {} {}",
                    text(&case["catalogue"]),
                    text(&case["groups"]),
                    text(&case["constants"]),
                    text(&case["arguments"])
                );
                expect(label.clone(), decision(&found), &case["decision"]);
                let loaded_groups: HashSet<String> = strings(&case["loaded_names"])
                    .iter()
                    .filter_map(|name| tools.iter().find(|tool| &tool.name == name))
                    .map(|tool| tool_group_of(&tool.name, tool.own_group.as_deref(), groups))
                    .collect();
                let states: Vec<Value> = group_states(Some(&found), &loaded_groups)
                    .into_iter()
                    .map(|(name, load, state)| json!({"name": name, "load": load, "state": state}))
                    .collect();
                expect(format!("{label} states"), json!(states), &case["states"]);
            }
            "overflow" => {
                let definitions: Vec<ToolDefinition> = catalogues[text(&case["catalogue"])]
                    .iter()
                    .map(|tool| tool.definition.clone())
                    .collect();
                let split = usize::try_from(case["split"].as_u64().expect("split")).unwrap();
                let rc = constants(&case["rc"]);
                expect(
                    format!("{index} overflow"),
                    json!(group_load_overflow(
                        &rc,
                        &definitions[..split],
                        &definitions[split..]
                    )),
                    &case["answer"],
                );
            }
            "render" => {
                let groups = &group_sets[text(&case["groups"])];
                let declared: HashMap<&str, &ToolGroup> = groups
                    .iter()
                    .map(|group| (group.name.as_str(), group))
                    .collect();
                let deferred: BTreeMap<String, Vec<String>> =
                    serde_json::from_value(case["deferred"].clone()).expect("deferred");
                let rules: BTreeMap<String, String> =
                    serde_json::from_value(case["rules"].clone()).expect("rules");
                let found = render_tool_catalogue(
                    &deferred,
                    &declared,
                    text(&case["discovery_tool"]),
                    case["max_listed_names"].as_i64().expect("a limit"),
                    &rules,
                    text(&case["mark"]),
                );
                expect(format!("{index} render"), json!(found), &case["answer"]);
            }
            "held" => {
                let loaded = strings(&case["loaded"]);
                let unloaded = strings(&case["unloaded"]);
                let found = held_call_text(
                    text(&case["name"]),
                    text(&case["group"]),
                    &HeldCall {
                        rules: text(&case["rules"]),
                        signature: text(&case["signature"]),
                        loaded: &loaded,
                        first: case["first"].as_bool().expect("first"),
                        mark: text(&case["mark"]),
                        unloaded: &unloaded,
                        discovery_tool: text(&case["discovery_tool"]),
                    },
                );
                expect(format!("{index} held"), json!(found), &case["answer"]);
            }
            "discovery" => {
                let tools: Vec<DeferralTool> = case["tools"]
                    .as_array()
                    .expect("tools")
                    .iter()
                    .map(|value| DeferralTool {
                        name: text(&value["name"]).to_owned(),
                        own_group: None,
                        discovers_tools: value["discovers"].as_bool().unwrap_or(false),
                        definition: ToolDefinition {
                            name: text(&value["name"]).to_owned(),
                            description: String::new(),
                            parameters: Default::default(),
                            preconditions: None,
                            path_fields: None,
                        },
                    })
                    .collect();
                let declared: BTreeSet<String> = strings(&case["declared"]).into_iter().collect();
                expect(
                    format!("{index} discovery"),
                    json!(
                        discovery_tool_names(&tools, &declared)
                            .iter()
                            .collect::<Vec<_>>()
                    ),
                    &case["answer"],
                );
            }
            other => panic!("unknown case kind {other}"),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        checked["plan"] >= 600 && checked["render"] >= 10,
        "{checked:?}"
    );
}
