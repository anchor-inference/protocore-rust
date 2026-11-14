// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The history window against the reference's answers.
//!
//! `export/gate/golden/window.jsonl` is recorded on the pinned package by
//! `export/gate/golden_cases/window.py`. Every case is replayed here on the
//! crate and every answer compared: placements, projections, the stale trim
//! (message by message: the same message, or the reference's dump of the
//! rewritten one), checkpoints, the fence, the entry cap with a recorded
//! blob store, manifest diffs, the persist marker's decisions and the
//! ordered persister's writes.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use futures::FutureExt;
use protocore::contracts::llm::CacheControlType;
use protocore::contracts::observability::RequestManifest;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{Message, MessageRole, ToolCall};
use protocore::exec::lock::{Level, LevelLock};
use protocore::json_utils::Value as PyValue;
use protocore::ports::PortError;
use protocore::ports::engine_view::HistorySnapshot;
use protocore::runtime::history_persist::{
    HistoryDelta, HistoryStore, OrderedHistoryPersister, PersistEngine, PersistMarker,
    history_rewrite, marker_of, persist_history,
};
use protocore::runtime::manifest_diff::{MessageBodies, diff_request_manifests};
use protocore::runtime::tool_dispatch::DispatchOutcome;
use protocore::runtime::untrusted_output::{Render, bundled_render};
use protocore::runtime::{
    compact_checkpoint, prompt_caching, stale_result_trim, tool_result_entry_cap,
    tool_result_split, untrusted_output,
};
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/window.jsonl"
));
const AT: &str = "2026-01-01T00:00:00Z";

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn rc(overrides: &Value) -> LoopConstants {
    LoopConstants::from_document(object(overrides)).expect("valid constants")
}

fn roles(name: &Value) -> ToolRoleMap {
    match name.as_str() {
        None => ToolRoleMap::default(),
        Some("conventional") => {
            let role = |r: &str| ToolRole::from_value(r).expect("a role");
            ToolRoleMap::declare(
                [
                    ("Read".to_string(), vec![role("reads_path")]),
                    ("Write".to_string(), vec![role("writes_path")]),
                    ("Edit".to_string(), vec![role("edits_path")]),
                    ("Grep".to_string(), vec![role("searches_workspace")]),
                    ("Bash".to_string(), vec![role("runs_shell")]),
                ],
                [(
                    ToolArgumentSlot::Path,
                    vec!["path".to_string(), "file_path".to_string()],
                )],
            )
        }
        Some(other) => panic!("unknown role map {other}"),
    }
}

fn message(spec: &Value) -> Message {
    let mut spec = object(spec);
    spec.insert("created_at".into(), Value::from(AT));
    serde_json::from_value(Value::Object(spec)).expect("a message")
}

fn text_message(text: &str) -> Message {
    message(&json!({"role": "user", "content_blocks": [{"kind": "text", "text": text}]}))
}

fn history(specs: &Value) -> HistorySnapshot {
    specs
        .as_array()
        .expect("messages")
        .iter()
        .map(message)
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|v| v.as_str().expect("a string").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn caching(input: &Value) -> Value {
    let roles: Vec<MessageRole> = strings(&input["roles"])
        .iter()
        .map(|r| r.parse().expect("a role"))
        .collect();
    let history: HistorySnapshot = roles
        .iter()
        .map(|r| Message::text_message(*r, "m"))
        .collect();
    let ttl: CacheControlType = input["cache_ttl"].as_str().unwrap().parse().unwrap();
    Value::Array(
        prompt_caching::apply_system_and_3(&history, ttl)
            .into_iter()
            .map(|bp| {
                json!([
                    bp.message_index,
                    bp.cache_control_type.as_str(),
                    bp.rationale
                ])
            })
            .collect(),
    )
}

fn split(input: &Value) -> Value {
    let p = tool_result_split::project_result_content(
        input["content"].as_str().unwrap(),
        &rc(&input["rc"]),
        input["canonical_ref"].as_str(),
    );
    json!([p.content, p.dropped_chars, p.is_shortened()])
}

fn trim(input: &Value) -> Value {
    let history = history(&input["history"]);
    let render: Render<'_> = &bundled_render;
    let pinned: HashSet<String> = strings(&input["pinned"]).into_iter().collect();
    let trimmed: HashSet<String> = strings(&input["trimmed"]).into_iter().collect();
    let (view, sticky) = stale_result_trim::trim_stale_results(
        &history,
        &rc(&input["rc"]),
        render,
        &pinned,
        trimmed,
        &roles(&input["roles"]),
    )
    .expect("the bundled pointer renders");
    let out: Vec<Value> = (0..history.len())
        .map(|i| {
            let (before, after) = (history.get_shared(i).unwrap(), view.get_shared(i).unwrap());
            if Arc::ptr_eq(before, after) {
                Value::Null
            } else {
                serde_json::to_value(&**after).unwrap()
            }
        })
        .collect();
    let sticky: BTreeSet<String> = sticky.into_iter().collect();
    json!({"view": out, "sticky": sticky})
}

fn checkpoint(input: &Value) -> Value {
    let history = history(&input["history"]);
    let enabled = input
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let tracked = vec!["Write".to_string(), "Read".to_string()];
    let ckpt = compact_checkpoint::build_checkpoint(
        &history,
        input["keep"].as_i64().unwrap(),
        input["instructions"].as_str().unwrap(),
        "auto",
        enabled,
        &tracked,
    );
    let ckpt = match ckpt {
        Err(error) => return json!({"error": error.to_string()}),
        Ok(None) => return json!({"checkpoint": null}),
        Ok(Some(ckpt)) => ckpt,
    };
    let view = compact_checkpoint::apply_checkpoint(&history, Some(&ckpt));
    let mut head = object(&serde_json::to_value(&view[0]).unwrap());
    head.remove("created_at");
    let tail: Vec<Value> = (1..view.len())
        .map(|i| {
            let shared = view.get_shared(i).unwrap();
            (0..history.len())
                .find(|j| Arc::ptr_eq(history.get_shared(*j).unwrap(), shared))
                .map_or(Value::Null, Value::from)
        })
        .collect();
    json!({"checkpoint": ckpt.to_dict(), "view_head": head, "view_tail": tail})
}

fn outcome(fields: &Value) -> DispatchOutcome {
    let mut call = ToolCall::new("web_fetch", Map::new());
    call.id = "call_1".into();
    let mut o = DispatchOutcome::new(call, true, fields["content"].as_str().unwrap(), false);
    o.metadata = fields.get("metadata").map(object);
    o.approval_required = fields.get("approval_required").is_some_and(|v| v == true);
    o.ask_user_required = fields.get("ask_user_required").is_some_and(|v| v == true);
    o.canonical_ref = fields
        .get("canonical_ref")
        .and_then(Value::as_str)
        .map(String::from);
    o.canonical_content = fields
        .get("canonical_content")
        .and_then(Value::as_str)
        .map(String::from);
    o
}

fn outcome_dump(o: &DispatchOutcome) -> Value {
    json!({"content": o.content, "canonical_content": o.canonical_content,
           "canonical_ref": o.canonical_ref, "metadata": o.metadata})
}

fn entry_cap(input: &Value) -> Value {
    let o = outcome(&input["outcome"]);
    let rc = rc(&input["rc"]);
    let Some(plan) =
        tool_result_entry_cap::entry_cap_plan(&o, &rc, input["reserve"].as_i64().unwrap())
    else {
        return json!({"result": null, "puts": []});
    };
    let mut puts = Vec::new();
    let reference = match tool_result_entry_cap::blob_put_request(&o) {
        None => o.canonical_ref.clone().unwrap(),
        Some((bytes, metadata)) => {
            use sha2::{Digest, Sha256};
            let digest: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            puts.push(json!({"tenant_id": "t1", "size": bytes.len(),
                             "content_type": tool_result_entry_cap::STORED_CONTENT_TYPE,
                             "metadata": metadata}));
            format!("blob://{}", &digest[..16])
        }
    };
    let cut = tool_result_entry_cap::finish_cap(&o, &plan, &reference, &rc);
    json!({"result": outcome_dump(&cut), "puts": puts})
}

fn manifest(input: &Value) -> Value {
    let previous: RequestManifest = serde_json::from_value(input["previous"].clone()).unwrap();
    let current: RequestManifest = serde_json::from_value(input["current"].clone()).unwrap();
    let side = |name: &str| -> Option<(Vec<u8>, Option<Vec<PyValue>>)> {
        let given = input["bodies"].get(name)?;
        if let Some(text) = given.as_str() {
            return Some((text.as_bytes().to_vec(), None));
        }
        if let Some(bytes) = given.get("bytes") {
            return Some((bytes.as_str().unwrap().as_bytes().to_vec(), None));
        }
        let decoded = protocore::json_utils::loads(&given.to_string().as_str().into()).unwrap();
        let Ok(items) = decoded.into_list() else {
            panic!("a list")
        };
        Some((Vec::new(), Some(items)))
    };
    let (prev, cur) = (side("previous"), side("current"));
    fn bodies(given: &Option<(Vec<u8>, Option<Vec<PyValue>>)>) -> Option<MessageBodies<'_>> {
        given.as_ref().map(|(text, decoded)| match decoded {
            Some(items) => MessageBodies::Decoded(items.clone()),
            None => MessageBodies::Json(text),
        })
    }
    let d = diff_request_manifests(&previous, &current, bodies(&prev), bodies(&cur)).unwrap();
    json!({"changed": d.changed, "prefix_break": d.prefix_break,
           "first_changed_message": d.first_changed_message, "history_known": d.history_known,
           "describe": d.describe()})
}

/// The stand-in engine of the generator, with the reference's marker rules.
#[derive(Default)]
struct EngineData {
    history: HistorySnapshot,
    marker: Option<PersistMarker>,
    epoch: u64,
    state: bool,
}

struct TestEngine(LevelLock<EngineData>);

impl TestEngine {
    fn new() -> Self {
        Self(LevelLock::new(Level::Engine, EngineData::default()))
    }
}

impl PersistEngine for TestEngine {
    fn history(&self) -> HistorySnapshot {
        self.0.with(|d| d.history.clone())
    }
    fn persisted_history_marker(&self) -> Option<PersistMarker> {
        self.0.with(|d| d.marker.clone())
    }
    fn session_state_changed(&self) -> bool {
        self.0.with(|d| d.state)
    }
    fn persisted_history_epoch(&self) -> u64 {
        self.0.with(|d| d.epoch)
    }
    fn note_history_persisted(&self, history: &HistorySnapshot) {
        let marker = marker_of(history);
        self.0.with(|d| d.marker = Some(marker));
    }
    fn note_session_state_persisted(&self) {
        self.0.with(|d| d.state = false);
    }
    fn forget_persisted_history(&self) {
        self.0.with(|d| {
            d.marker = None;
            d.epoch += 1;
        });
    }
}

fn texts(history: &HistorySnapshot) -> Vec<String> {
    history.iter().map(Message::text).collect()
}

fn delta_dump(delta: &HistoryDelta) -> Value {
    json!({"history": texts(&delta.history), "appended": texts(&delta.appended),
           "persisted_through": delta.persisted_through, "rewritten": delta.rewritten,
           "session_state_changed": delta.session_state_changed})
}

struct TestStore<'a> {
    engine: &'a TestEngine,
    kind: String,
    told: LevelLock<Vec<Value>>,
    disown: bool,
}

impl HistoryStore for TestStore<'_> {
    fn has_delta(&self) -> bool {
        self.kind == "delta" || self.kind == "both"
    }
    fn has_full(&self) -> bool {
        self.kind == "full" || self.kind == "both"
    }
    fn persist_history_delta(&self, delta: HistoryDelta) -> Result<(), PortError> {
        self.told.with(|t| t.push(delta_dump(&delta)));
        if self.disown {
            self.engine.forget_persisted_history();
        }
        Ok(())
    }
    fn persist_session_history(&self) -> Result<(), PortError> {
        let full = texts(&self.engine.history());
        self.told.with(|t| t.push(json!({"full": full})));
        if self.disown {
            self.engine.forget_persisted_history();
        }
        Ok(())
    }
}

fn edit(engine: &TestEngine, op: &[Value]) -> bool {
    match op[0].as_str().unwrap() {
        "append" => {
            let m = text_message(op[1].as_str().unwrap());
            engine.0.with(|d| d.history.push(m));
        }
        "replace" => {
            let at = op[1].as_u64().unwrap() as usize;
            let m = Arc::new(text_message(op[2].as_str().unwrap()));
            engine.0.with(|d| {
                d.history = (0..d.history.len())
                    .map(|i| {
                        if i == at {
                            m.clone()
                        } else {
                            d.history.get_shared(i).unwrap().clone()
                        }
                    })
                    .collect();
            });
        }
        "truncate" => {
            let to = op[1].as_u64().unwrap() as usize;
            engine.0.with(|d| {
                d.history = (0..to.min(d.history.len()))
                    .map(|i| d.history.get_shared(i).unwrap().clone())
                    .collect();
            });
        }
        "rebuild" => engine.0.with(|d| {
            d.history = d.history.iter().map(|m| text_message(&m.text())).collect();
        }),
        "state" => engine.0.with(|d| d.state = true),
        "forget" => engine.forget_persisted_history(),
        _ => return false,
    }
    true
}

fn persist(input: &Value) -> Value {
    let engine = TestEngine::new();
    let mut store = TestStore {
        engine: &engine,
        kind: input["store"].as_str().unwrap().to_string(),
        told: LevelLock::new(Level::Cell, Vec::new()),
        disown: false,
    };
    let mut observed = Vec::new();
    for op in input["ops"].as_array().unwrap() {
        let op = op.as_array().unwrap();
        if edit(&engine, op) {
            continue;
        }
        match op[0].as_str().unwrap() {
            "disown" => store.disown = op[1].as_bool().unwrap(),
            "persist" => {
                store.told.with(Vec::clear);
                persist_history(&engine, &store).unwrap();
                observed.push(json!({
                    "told": store.told.with(|t| t.clone()),
                    "marker": engine.persisted_history_marker().map(|m| m.len()),
                    "state": engine.session_state_changed(),
                }));
            }
            other => panic!("unknown op {other}"),
        }
    }
    Value::Array(observed)
}

fn rewrite(input: &Value) -> Value {
    let before: HistorySnapshot = strings(&input["before"])
        .iter()
        .map(|t| text_message(t))
        .collect();
    let after: HistorySnapshot = input["after"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| match x.as_u64() {
            Some(i) => before.get_shared(i as usize).unwrap().clone(),
            None => Arc::new(text_message(x.as_str().unwrap())),
        })
        .collect();
    Value::Object(history_rewrite(&before, &after))
}

fn ordered(input: &Value) -> Value {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async {
        let engine: Arc<TestEngine> = Arc::new(TestEngine::new());
        let calls: Arc<LevelLock<Vec<Value>>> = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
        let failures: Arc<LevelLock<i64>> = Arc::new(LevelLock::new(Level::Cell, 0));
        let (c, f) = (calls.clone(), failures.clone());
        let write: protocore::runtime::history_persist::HistoryWrite =
            Arc::new(move |delta: HistoryDelta| {
                let (c, f) = (c.clone(), f.clone());
                async move {
                    c.with(|calls| {
                        calls.push(
                            json!({"rewritten": delta.rewritten, "history": texts(&delta.history),
                                      "appended": texts(&delta.appended),
                                      "state": delta.session_state_changed}),
                        )
                    });
                    tokio::task::yield_now().await;
                    let fail = f.with(|n| {
                        if *n > 0 {
                            *n -= 1;
                            true
                        } else {
                            false
                        }
                    });
                    if fail {
                        Err(PortError::exception(["RuntimeError"], "the store is down"))
                    } else {
                        Ok(())
                    }
                }
                .boxed()
            });
        let spawn: protocore::runtime::history_persist::Spawn = Arc::new(|job| {
            tokio::task::spawn(job);
        });
        let persister = OrderedHistoryPersister::new(write, spawn);
        struct Store<'a>(&'a Arc<OrderedHistoryPersister>, Arc<TestEngine>);
        impl HistoryStore for Store<'_> {
            fn has_delta(&self) -> bool {
                true
            }
            fn has_full(&self) -> bool {
                true
            }
            fn persist_history_delta(&self, delta: HistoryDelta) -> Result<(), PortError> {
                self.0.persist_history_delta(self.1.clone(), delta);
                Ok(())
            }
            fn persist_session_history(&self) -> Result<(), PortError> {
                self.0.persist_session_history(self.1.clone());
                Ok(())
            }
        }
        let store = Store(&persister, engine.clone());
        let mut observed = Vec::new();
        for op in input["ops"].as_array().unwrap() {
            let op = op.as_array().unwrap();
            if edit(&engine, op) {
                continue;
            }
            match op[0].as_str().unwrap() {
                "fail" => failures.with(|n| *n = op[1].as_i64().unwrap()),
                "persist" => persist_history(&*engine, &store).unwrap(),
                "full" => persister.persist_session_history(engine.clone()),
                "flush" => {
                    let error = persister.flush().await.err().map(|e| e.to_string());
                    observed.push(json!({
                        "calls": calls.with(std::mem::take),
                        "error": error,
                        "behind": persister.behind(),
                        "pending": persister.pending(),
                        "marker": engine.persisted_history_marker().map(|m| m.len()),
                    }));
                }
                other => panic!("unknown op {other}"),
            }
        }
        Value::Array(observed)
    })
}

fn answer(fn_name: &str, input: &Value) -> Value {
    match fn_name {
        "apply_system_and_3" => caching(input),
        "project_result_content" => split(input),
        "trim_stale_results" => trim(input),
        "stale_trim_batch_chars" => {
            json!(stale_result_trim::stale_trim_batch_chars(&rc(&input["rc"])))
        }
        "tracked_tool_names" => json!(compact_checkpoint::tracked_tool_names(
            &rc(&input["rc"]),
            &roles(&input["roles"])
        )),
        "build_checkpoint" => checkpoint(input),
        "checkpoint_from_dict" => Value::Object(
            compact_checkpoint::CompactCheckpoint::from_dict(&object(&input["raw"])).to_dict(),
        ),
        "overflow_should_compact" => json!(compact_checkpoint::overflow_should_compact(
            input["used"].as_i64().unwrap(),
            input["window"].as_i64().unwrap(),
            &rc(&input["rc"])
        )),
        "fence_untrusted_output" => {
            let text = input["text"].as_str().unwrap();
            let tool = input["tool_name"].as_str().unwrap();
            json!([
                untrusted_output::fence_id(text),
                untrusted_output::fence_untrusted_output(text, tool, None).unwrap()
            ])
        }
        "fence_untrusted_result" => {
            let o = outcome(&input["outcome"]);
            match untrusted_output::fence_untrusted_result(&o, None).unwrap() {
                None => Value::Null,
                Some(after) => outcome_dump(&after),
            }
        }
        "cap_fresh_result" => entry_cap(input),
        "diff_request_manifests" => manifest(input),
        "persist_history" => persist(input),
        "history_rewrite" => rewrite(input),
        "ordered_persister" => ordered(input),
        other => panic!("unknown golden function {other}"),
    }
}

#[test]
fn every_window_case_answers_as_the_reference() {
    let mut seen = 0;
    let mut failures = Vec::new();
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).expect("a golden case");
        let name = case["case"].as_str().unwrap();
        let fn_name = case["fn"].as_str().unwrap();
        let mut got = answer(fn_name, &case["input"]);
        let mut want = case["output"].clone();
        if fn_name == "ordered_persister" {
            // `pending` right after a flush is when asyncio ran the task's
            // done-callback (a loop iteration after the task ended); the
            // Rust persister drops a task when it ends. The binding's
            // persister runs on asyncio tasks and keeps the reference's count.
            for item in got
                .as_array_mut()
                .into_iter()
                .chain(want.as_array_mut())
                .flatten()
            {
                item.as_object_mut().unwrap().remove("pending");
            }
        }
        if got != want {
            failures.push(format!("{name}:\n  want {want}\n  got  {got}"));
        }
        seen += 1;
    }
    assert!(seen >= 100, "only {seen} golden cases");
    assert!(
        failures.is_empty(),
        "{} of {seen} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
