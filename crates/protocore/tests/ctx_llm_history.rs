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
use protocore::contracts::types::{ContractModel, Message, MessageRole, StopReason};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::compact_checkpoint::CompactCheckpoint;
use protocore::runtime::events::types::EventType;
use protocore::runtime::query::request::{
    llm_history, repair_outbound_tool_pairing, repair_outbound_tool_pairing_with,
};
use protocore::runtime::query_engine::QueryEngine;
use protocore::tests_support::adapters::RecordedCall;
use serde_json::{Map, Value};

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
    configured(harness::rig().engine, case)
}

/// `engine` configured as the case's.
fn configured(engine: QueryEngine, case: &Value) -> QueryEngine {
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
        engine.with_state_host(|s| {
            s.compact_checkpoint =
                Some(protocore::runtime::compact_checkpoint::SharedCheckpoint::new(checkpoint))
        });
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
            let placeholder = engine
                .prompt_text(&cx, "tool_result_pairing_repair", Map::new())
                .unwrap();
            let repaired = repair_outbound_tool_pairing(built.view.clone(), &placeholder);
            let checkpoint = !case["checkpoint"].is_null();
            let got: Vec<Value> = repaired
                .iter()
                .map(|m| {
                    let mut dumped = m.to_json();
                    let built_here = !built.view.iter().any(|v| Arc::ptr_eq(v, m));
                    let summary = checkpoint && Arc::ptr_eq(m, &built.view[0]);
                    if (built_here && m.role == MessageRole::Tool) || summary {
                        dumped["created_at"] = Value::Null;
                    }
                    dumped
                })
                .collect();
            let want = step["repaired"].as_array().unwrap();
            assert_eq!(
                got.len(),
                want.len(),
                "{name} step {index}: repaired length"
            );
            for (i, (g, w)) in got.iter().zip(want).enumerate() {
                assert_eq!(
                    serde_json::to_string(g).unwrap(),
                    serde_json::to_string(w).unwrap(),
                    "{name} step {index}: repaired message {i}"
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

/// The session's next run: its first request, made by a native turn over a
/// history that already holds tool rounds, carries after the system message
/// the pin's view as the wire's pairing repair leaves it, and the turn keeps
/// the pin's trim set.
#[tokio::test]
async fn a_native_turn_after_tool_rounds_sends_the_pins_view() {
    let mut turns = 0;
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["case"].as_str().unwrap();
        if !name.starts_with("next_run") {
            continue;
        }
        let step = &case["steps"][0];
        let mut appended = messages(&step["append"]);
        let user = appended.pop().expect("the run's user message");
        assert_eq!(user.role, MessageRole::User, "{name}");
        let rig = harness::rig();
        rig.llm.queue_response("done", StopReason::EndTurn, 1, 1);
        let engine = configured(rig.engine, &case);
        engine.set_history(appended.into_iter().collect());
        let admitted = engine.admit(Some(user)).unwrap();
        let (mut pull, task) = harness::start(&engine, admitted);
        harness::collect(&mut pull).await;
        task.await
            .unwrap()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let calls = rig.llm.calls();
        let RecordedCall::Native(request) = &calls[0] else {
            panic!("{name}: a native request")
        };
        // The repaired view: the tool messages the repair builds are
        // stamped when it runs.
        let sent: Vec<Value> = request
            .messages
            .iter()
            .skip_while(|m| m.role == MessageRole::System)
            .map(|m| {
                let mut dumped = m.to_json();
                if m.role == MessageRole::Tool {
                    dumped["created_at"] = Value::Null;
                }
                dumped
            })
            .collect();
        let want = step["repaired"].as_array().unwrap();
        assert_eq!(sent.len(), want.len(), "{name}: request length");
        for (i, (g, w)) in sent.iter().zip(want).enumerate() {
            assert_eq!(
                serde_json::to_string(g).unwrap(),
                serde_json::to_string(w).unwrap(),
                "{name}: request message {i}"
            );
        }
        assert_eq!(
            engine.trimmed_tool_result_ids(),
            strings(&step["trimmed"]),
            "{name}: trimmed"
        );
        turns += 1;
    }
    assert_eq!(turns, 2);
}

/// The first request of a turn reports the results it evicted, once and
/// before the round opens (`query.py:2637-2642`), with the pin's ids.
#[tokio::test]
async fn a_native_turn_reports_the_evicted_results_before_the_round() {
    let case: Value = GOLDEN
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|c| c["case"] == "eviction")
        .unwrap();
    let rig = harness::rig();
    rig.llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let engine = configured(rig.engine, &case);
    engine.set_history(messages(&case["steps"][0]["append"]).into_iter().collect());
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "go on")))
        .unwrap();
    let (mut pull, task) = harness::start(&engine, admitted);
    let events = harness::collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let evicted: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == EventType::ToolResultEvicted)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(evicted.len(), 1, "{:?}", harness::kinds(&events));
    let at = evicted[0];
    assert_eq!(
        events[at].payload["tool_call_ids"],
        case["steps"][0]["evicted"]
    );
    let start = events
        .iter()
        .position(|e| e.kind == EventType::MessageStart)
        .expect("a message start");
    assert!(at < start, "{:?}", harness::kinds(&events));
}

/// The view and the repair over a long history against the reference's
/// (`cargo test --release -p protocore --test ctx_llm_history -- --ignored
/// --nocapture`; the reference's figure comes from the same history built in
/// Python).
#[test]
#[ignore = "a measurement"]
fn view_and_repair_timing() {
    use protocore::contracts::types::{ContentBlock, TextBlock, ToolResultBlock, ToolUseBlock};
    for (label, rc) in [
        ("defaults", serde_json::json!({})),
        (
            "all passes",
            serde_json::json!({
                "tool_result_stale_trim_enabled": true,
                "tool_result_split_enabled": true,
                "result_eviction_enabled": true,
            }),
        ),
    ] {
        for rounds in [500usize, 1500] {
            let mut history = HistorySnapshot::new();
            history.push(Message::text_message(MessageRole::User, "start"));
            for i in 0..rounds {
                let id = format!("c{i}");
                history.push(Message::new(
                    MessageRole::Assistant,
                    vec![
                        ContentBlock::Text(TextBlock::new(format!("step {i}"))),
                        ContentBlock::ToolUse(ToolUseBlock {
                            tool_call_id: id.clone(),
                            name: if i % 2 == 0 { "Read" } else { "Bash" }.into(),
                            arguments_json: format!("{{\"path\": \"f{i}.txt\"}}"),
                        }),
                    ],
                ));
                history.push(Message::new(
                    MessageRole::Tool,
                    vec![ContentBlock::ToolResult(ToolResultBlock::new(
                        id,
                        format!("Source: f{i}\n{}", "line of text\n".repeat(150)),
                    ))],
                ));
            }
            let case = serde_json::json!({"rc": rc, "roles": null, "checkpoint": null,
                "pinned": [], "trimmed": []});
            let engine = engine_for(&case);
            engine.set_history(history.clone());
            let (drive, _pull) = NativeDrive::open();
            let cx = engine.call_cx(drive, DriveId::next());
            let placeholder = engine
                .prompt_text(&cx, "tool_result_pairing_repair", Map::new())
                .unwrap();
            let mut times = Vec::new();
            for _ in 0..21 {
                let start = std::time::Instant::now();
                let built = llm_history(&engine, &cx, &history).unwrap();
                let repaired = repair_outbound_tool_pairing(built.view, &placeholder);
                times.push(start.elapsed().as_secs_f64() * 1e3);
                assert!(repaired.len() > rounds);
            }
            times.sort_by(f64::total_cmp);
            println!(
                "llm_history+repair {label} messages={} median_ms={:.3}",
                history.len(),
                times[times.len() / 2]
            );
        }
    }
}

/// The placeholder asked for lazily: never when every call has its result,
/// once however many calls lack one, and the repaired list is the eager
/// repair's, block for block.
#[test]
fn the_lazy_placeholder_is_asked_for_once_and_only_for_a_missing_result() {
    use protocore::contracts::types::{ContentBlock, ToolResultBlock, ToolUseBlock};
    let call = |id: &str| {
        ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.into(),
            name: "t".into(),
            arguments_json: "{}".into(),
        })
    };
    let result = |id: &str| ContentBlock::ToolResult(ToolResultBlock::new(id, "ok"));
    let shared = |role, blocks| Arc::new(Message::new(role, blocks));
    let paired = vec![
        shared(MessageRole::User, vec![]),
        shared(MessageRole::Assistant, vec![call("a")]),
        shared(MessageRole::Tool, vec![result("a")]),
    ];
    let orphaned = vec![
        shared(MessageRole::Assistant, vec![call("a"), call("b")]),
        shared(MessageRole::Assistant, vec![call("c")]),
        shared(MessageRole::Tool, vec![result("b")]),
    ];
    let blocks = |list: &[Arc<Message>]| {
        list.iter()
            .map(|m| {
                (
                    m.role,
                    serde_json::to_value(&m.content_blocks).expect("blocks"),
                )
            })
            .collect::<Vec<_>>()
    };
    for (list, expected_asks) in [(paired, 0), (orphaned, 1)] {
        let mut asks = 0;
        let lazy = repair_outbound_tool_pairing_with(list.clone(), || {
            asks += 1;
            Ok::<_, std::convert::Infallible>("gone".to_owned())
        })
        .expect("infallible");
        assert_eq!(asks, expected_asks);
        let eager = repair_outbound_tool_pairing(list, "gone");
        assert_eq!(blocks(&lazy), blocks(&eager));
    }
    let failed = repair_outbound_tool_pairing_with(
        vec![shared(MessageRole::Assistant, vec![call("x")])],
        || Err("render failed"),
    );
    assert_eq!(failed.err(), Some("render failed"));
}

/// The repair as it is written in the reference, every message of its
/// output pushed onto a new list: what [`repair_outbound_tool_pairing`]
/// must return, whichever part of its input it hands back uncopied.
fn repair_by_copy(messages: &[Arc<Message>], placeholder: &str) -> Vec<Arc<Message>> {
    use protocore::contracts::types::{ContentBlock, ToolResultBlock};
    use std::collections::{HashMap, HashSet};
    let mut result_block_by_id: HashMap<&str, &ToolResultBlock> = HashMap::new();
    for message in messages {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(result) = block {
                result_block_by_id
                    .entry(result.tool_call_id.as_str())
                    .or_insert(result);
            }
        }
    }
    let mut out: Vec<Arc<Message>> = Vec::new();
    let mut seen_tool_use_ids: HashSet<&str> = HashSet::new();
    let mut emitted_result_ids: HashSet<&str> = HashSet::new();
    for shared in messages {
        if shared.role == MessageRole::Assistant {
            let mut kept_tool_use_ids: Vec<&str> = Vec::new();
            let mut changed = false;
            for block in &shared.content_blocks {
                if let ContentBlock::ToolUse(call) = block {
                    if !seen_tool_use_ids.insert(call.tool_call_id.as_str()) {
                        changed = true;
                        continue;
                    }
                    kept_tool_use_ids.push(call.tool_call_id.as_str());
                }
            }
            if changed {
                let mut seen_here: HashSet<&str> = HashSet::new();
                let blocks: Vec<ContentBlock> = shared
                    .content_blocks
                    .iter()
                    .filter(|block| match block {
                        ContentBlock::ToolUse(call) => {
                            kept_tool_use_ids.contains(&call.tool_call_id.as_str())
                                && seen_here.insert(call.tool_call_id.as_str())
                        }
                        _ => true,
                    })
                    .cloned()
                    .collect();
                if blocks.is_empty() {
                    continue;
                }
                let mut copy = Message::new(shared.role, blocks);
                copy.metadata = shared.metadata.clone();
                out.push(Arc::new(copy));
            } else {
                out.push(Arc::clone(shared));
            }
            for call_id in kept_tool_use_ids {
                if !emitted_result_ids.insert(call_id) {
                    continue;
                }
                let block = match result_block_by_id.get(call_id) {
                    Some(real) => (*real).clone(),
                    None => {
                        let mut synthetic = ToolResultBlock::new(call_id, placeholder);
                        synthetic.is_error = true;
                        synthetic
                    }
                };
                out.push(Arc::new(Message::new(
                    MessageRole::Tool,
                    vec![ContentBlock::ToolResult(block)],
                )));
            }
            continue;
        }
        if !shared
            .content_blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolResult(_)))
        {
            out.push(Arc::clone(shared));
            continue;
        }
        let blocks: Vec<ContentBlock> = shared
            .content_blocks
            .iter()
            .filter(|block| !matches!(block, ContentBlock::ToolResult(_)))
            .cloned()
            .collect();
        if blocks.is_empty() {
            continue;
        }
        let mut copy = Message::new(shared.role, blocks);
        copy.metadata = shared.metadata.clone();
        out.push(Arc::new(copy));
    }
    out
}

/// The repair hands back the list it was given when it changes nothing, and
/// on any list writes what the copying repair writes: the same messages in
/// the same order, the source's own allocations exactly where that one
/// keeps them.
#[test]
fn the_repair_copies_only_a_list_it_changes() {
    use protocore::contracts::types::{ContentBlock, TextBlock, ToolResultBlock, ToolUseBlock};
    // A fixed sequence: every run walks the same lists.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move |bound: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % bound
    };
    let text = |t: &str| ContentBlock::Text(TextBlock::new(t));
    let call = |id: u64| {
        ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: format!("c{id}"),
            name: "t".into(),
            arguments_json: "{}".into(),
        })
    };
    let result = |id: u64| ContentBlock::ToolResult(ToolResultBlock::new(format!("c{id}"), "ok"));
    let where_in = |source: &[Arc<Message>], list: &[Arc<Message>]| -> Vec<Option<usize>> {
        list.iter()
            .map(|m| source.iter().position(|s| Arc::ptr_eq(s, m)))
            .collect()
    };
    let written = |list: &[Arc<Message>]| {
        list.iter()
            .map(|m| {
                (
                    m.role,
                    serde_json::to_value(&m.content_blocks).expect("blocks"),
                    m.metadata.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let mut unchanged = 0;
    let mut cut = 0;
    for case in 0..600 {
        // The first third holds no call and no result: nothing to repair.
        let plain = case < 200;
        let len = next(12) as usize;
        let mut source: Vec<Arc<Message>> = Vec::with_capacity(len);
        for _ in 0..len {
            let role = match next(4) {
                0 => MessageRole::User,
                1 | 2 => MessageRole::Assistant,
                _ => MessageRole::Tool,
            };
            let mut blocks = Vec::new();
            for _ in 0..next(3) {
                blocks.push(match (plain, next(5)) {
                    (true, _) | (false, 0) => text("words"),
                    (false, 1 | 2) => call(next(4)),
                    (false, _) => result(next(5)),
                });
            }
            let mut message = Message::new(role, blocks);
            if next(4) == 0 {
                message.metadata.insert("k".into(), Value::from(next(9)));
            }
            // Now and then the very message that came before, again.
            match (next(8), source.last()) {
                (0, Some(last)) => source.push(Arc::clone(last)),
                _ => source.push(Arc::new(message)),
            }
        }
        let buffer = source.as_ptr();
        let expected = repair_by_copy(&source, "gone");
        let repaired = repair_outbound_tool_pairing(source.clone(), "gone");
        assert_eq!(written(&repaired), written(&expected), "case {case}");
        assert_eq!(
            where_in(&source, &repaired),
            where_in(&source, &expected),
            "case {case}"
        );
        // Handed the list itself: when the output is a prefix of it, that
        // very buffer comes back.
        let prefix = expected.len() <= len
            && expected
                .iter()
                .zip(&source)
                .all(|(written, given)| Arc::ptr_eq(written, given));
        let own = repair_outbound_tool_pairing(source, "gone");
        if prefix {
            assert_eq!(
                own.as_ptr(),
                buffer,
                "case {case}: copied a list left as it was"
            );
            unchanged += usize::from(expected.len() == len);
            cut += usize::from(expected.len() < len);
        }
    }
    assert!(
        unchanged >= 200,
        "the lists with nothing to repair: {unchanged}"
    );
    assert!(cut > 0, "a list the repair only cuts short: {cut}");
}
