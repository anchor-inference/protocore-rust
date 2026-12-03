// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compaction tiers against the reference's answers: the `tiers`,
//! `floor` and `clip_middle` cases of `export/gate/golden/context_core.jsonl`,
//! recorded on the pinned package with a scripted summariser (its reply is a
//! function of the request) and a content-addressed blob store, replayed
//! here over the same scripts as ports.

mod ctx;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use protocore::contracts::llm::{LlmError, LlmErrorKind};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{
    BlobMetadata, ContractModel, Message, MessageRole, StopReason, Timestamp,
};
use protocore::exec::cancel::Detach;
use protocore::exec::clock::TokioTimer;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::drive::PortStream;
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::stores::BlobStore;
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::context::compaction::{
    self as cp, CompactionAttempt, CompactionModel, CompactionState, CompactionStore, FloorOptions,
    FoldOptions, Tier1Options, Tier2Options,
};
use protocore::runtime::context::ledger::{
    Ledger, is_ledger, is_seeded_message, ledger_from_history, ledger_message,
};
use protocore::runtime::result_eviction::tool_names_by_call_id;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/context_core.jsonl"
));

const TENANT: &str = "tenant-a";

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn exception(classes: &[&str], message: &str) -> PortError {
    let mut chain: Vec<String> = classes.iter().map(|c| (*c).to_string()).collect();
    chain.push("builtins.Exception".into());
    chain.push("builtins.BaseException".into());
    PortError::exception(chain, message.to_string())
}

/// The golden's `ScriptedStore`.
struct ScriptedStore {
    blobs: LevelLock<HashMap<String, Vec<u8>>>,
    puts: LevelLock<Vec<Value>>,
}

impl Default for ScriptedStore {
    fn default() -> Self {
        Self {
            blobs: LevelLock::with_default(Level::Cell),
            puts: LevelLock::with_default(Level::Cell),
        }
    }
}

impl BlobStore for ScriptedStore {
    fn put<'a>(
        &'a self,
        _: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata> {
        if tenant_id == "down" {
            return ready(Err(exception(&["builtins.OSError"], "store is down")));
        }
        let sha = sha_hex(&content);
        let reference = format!("{tenant_id}/{sha}");
        let metadata = metadata.unwrap_or_default();
        let put = json!({
            "tenant": tenant_id, "sha256": sha, "size": content.len(),
            "content_type": content_type, "metadata": metadata,
        });
        self.puts.with(|puts| puts.push(put));
        let size = content.len() as i64;
        self.blobs.with(|b| b.insert(reference.clone(), content));
        ready(Ok(BlobMetadata {
            reference,
            tenant_id: tenant_id.to_string(),
            content_type: content_type.to_string(),
            size_bytes: size,
            sha256: sha,
            created_at: Timestamp::now_utc(),
            metadata,
        }))
    }

    fn get<'a>(&'a self, _: &CallCx, _: &str, reference: &str) -> PortFuture<'a, Vec<u8>> {
        let found = self.blobs.with(|b| b.get(reference).cloned());
        match found {
            Some(bytes) if !reference.starts_with("lost/") => ready(Ok(bytes)),
            _ => ready(Err(exception(
                &["builtins.KeyError", "builtins.LookupError"],
                &format!("'{reference}'"),
            ))),
        }
    }

    fn get_stream(
        &self,
        _: &CallCx,
        _: &str,
        _: &str,
    ) -> Result<Box<dyn PortStream<Vec<u8>>>, PortError> {
        unreachable!("compaction does not stream blobs")
    }

    fn head<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, BlobMetadata> {
        unreachable!()
    }

    fn exists<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, bool> {
        unreachable!()
    }

    fn delete<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, bool> {
        unreachable!()
    }

    fn list_prefix<'a>(
        &'a self,
        _: &CallCx,
        _: &str,
        _: &str,
        _: i64,
    ) -> PortFuture<'a, Vec<BlobMetadata>> {
        unreachable!()
    }
}

/// The golden's `scripted_reply`.
fn scripted_reply(text: &str) -> Result<(String, &'static str), PortError> {
    if text.contains("PLEASE_FAIL_TRANSPORT") {
        return Err(exception(&["builtins.RuntimeError"], "connection reset"));
    }
    if text.contains("PLEASE_TOO_LARGE") {
        let kind = LlmErrorKind::ContextWindowExceeded;
        let error = LlmError::context_window_exceeded("summariser window", None, None, None);
        return Err(PortError::exception(kind.class_chain(), error.message));
    }
    if text.contains("PLEASE_TIMEOUT") {
        return Err(exception(
            &["builtins.TimeoutError", "builtins.OSError"],
            "slow",
        ));
    }
    if text.contains("PLEASE_EMPTY") {
        return Ok(("<think>only thoughts</think>".into(), "end_turn"));
    }
    if text.contains("PLEASE_JSON") {
        return Ok((
            r###"{"summary": "## Progress\nRecovered from json."}"###.into(),
            "end_turn",
        ));
    }
    if text.contains("PLEASE_VERBOSE") {
        return Ok((format!("## Progress\n{}", "word ".repeat(4000)), "end_turn"));
    }
    let digest = &sha_hex(text.as_bytes())[..12];
    let lines = text.matches('\n').count();
    if text.contains("PLEASE_TRUNCATE") {
        return Ok((
            format!("## Progress\nHalf of {digest}\n## Facts & values\n- cut he"),
            "max_tokens",
        ));
    }
    if text.contains("PLEASE_UNHEADED") {
        return Ok((format!("Just prose about {digest}."), "end_turn"));
    }
    Ok((
        format!(
            "## Progress\nCondensed {lines} lines ({digest}).\n## Facts & values\n- /srv/app/main.py\n## Open\nNothing."
        ),
        "end_turn",
    ))
}

struct ScriptedLlm {
    calls: LevelLock<Vec<Value>>,
}

impl Default for ScriptedLlm {
    fn default() -> Self {
        Self {
            calls: LevelLock::with_default(Level::Cell),
        }
    }
}

impl LlmProvider for ScriptedLlm {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        unreachable!("compaction does not stream")
    }

    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        unreachable!()
    }

    fn complete_text<'a>(&'a self, _: &CallCx, request: LLMRequest) -> PortFuture<'a, LLMResponse> {
        let user = request.messages.last().unwrap().text();
        let call = json!({
            "model": request.model, "max_tokens": request.max_tokens,
            "temperature": request.temperature, "extra": request.extra,
            "system": request.messages[0].text(),
            "user_sha256": sha_hex(user.as_bytes()),
            "user_head": user.chars().take(120).collect::<String>(),
            "user_chars": user.chars().count(),
        });
        self.calls.with(|c| c.push(call));
        ready(scripted_reply(&user).map(|(text, stop)| LLMResponse {
            message: Message::text_message(MessageRole::Assistant, text),
            stop_reason: stop.parse::<StopReason>().unwrap(),
            usage: Default::default(),
        }))
    }

    fn count_tokens(&self, _: &CallCx, _: &str, _: Option<&str>) -> Result<i64, PortError> {
        unreachable!()
    }
}

struct Spawn;

impl Detach for Spawn {
    fn detach(&self, work: futures::future::BoxFuture<'static, ()>) {
        tokio::spawn(work);
    }
}

fn history_of(value: &Value) -> Vec<Arc<Message>> {
    value
        .as_array()
        .expect("a history")
        .iter()
        .map(|item| Arc::new(Message::from_json(item.clone()).expect("a message of the pin")))
        .collect()
}

fn dump(history: &[Arc<Message>]) -> Value {
    Value::Array(
        history
            .iter()
            .map(|m| {
                let mut v = serde_json::to_value(m.as_ref()).unwrap();
                v.as_object_mut().unwrap().shift_remove("created_at");
                v
            })
            .collect(),
    )
}

fn rc_with(overrides: &Value) -> Arc<LoopConstants> {
    let mut base = serde_json::to_value(LoopConstants::default()).expect("constants dump");
    for (key, value) in overrides.as_object().expect("overrides") {
        base[key] = value.clone();
    }
    Arc::new(serde_json::from_value(base).expect("constants with overrides"))
}

fn role_map(value: &Value) -> ToolRoleMap {
    let roles = value["roles"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, held)| {
            let held: Vec<ToolRole> = held
                .as_array()
                .unwrap()
                .iter()
                .map(|r| ToolRole::from_value(r.as_str().unwrap()).unwrap())
                .collect();
            (name.clone(), held)
        })
        .collect::<Vec<_>>();
    ToolRoleMap::declare(roles, Vec::<(ToolArgumentSlot, Vec<String>)>::new())
}

fn counts(map: &indexmap::IndexMap<String, i64>) -> Value {
    Value::Object(map.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}

fn tier1_json(r: &cp::Tier1Result) -> Value {
    json!({"tokens_freed": r.tokens_freed, "blob_refs_created": r.blob_refs_created,
           "messages_modified": r.messages_modified, "masked_by_age": r.masked_by_age})
}

fn tier2_json(r: &cp::Tier2Result) -> Value {
    json!({"turns_summarised": r.turns_summarised, "tokens_freed": r.tokens_freed,
           "units_attempted": r.units_attempted, "failures": counts(&r.failures),
           "recovered": counts(&r.recovered)})
}

fn tier3_json(r: &cp::Tier3Result) -> Value {
    json!({"spans_folded": r.spans_folded, "messages_folded": r.messages_folded,
           "tokens_freed": r.tokens_freed, "spans_attempted": r.spans_attempted,
           "failures": counts(&r.failures)})
}

fn floor_json(r: &cp::FloorResult) -> Value {
    json!({"messages_dropped": r.messages_dropped, "tokens_freed": r.tokens_freed, "reached": r.reached})
}

fn sorted(set: HashSet<usize>) -> Vec<usize> {
    let mut v: Vec<usize> = set.into_iter().collect();
    v.sort_unstable();
    v
}

fn check(case: &str, what: &str, got: &Value, want: &Value) {
    if got != want {
        let (g, w) = (got.to_string(), want.to_string());
        let at = g
            .chars()
            .zip(w.chars())
            .position(|(a, b)| a != b)
            .unwrap_or(g.len().min(w.len()));
        let from = at.saturating_sub(200);
        panic!(
            "{case}: {what} differs at char {at}\n  crate: …{}\n  pin:   …{}",
            g.chars().skip(from).take(400).collect::<String>(),
            w.chars().skip(from).take(400).collect::<String>()
        );
    }
}

fn names_of(history: &[Arc<Message>]) -> HashMap<String, String> {
    tool_names_by_call_id(history.iter().map(|m| m.as_ref()))
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn tiers_case(case: &str, history: &[Arc<Message>], input: &Value, observed: &Value) {
    let rc = rc_with(&input["rc"]);
    let roles = role_map(&input["roles"]);
    let store = Arc::new(ScriptedStore::default());
    let llm = Arc::new(ScriptedLlm::default());
    let (cx, _drive) = ctx::harness::cx_with(llm.clone(), store.clone());
    let mut work: Vec<Arc<Message>> = history.to_vec();

    let upper = cp::effective_eligible_upper(&work, rc.compaction_keep_recent_turns, None, &rc);
    let units: Vec<Value> = cp::build_summarisation_units(&work, upper, &HashSet::new())
        .into_iter()
        .map(|u| json!([u.anchor_idx, u.indices]))
        .collect();
    check(case, "units", &json!(units), &observed["units"]);
    let spans: Vec<Value> = cp::fold_spans(&work, work.len(), &rc, false, None)
        .into_iter()
        .map(|(a, b)| json!([a, b]))
        .collect();
    check(case, "fold spans", &json!(spans), &observed["fold_spans"]);
    check(
        case,
        "first user",
        &json!(cp::first_user_turn_index(&work)),
        &observed["first_user"],
    );
    check(
        case,
        "operators",
        &json!(cp::operator_turn_indices(&work)),
        &observed["operators"],
    );
    let has_work = json!({
        "tier1": cp::tier1_has_work(&work, &rc, 200, None, None, true).unwrap(),
        "tier2": cp::tier2_has_work(&work, &CompactionState::default(), &rc, &Tier2Options::default()),
        "tier3": cp::tier3_has_work(&work, &rc, &FoldOptions::default()),
        "floor": cp::floor_has_work(&work, &rc, &FloorOptions::default()),
    });
    check(case, "has work", &has_work, &observed["has_work"]);
    check(
        case,
        "removable",
        &json!(sorted(cp::removable_indices(
            &work,
            &rc,
            &FloorOptions::default()
        ))),
        &observed["removable"],
    );
    let render = cp::render_span_for_summary(
        work.iter().map(|m| m.as_ref()),
        &rc,
        &names_of(&work),
        &HashMap::new(),
        400,
    );
    check(case, "render", &json!(render), &observed["render"]);

    let mut ledger = Ledger::default();
    let mut state = CompactionState::default();
    let t1 = cp::run_tier1_truncation(
        &cx,
        &mut work,
        store.as_ref(),
        TENANT,
        &rc,
        200,
        &Tier1Options {
            mask_by_age: true,
            ..Tier1Options::default()
        },
        Some(&mut ledger),
    )
    .await
    .unwrap();
    check(
        case,
        "tier1",
        &tier1_json(&t1),
        &observed["tier1"]["result"],
    );
    check(
        case,
        "tier1 history",
        &dump(&work),
        &observed["tier1"]["history"],
    );

    let recorded: Arc<LevelLock<Vec<String>>> = Arc::new(LevelLock::with_default(Level::Cell));
    let sink = recorded.clone();
    let recorder: cp::RequestRecorder = Arc::new(move |_cx: &CallCx, request: LLMRequest| {
        let text = request.messages.last().unwrap().text();
        sink.with(|r| r.push(text.chars().take(80).collect()));
        ready(Ok(()))
    });
    let model = CompactionModel {
        llm: llm.clone(),
        deadline_for: None,
        model_name: "summariser".into(),
        observability: None,
        record_request: Some(recorder),
        prompts: None,
        timer: Arc::new(TokioTimer::new()),
        detach: Arc::new(Spawn),
    };
    let blobs = CompactionStore {
        blob_store: Some(store.clone()),
        tenant_id: TENANT.into(),
    };
    let t2 = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model,
        &mut state,
        &rc,
        &Tier2Options::default(),
        &blobs,
        Some(&mut ledger),
        &roles,
    )
    .await
    .unwrap();
    check(
        case,
        "tier2",
        &tier2_json(&t2),
        &observed["tier2"]["result"],
    );
    check(
        case,
        "tier2 history",
        &dump(&work),
        &observed["tier2"]["history"],
    );
    let mut summarised: Vec<&String> = state.summarised_turn_ids.iter().collect();
    summarised.sort();
    check(
        case,
        "tier2 state",
        &json!({"summarised": summarised, "failed": counts(&state.failed_anchor_keys)}),
        &observed["tier2"]["state"],
    );
    let quiet = CompactionModel {
        record_request: None,
        ..model.clone()
    };
    let t2b = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &quiet,
        &mut state,
        &rc,
        &Tier2Options {
            retry_failed_units: true,
            ..Tier2Options::default()
        },
        &blobs,
        None,
        &ToolRoleMap::default(),
    )
    .await
    .unwrap();
    check(
        case,
        "tier2 retry",
        &json!({"result": tier2_json(&t2b), "failed": counts(&state.failed_anchor_keys)}),
        &observed["tier2_retry"],
    );
    let t3 = cp::run_tier3_fold(
        &cx,
        &mut work,
        &quiet,
        &mut state,
        &rc,
        &FoldOptions::default(),
        &blobs,
        Some(&mut ledger),
        &roles,
    )
    .await
    .unwrap();
    check(
        case,
        "tier3",
        &tier3_json(&t3),
        &observed["tier3"]["result"],
    );
    check(
        case,
        "tier3 history",
        &dump(&work),
        &observed["tier3"]["history"],
    );
    let target = cp::estimate_history_tokens(work.iter(), &rc).div_euclid(2);
    let floor = cp::run_floor(
        &cx,
        &mut work,
        &rc,
        target,
        &FloorOptions::default(),
        Some(&mut ledger),
        &roles,
        &blobs,
    )
    .await
    .unwrap();
    check(
        case,
        "floor",
        &json!({"target": target, "result": floor_json(&floor), "history": dump(&work)}),
        &observed["floor"],
    );
    let tokens = cp::place_ledger(&mut work, &ledger, &rc, None);
    check(
        case,
        "ledger",
        &json!({"tokens": tokens, "state": ledger.to_dict(),
                "position": work.iter().position(|m| is_ledger(m)), "length": work.len()}),
        &observed["ledger"],
    );
    let protect = work.len() as i64 - 1;
    let again = cp::place_ledger(&mut work, &ledger, &rc, Some(protect));
    check(
        case,
        "ledger again",
        &json!({"tokens": again, "length": work.len()}),
        &observed["ledger_again"],
    );
    let attempt = CompactionAttempt {
        tier1: Some(t1),
        tier2: Some(t2),
        tier3: Some(t3),
        floor: Some(floor),
        tokens_before: 1,
        tokens_after: 2,
        outcome: "floor".into(),
        trigger_tokens: 3,
        target_tokens: 4,
        ..CompactionAttempt::default()
    };
    check(
        case,
        "payload",
        &Value::Object(cp::compaction_event_payload(&attempt, "threshold")),
        &observed["payload"],
    );
    check(
        case,
        "calls",
        &llm.calls.with(|c| json!(c)),
        &observed["calls"],
    );
    check(
        case,
        "recorded",
        &recorded.with(|r| json!(r)),
        &observed["recorded"],
    );
    check(
        case,
        "puts",
        &store.puts.with(|p| json!(p)),
        &observed["puts"],
    );
}

async fn floor_case(case: &str, history: &[Arc<Message>], input: &Value, observed: &Value) {
    let rc = rc_with(&input["rc"]);
    let store = Arc::new(ScriptedStore::default());
    let (cx, _drive) = ctx::harness::cx_with(Arc::new(ScriptedLlm::default()), store.clone());
    let options = FloorOptions {
        keep_recent_turns: Some(2),
        compact_seeded_history: input["seeded"].as_bool().unwrap(),
        ..FloorOptions::default()
    };
    let mut work = history.to_vec();
    let result = cp::run_floor(
        &cx,
        &mut work,
        &rc,
        input["target"].as_i64().unwrap(),
        &options,
        None,
        &ToolRoleMap::default(),
        &CompactionStore {
            blob_store: Some(store),
            tenant_id: "down".into(),
        },
    )
    .await
    .unwrap();
    check(
        case,
        "floor",
        &json!({"result": floor_json(&result), "history": dump(&work),
                "removable": sorted(cp::removable_indices(history, &rc, &options))}),
        observed,
    );
}

fn idx_set(items: &Value) -> HashSet<usize> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as usize)
        .collect()
}

fn opt_i64(v: &Value) -> Option<i64> {
    v.as_i64()
}

/// The `seeds_first` cases: the seeded-turn selectors, the plan and the four
/// tiers with a routine pass's seeds-first options.
async fn seeds_first_case(case: &str, history: &[Arc<Message>], input: &Value, observed: &Value) {
    let rc = rc_with(&input["rc"]);
    let roles = role_map(&input["roles"]);
    let keep = Some(input["keep"].as_i64().unwrap());
    let budget = opt_i64(&input["budget"]);
    let store = Arc::new(ScriptedStore::default());
    let llm = Arc::new(ScriptedLlm::default());
    let (cx, _drive) = ctx::harness::cx_with(llm.clone(), store.clone());
    let mut work: Vec<Arc<Message>> = history.to_vec();

    let positions = |pred: &dyn Fn(&Message) -> bool| -> Value {
        json!(
            work.iter()
                .enumerate()
                .filter(|(_, m)| pred(m))
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        )
    };
    check(
        case,
        "starts",
        &positions(&cp::is_seeded_turn_start),
        &observed["starts"],
    );
    check(
        case,
        "operator words",
        &positions(&cp::is_operator_words),
        &observed["operator_words"],
    );
    check(
        case,
        "text only",
        &positions(&cp::is_text_only_assistant),
        &observed["text_only"],
    );
    let eligible: Vec<Value> = [false, true]
        .iter()
        .flat_map(|a| {
            [None, Some(0), Some(1)]
                .into_iter()
                .map(move |b| json!([a, b, cp::seeds_eligible(*a, b)]))
        })
        .collect();
    check(case, "eligible", &json!(eligible), &observed["eligible"]);
    let mut protected = Map::new();
    for k in [None, Some(0), Some(1), Some(2), Some(9)] {
        for r in [false, true] {
            let key = format!(
                "{}/{}",
                k.map_or("None".to_string(), |k| k.to_string()),
                if r { "True" } else { "False" }
            );
            protected.insert(key, json!(sorted(cp::seed_protected_indices(&work, r, k))));
        }
    }
    check(
        case,
        "protected",
        &Value::Object(protected),
        &observed["protected"],
    );
    let mut answers = Map::new();
    for k in [None, Some(1), Some(3)] {
        for b in [None, Some(0), Some(40), Some(400)] {
            let key = format!(
                "{}/{}",
                k.map_or("None".to_string(), |k| k.to_string()),
                b.map_or("None".to_string(), |b| b.to_string())
            );
            answers.insert(
                key,
                json!(sorted(cp::seeded_answer_indices(&work, &rc, b, k))),
            );
        }
    }
    check(
        case,
        "answers",
        &Value::Object(answers),
        &observed["answers"],
    );
    let mut spans = Map::new();
    let mut foldable = Map::new();
    for k in [None, Some(0), Some(1), Some(2)] {
        let key = k.map_or("None".to_string(), |k| k.to_string());
        let found: Vec<Value> = cp::fold_spans(&work, work.len(), &rc, false, k)
            .into_iter()
            .map(|(a, b)| json!([a, b]))
            .collect();
        spans.insert(key.clone(), json!(found));
        if matches!(k, None | Some(1)) {
            foldable.insert(
                key,
                json!(sorted(cp::foldable_indices(
                    &work,
                    work.len(),
                    &rc,
                    false,
                    k
                ))),
            );
        }
    }
    check(
        case,
        "fold spans",
        &Value::Object(spans),
        &observed["fold_spans"],
    );
    check(
        case,
        "foldable",
        &Value::Object(foldable),
        &observed["foldable"],
    );
    let mut units = Map::new();
    for k in [None, Some(1), Some(2)] {
        for b in [None, Some(0), Some(200)] {
            let key = format!(
                "{}/{}",
                k.map_or("None".to_string(), |k| k.to_string()),
                b.map_or("None".to_string(), |b| b.to_string())
            );
            let options = FloorOptions {
                keep_recent_turns: Some(2),
                protect_tail_from_index: None,
                compact_seeded_history: false,
                seeds_first_keep_turns: k,
                seeded_answers_budget_tokens: b,
            };
            units.insert(key, json!(cp::floor::floor_units(&work, &rc, &options)));
        }
    }
    check(
        case,
        "floor units",
        &Value::Object(units),
        &observed["floor_units"],
    );
    let mut removable = Map::new();
    for k in [None, Some(1)] {
        for b in [None, Some(100)] {
            let key = format!(
                "{}/{}",
                k.map_or("None".to_string(), |k| k.to_string()),
                b.map_or("None".to_string(), |b| b.to_string())
            );
            let options = FloorOptions {
                seeds_first_keep_turns: k,
                seeded_answers_budget_tokens: b,
                ..FloorOptions::default()
            };
            removable.insert(
                key,
                json!(sorted(cp::removable_indices(&work, &rc, &options))),
            );
        }
    }
    check(
        case,
        "removable",
        &Value::Object(removable),
        &observed["removable"],
    );
    let mut has_work = Map::new();
    for k in [None, Some(0), Some(1), Some(2)] {
        let key = k.map_or("None".to_string(), |k| k.to_string());
        has_work.insert(
            key,
            json!({
                "tier2": cp::tier2_has_work(&work, &CompactionState::default(), &rc,
                    &Tier2Options { seeds_first_keep_turns: k, ..Tier2Options::default() }),
                "tier3": cp::tier3_has_work(&work, &rc,
                    &FoldOptions { seeds_first_keep_turns: k, ..FoldOptions::default() }),
                "floor": cp::floor_has_work(&work, &rc,
                    &FloorOptions { seeds_first_keep_turns: k, ..FloorOptions::default() }),
            }),
        );
    }
    check(
        case,
        "has work",
        &Value::Object(has_work),
        &observed["has_work"],
    );
    let mut planning = work.clone();
    let plan = cp::tier2::plan_tier2(
        &mut planning,
        &CompactionState::default(),
        &rc,
        &Tier2Options {
            seeds_first_keep_turns: keep,
            seeded_answers_budget_tokens: budget,
            ..Tier2Options::default()
        },
    );
    let plan_json = plan.map_or(Value::Null, |plan| {
        json!({
            "synthetic": [plan.synthetic_removed, plan.synthetic_tokens_freed],
            "jobs": plan.jobs.iter().map(|j| json!([
                j.unit.anchor_idx, j.unit.indices, j.anchor_key, j.before_tokens, j.seed_only
            ])).collect::<Vec<_>>(),
        })
    });
    check(case, "plan", &plan_json, &observed["plan"]);
    let expected: Vec<i64> = [0, 100, 1000, 100_000]
        .iter()
        .map(|b| cp::expected_summary_tokens("anchor", *b, &rc))
        .collect();
    check(case, "expected", &json!(expected), &observed["expected"]);

    let mut ledger = Ledger::default();
    let mut state = CompactionState::default();
    let t1 = cp::run_tier1_truncation(
        &cx,
        &mut work,
        store.as_ref(),
        TENANT,
        &rc,
        200,
        &Tier1Options {
            mask_by_age: true,
            ..Tier1Options::default()
        },
        Some(&mut ledger),
    )
    .await
    .unwrap();
    check(
        case,
        "tier1",
        &json!({"result": tier1_json(&t1), "history": dump(&work)}),
        &observed["tier1"],
    );
    let model = CompactionModel {
        llm: llm.clone(),
        deadline_for: None,
        model_name: "summariser".into(),
        observability: None,
        record_request: None,
        prompts: None,
        timer: Arc::new(TokioTimer::new()),
        detach: Arc::new(Spawn),
    };
    let blobs = CompactionStore {
        blob_store: Some(store.clone()),
        tenant_id: TENANT.into(),
    };
    let free = 1.max(cp::estimate_history_tokens(work.iter(), &rc).div_euclid(3));
    let t2 = cp::run_tier2_summarisation(
        &cx,
        &mut work,
        &model,
        &mut state,
        &rc,
        &Tier2Options {
            free_target_tokens: Some(free),
            seeds_first_keep_turns: keep,
            seeded_answers_budget_tokens: budget,
            ..Tier2Options::default()
        },
        &blobs,
        Some(&mut ledger),
        &roles,
    )
    .await
    .unwrap();
    let mut summarised: Vec<&String> = state.summarised_turn_ids.iter().collect();
    summarised.sort();
    check(
        case,
        "tier2",
        &json!({"free": free, "result": tier2_json(&t2), "history": dump(&work),
                "state": {"summarised": summarised, "failed": counts(&state.failed_anchor_keys)}}),
        &observed["tier2"],
    );
    let t3 = cp::run_tier3_fold(
        &cx,
        &mut work,
        &model,
        &mut state,
        &rc,
        &FoldOptions {
            seeds_first_keep_turns: keep,
            ..FoldOptions::default()
        },
        &blobs,
        Some(&mut ledger),
        &roles,
    )
    .await
    .unwrap();
    check(
        case,
        "tier3",
        &json!({"result": tier3_json(&t3), "history": dump(&work)}),
        &observed["tier3"],
    );
    let target = cp::estimate_history_tokens(work.iter(), &rc).div_euclid(2);
    let floor = cp::run_floor(
        &cx,
        &mut work,
        &rc,
        target,
        &FloorOptions {
            seeds_first_keep_turns: keep,
            seeded_answers_budget_tokens: budget,
            ..FloorOptions::default()
        },
        Some(&mut ledger),
        &roles,
        &blobs,
    )
    .await
    .unwrap();
    check(
        case,
        "floor",
        &json!({"target": target, "result": floor_json(&floor), "history": dump(&work)}),
        &observed["floor"],
    );
    let tokens = cp::place_ledger(&mut work, &ledger, &rc, None);
    let placed = work.iter().find(|m| is_ledger(m));
    check(
        case,
        "ledger",
        &json!({"tokens": tokens, "state": ledger.to_dict(),
                "seeded": placed.map(|m| is_seeded_message(m)),
                "text": placed.map(|m| m.text())}),
        &observed["ledger"],
    );
    check(
        case,
        "from history",
        &ledger_from_history(work.iter().map(|m| m.as_ref())).to_dict(),
        &observed["from_history"],
    );
    check(
        case,
        "calls",
        &llm.calls.with(|c| json!(c)),
        &observed["calls"],
    );
    check(
        case,
        "puts",
        &store.puts.with(|p| json!(p)),
        &observed["puts"],
    );
}

/// The `seeded_ledger` cases: the ledger absorbing seeded and own messages, in
/// either order, read back as an earlier run's, merged and rendered.
fn seeded_ledger_case(case: &str, history: &[Arc<Message>], input: &Value, observed: &Value) {
    let roles = role_map(&input["roles"]);
    let absorb = |ledger: &mut Ledger, messages: &[Arc<Message>]| {
        ledger.absorb(
            messages.iter().map(|m| m.as_ref()),
            &roles,
            &cp::is_operator_words,
            &cp::is_compaction_artefact,
            None,
            "blob x",
        );
    };
    let mut ledger = Ledger::default();
    absorb(&mut ledger, history);
    let mut backwards = Ledger::default();
    let reversed: Vec<Arc<Message>> = history.iter().rev().cloned().collect();
    absorb(&mut backwards, &reversed);
    let mut earlier = Ledger::from_dict(&ledger.to_dict());
    earlier.as_earlier_run();
    let mut merged = Ledger::from_dict(&backwards.to_dict());
    merged.merge(&earlier);
    let rc = LoopConstants::default();
    let mut renders = Map::new();
    for budget in [40, 200, 2000] {
        renders.insert(budget.to_string(), json!(ledger.render(&rc, Some(budget))));
    }
    let small = rc_with(&json!({
        "compaction_ledger_seeded_quote_min_tokens": 0,
        "compaction_ledger_seeded_quote_share": 0.5,
    }));
    let message = ledger_message(&ledger, &rc);
    let got = json!({
        "state": ledger.to_dict(),
        "reversed": backwards.to_dict(),
        "earlier": earlier.to_dict(),
        "merged": merged.to_dict(),
        "renders": renders,
        "small_render": ledger.render(&small, Some(300)),
        "message": message.map(|m| json!({"text": m.text(), "metadata": m.metadata})),
        "from_history": ledger_from_history(history.iter().map(|m| m.as_ref())).to_dict(),
    });
    check(case, "seeded ledger", &got, observed);
}

#[tokio::test]
async fn every_tier_case_answers_as_the_pin() {
    let mut last: Vec<Arc<Message>> = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).expect("a case");
        let name = case["case"].as_str().unwrap();
        let kind = case["kind"].as_str().unwrap();
        let input = &case["input"];
        let observed = &case["observed"];
        match kind {
            "tiers" | "floor" => {
                if !input["history"].is_null() {
                    last = history_of(&input["history"]);
                }
                if kind == "tiers" {
                    tiers_case(name, &last, input, observed).await;
                } else {
                    floor_case(name, &last, input, observed).await;
                }
            }
            "seeds_first" | "seeded_ledger" => {
                if !input["history"].is_null() {
                    last = history_of(&input["history"]);
                }
                if kind == "seeds_first" {
                    seeds_first_case(name, &last, input, observed).await;
                } else {
                    seeded_ledger_case(name, &last, input, observed);
                }
            }
            "clip_middle" => {
                let rc = LoopConstants::default();
                let text = input["text"].as_str().unwrap();
                for (cap, want) in observed.as_object().unwrap() {
                    let got = cp::clip_middle(text, cap.parse().unwrap(), &rc);
                    assert_eq!(got, want.as_str().unwrap(), "{name}: cap {cap}");
                }
            }
            _ => {
                if !input["history"].is_null() {
                    last = history_of(&input["history"]);
                }
                continue;
            }
        }
        *seen.entry(kind.to_string()).or_default() += 1;
    }
    assert!(seen.get("tiers").copied().unwrap_or(0) >= 30, "{seen:?}");
    assert!(seen.get("floor").copied().unwrap_or(0) >= 24, "{seen:?}");
    assert!(
        seen.get("seeds_first").copied().unwrap_or(0) >= 32,
        "{seen:?}"
    );
    assert!(
        seen.get("seeded_ledger").copied().unwrap_or(0) >= 8,
        "{seen:?}"
    );
}
