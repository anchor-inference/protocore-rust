// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pure functions of the policies area against the reference's answers.
//!
//! `export/gate/golden/policies.jsonl` is recorded on the pinned package by
//! `export/gate/golden_cases/policies.py`. Every case is replayed here on the
//! crate and every answer compared.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::llm::{LLMRequest, ProviderDelta};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::Message;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::PortError;
use protocore::ports::contract::ContextBundle;
use protocore::ports::drive::{CallCx, PortStream};
use protocore::runtime::deadline_clock::{
    DeadlineValue, consumed_deadline_seconds, parse_deadline_seconds, restore_deadline_clock,
};
use protocore::runtime::loop_guard::{
    FingerprintArguments, canonical_tool_fingerprint, identical_tool_should_block,
    inspect_stream_repeat, repeating_tail_cut,
};
use protocore::runtime::loop_strategies::{
    DeepStrategy, PlanRequestSpec, PlanUsage, StrategyEngine, parse_plan_text,
    plan_fallback_instruction, plan_max_tokens, plan_tool_definition, plan_tool_schema,
    record_plan_usage,
};
use protocore::runtime::usage::{TokenUsage, UsageDictError};
use protocore::runtime::usage_ledger::{
    UsageEntry, append_usage, from_seq, refuse_ledger_when_disabled, session_total,
};
use protocore::runtime::{execution_profile, lanes, telemetry};
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/policies.jsonl"
));

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn rc(overrides: Value) -> LoopConstants {
    LoopConstants::from_document(object(&overrides)).expect("valid constants")
}

fn float(x: f64) -> Value {
    json!(x)
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn sorted_strings<'a>(names: impl IntoIterator<Item = &'a String>) -> Value {
    Value::Array(names.into_iter().map(|n| json!(n)).collect())
}

/// A number a case spells as JSON.
fn number(spec: &Value) -> DeadlineValue {
    if let Some(inner) = spec.get("float") {
        return DeadlineValue::Float(match inner.as_str().unwrap() {
            "nan" => f64::NAN,
            "inf" => f64::INFINITY,
            "-inf" => f64::NEG_INFINITY,
            other => panic!("unknown float {other}"),
        });
    }
    if let Some(kind) = spec.get("py") {
        return match kind.as_str().unwrap() {
            "bool" => DeadlineValue::Bool(spec["v"].as_bool().unwrap()),
            _ => DeadlineValue::Other,
        };
    }
    DeadlineValue::from_json(spec)
}

fn deadline_parse(input: &Value) -> Value {
    match parse_deadline_seconds(number(&input["value"]), "f") {
        Ok(value) => json!({"ok": float(value)}),
        Err(error) => json!({"error": "InvalidDeadlineSnapshot", "message": error.to_string()}),
    }
}

fn deadline_restore(input: &Value) -> Value {
    match restore_deadline_clock(
        number(&input["epoch"]),
        number(&input["elapsed"]),
        input["wall"].as_f64().unwrap(),
        input["mono"].as_f64().unwrap(),
    ) {
        Ok(r) => {
            json!({"ok": [float(r.epoch), float(r.monotonic_anchor), float(r.elapsed_seconds)]})
        }
        Err(error) => json!({"error": "InvalidDeadlineSnapshot", "message": error.to_string()}),
    }
}

fn usage_obs(u: &TokenUsage) -> Value {
    json!({"dict": u.to_dict(), "turn_total": u.this_turn_total(), "hit_rate": float(u.this_turn_cache_hit_rate())})
}

fn usage_script(input: &Value) -> Value {
    let mut u = TokenUsage::default();
    let mut seen = vec![usage_obs(&u)];
    for op in input["ops"].as_array().unwrap() {
        let op = op.as_array().unwrap();
        if op[0] == "add" {
            let n = |i: usize| op[i].as_i64().unwrap();
            u.add(n(1), n(2), n(3), n(4));
        } else {
            u.reset_turn();
        }
        seen.push(usage_obs(&u));
    }
    Value::Array(seen)
}

fn usage_error(error: &UsageDictError) -> Value {
    match error {
        UsageDictError::ValueError(m) => json!({"error": "ValueError", "message": m}),
        UsageDictError::TypeError(m) => json!({"error": "TypeError", "message": m}),
    }
}

fn usage_from_dict(input: &Value) -> Value {
    match TokenUsage::from_dict(&object(&input["data"])) {
        Ok(u) => json!({"ok": u.to_dict()}),
        Err(error) => usage_error(&error),
    }
}

fn ledger_script(input: &Value) -> Value {
    if let Some(enabled) = input.get("refuse") {
        return match refuse_ledger_when_disabled(enabled.as_bool().unwrap()) {
            Ok(()) => json!({"ok": null}),
            Err(error) => json!({"error": "ValueError", "message": error.to_string()}),
        };
    }
    let conf = rc(json!({"usage_ledger_enabled": input["enabled"]}));
    let mut rows = Vec::new();
    for op in input["ops"].as_array().unwrap() {
        let op = op.as_array().unwrap();
        rows = append_usage(
            &rows,
            UsageEntry {
                kind: op[0].as_str().unwrap().to_owned(),
                run_id: op[1].as_str().unwrap().to_owned(),
                input_tokens: op[2].as_i64().unwrap(),
                output_tokens: op[3].as_i64().unwrap(),
                success: op[4].as_bool().unwrap(),
                operation_id: op[5].as_str().map(str::to_owned),
            },
            &conf,
        );
    }
    let seqs = |after: i64| -> Value {
        json!(
            from_seq(&rows, after)
                .iter()
                .map(|r| r.seq)
                .collect::<Vec<_>>()
        )
    };
    json!({"rows": rows.iter().map(|r| Value::Object(r.to_dict())).collect::<Vec<_>>(),
           "total": session_total(&rows), "from_0": seqs(0), "from_2": seqs(2), "from_9": seqs(9)})
}

fn lane_state(items: &[lanes::Lane]) -> Value {
    Value::Array(items.iter().map(|l| Value::Object(l.to_dict())).collect())
}

fn lane_error(error: lanes::LaneError) -> Value {
    json!({"error": "ValueError", "message": error.to_string()})
}

fn lane_script(input: &Value) -> Value {
    let conf =
        rc(json!({"lanes_enabled": input["enabled"], "lanes_max_per_session": input["cap"]}));
    let mut current: Vec<lanes::Lane> = Vec::new();
    let mut log = Vec::new();
    for op in input["ops"].as_array().unwrap() {
        let op = op.as_array().unwrap();
        let name = op[0].as_str().unwrap();
        let outcome: Result<(), lanes::LaneError> = match name {
            "create" => lanes::create_lane(
                &current,
                op[1].as_str().unwrap(),
                op[2].as_i64().unwrap(),
                "m",
                &strings(&op[3]),
                &conf,
            )
            .map(|made| current = made),
            "ensure_main" => {
                current = lanes::ensure_main(&current, "gpt", &["x".to_owned()]);
                Ok(())
            }
            "acquire" => lanes::acquire_lane(
                &mut current,
                op[1].as_str().unwrap(),
                op[2].as_str().unwrap(),
            ),
            "release" => {
                lanes::release_lane(
                    &mut current,
                    op[1].as_str().unwrap(),
                    op[2].as_str().unwrap(),
                );
                Ok(())
            }
            "diverge" => {
                lanes::mark_diverged(&mut current, op[1].as_str().unwrap());
                Ok(())
            }
            "lock_raw" => {
                for item in current.iter_mut() {
                    if item.lane_id == op[1].as_str().unwrap() {
                        item.locked_by = Some(op[2].as_str().unwrap().to_owned());
                    }
                }
                Ok(())
            }
            other => panic!("unknown op {other}"),
        };
        log.push(match outcome {
            Ok(()) => json!({"state": lane_state(&current), "blocks": lanes::reviewer_blocks_main(&current)}),
            Err(error) => lane_error(error),
        });
    }
    Value::Array(log)
}

fn telemetry_case(input: &Value) -> Value {
    if let Some(label) = input.get("label") {
        return json!(telemetry::is_prometheus_safe_label(label.as_str().unwrap()));
    }
    let conf = rc(json!({"telemetry_spans_enabled": input["enabled"]}));
    let attributes = object(&json!({"run_id": "r1", "n": 3}));
    match telemetry::start_span(input["name"].as_str().unwrap(), &conf, attributes) {
        Err(error) => json!({"error": "ValueError", "message": error.to_string()}),
        Ok(span) => {
            // `mark_recovery` marks the span in place, so both answers carry the mark.
            let marked = telemetry::mark_recovery(span, "i-1");
            let dump = marked
                .as_ref()
                .map_or(Value::Null, |s| Value::Object(s.to_dict()));
            json!({"span": dump.clone(), "marked": dump})
        }
    }
}

fn guard_cut(input: &Value) -> Value {
    let (kept, stripped) = repeating_tail_cut(
        input["buffer"].as_str().unwrap(),
        input["min_chars"].as_i64().unwrap(),
        input["window"].as_i64().unwrap(),
    );
    json!([kept, stripped])
}

fn guard_inspect(input: &Value) -> Value {
    let conf = rc(json!({"loop_guard_enabled": input["enabled"]}));
    let (t, r, hit) = inspect_stream_repeat(
        input["text"].as_str().unwrap(),
        input["reasoning"].as_str().unwrap(),
        &conf,
    );
    let hit = hit.map_or(Value::Null, |h| {
        json!([
            h.kind.as_str(),
            h.nudge_index,
            h.stripped_chars,
            h.fingerprint
        ])
    });
    json!([t, r, hit])
}

fn guard_fingerprint(input: &Value) -> Value {
    let name = input["name"].as_str().unwrap();
    let args = match &input["args"] {
        Value::String(text) => FingerprintArguments::Str(text.as_str().into()),
        other => FingerprintArguments::Value(protocore::json_utils::Value::from_serde(other)),
    };
    json!(canonical_tool_fingerprint(name, &args).unwrap())
}

fn guard_block(input: &Value) -> Value {
    let conf = rc(json!({"loop_guard_enabled": input["enabled"],
                         "loop_guard_identical_tool_limit": input["limit"]}));
    let counts: BTreeMap<String, i64> = object(&input["counts"])
        .into_iter()
        .map(|(k, v)| (k, v.as_i64().unwrap()))
        .collect();
    json!(identical_tool_should_block("t:{}", &counts, &conf))
}

fn role_map(name: &str) -> ToolRoleMap {
    let role = |r: &str| ToolRole::from_value(r).expect("a role");
    match name {
        "none" => ToolRoleMap::default(),
        "conventional" => ToolRoleMap::declare(
            [
                ("Read".to_owned(), vec![role("reads_path")]),
                ("Write".to_owned(), vec![role("writes_path")]),
                ("Bash".to_owned(), vec![role("runs_shell")]),
                ("Plan".to_owned(), vec![role("records_plan")]),
                ("Edit".to_owned(), vec![role("edits_path")]),
            ],
            [(ToolArgumentSlot::Path, vec!["path".to_owned()])],
        ),
        other => panic!("unknown role map {other}"),
    }
}

fn execution_profile_case(input: &Value) -> Value {
    if let Some(raw) = input.get("csv") {
        return sorted_strings(&execution_profile::parse_csv_names(raw.as_str().unwrap()));
    }
    let [vis, blk, pin, forced] = [0, 1, 2, 3].map(|i| strings(&input["policy"][i]));
    let policy = ToolVisibilityPolicy {
        visible: vis.into_iter().collect(),
        blocked: blk.into_iter().collect(),
        pinned: pin.into_iter().collect(),
        forced_pinned: forced.into_iter().collect(),
    };
    let conf = rc(json!({"execution_profile_plan_enabled": input["enabled"],
                         "execution_profile_plan_tools": input["tools"]}));
    let roles = role_map(input["roles"].as_str().unwrap());
    let profile = input["profile"].as_str().unwrap();
    let got = execution_profile::apply_execution_profile(&policy, profile, &conf, &roles);
    let forbids = ["Read", "Write", "Plan", "Zed"]
        .map(|n| execution_profile::plan_forbids(n, profile, &conf));
    json!({"visible": sorted_strings(&got.visible), "blocked": sorted_strings(&got.blocked),
           "pinned": sorted_strings(&got.pinned), "forced_pinned": sorted_strings(&got.forced_pinned),
           "write_class": sorted_strings(&execution_profile::write_class(&roles)),
           "forbids": forbids})
}

fn names_of(input: &Value) -> Vec<String> {
    strings(&input["names"])
}

fn plan_schema(input: &Value) -> Value {
    let (names, summary) = (names_of(input), input["summary"].as_bool().unwrap());
    if input.get("definition").is_some() {
        return serde_json::to_value(plan_tool_definition(&names, summary)).unwrap();
    }
    plan_tool_schema(&names, summary)
}

fn validated(input: &Value) -> Value {
    let raw = input["raw"].as_object();
    DeepStrategy::validated_plan_args(raw, &names_of(input), input["summary"].as_bool().unwrap())
        .map_or(Value::Null, Value::Object)
}

fn parse_plan(input: &Value) -> Value {
    parse_plan_text(input["text"].as_str().unwrap())
        .unwrap()
        .map_or(Value::Null, Value::Object)
}

fn max_tokens(input: &Value) -> Value {
    let conf = rc(json!({"model_context_window": input["window"],
                         "llm_output_max_tokens_ratio": input["ratio"]}));
    json!(plan_max_tokens(&conf, input["budgets"].as_i64()))
}

/// The engine a plan-call test records on.
struct Recorder {
    rc: Arc<LoopConstants>,
    log: LevelLock<Vec<Value>>,
    history: LevelLock<Vec<Message>>,
    stash: LevelLock<Option<String>>,
}

impl Recorder {
    fn new() -> Self {
        Self {
            rc: Arc::new(LoopConstants::default()),
            log: LevelLock::new(Level::Cell, Vec::new()),
            history: LevelLock::new(Level::Cell, Vec::new()),
            stash: LevelLock::new(Level::Cell, None),
        }
    }
}

impl StrategyEngine for Recorder {
    fn rc(&self) -> Arc<LoopConstants> {
        self.rc.clone()
    }
    fn run_id(&self) -> String {
        "run".to_owned()
    }
    fn tenant_id(&self) -> String {
        "ten".to_owned()
    }
    fn turn_id(&self) -> Result<String, PortError> {
        Ok("turn-9".to_owned())
    }
    fn new_tool_call_id(&self) -> String {
        "call-1".to_owned()
    }
    fn append_history(&self, message: Message) -> Result<(), PortError> {
        self.history.with(|h| h.push(message));
        Ok(())
    }
    fn surface_names(&self, _: &ContextBundle) -> Vec<String> {
        unimplemented!()
    }
    fn context_max_tokens(&self, _: &ContextBundle) -> Option<i64> {
        unimplemented!()
    }
    fn plan_messages(&self, _: &CallCx, _: &ContextBundle) -> Result<Vec<Message>, PortError> {
        unimplemented!()
    }
    fn build_plan_request(&self, _: PlanRequestSpec) -> Result<LLMRequest, PortError> {
        unimplemented!()
    }
    fn manifest_request<'a>(
        &'a self,
        _: &'a CallCx,
        _: &'a LLMRequest,
        _: &'static str,
    ) -> BoxFuture<'a, Result<(), PortError>> {
        unimplemented!()
    }
    fn open_plan_stream<'a>(
        &'a self,
        _: &'a CallCx,
        _: LLMRequest,
    ) -> BoxFuture<'a, Result<Box<dyn PortStream<ProviderDelta> + 'a>, PortError>> {
        unimplemented!()
    }
    fn charge_plan_usage(&self, usage: PlanUsage) -> Result<(), PortError> {
        self.log.with(|log| {
            log.push(json!(["add", {"input_tokens": usage.input_tokens, "output_tokens": usage.output_tokens,
                "cache_read_tokens": usage.cache_read_tokens, "cache_creation_tokens": usage.cache_creation_tokens}]));
            log.push(json!(["charge", usage.input_tokens, usage.output_tokens]));
            log.push(json!(["observe", {"tenant_id": "ten", "cache_read_tokens": usage.cache_read_tokens,
                "prompt_tokens": usage.input_tokens, "cache_breakpoint_count": 0}]));
        });
        Ok(())
    }
    fn stash_plan_reasoning(&self, reasoning: String) {
        self.stash.with(|s| *s = Some(reasoning));
    }
    fn take_plan_reasoning(&self) -> Option<String> {
        self.stash.with(Option::take)
    }
}

fn plan_usage(input: &Value) -> Value {
    let engine = Recorder::new();
    match record_plan_usage(&engine, &object(&input["usage"])) {
        Ok(()) => json!({"ok": engine.log.with(|l| l.clone())}),
        Err(error) => {
            let class = if error.is_instance("builtins.TypeError") {
                "TypeError"
            } else {
                "ValueError"
            };
            json!({"error": class, "message": error.raised().message(), "log": engine.log.with(|l| l.clone())})
        }
    }
}

fn plan_turn(input: &Value) -> Value {
    let engine = Recorder::new();
    if let Some(stash) = input["stash"].as_str() {
        engine.stash_plan_reasoning(stash.to_owned());
    }
    let plan = object(&input["plan"]);
    let strategy = DeepStrategy;
    let payload = strategy.reasoning_step_payload(&engine, &plan).unwrap();
    strategy.append_plan_turn(&engine, &plan).unwrap();
    let messages: Vec<Value> = engine.history.with(|h| {
        h.iter()
            .map(|m| {
                let mut dump = object(&serde_json::to_value(m).unwrap());
                dump.remove("created_at");
                Value::Object(dump)
            })
            .collect()
    });
    json!({"payload": payload, "messages": messages,
           "stash_cleared": engine.stash.with(|s| s.is_none())})
}

fn run(func: &str, input: &Value) -> Value {
    match func {
        "parse_deadline_seconds" => deadline_parse(input),
        "consumed_deadline_seconds" => float(consumed_deadline_seconds(
            input["started"].as_f64().unwrap(),
            input["now"].as_f64().unwrap(),
        )),
        "restore_deadline_clock" => deadline_restore(input),
        "usage_script" => usage_script(input),
        "usage_from_dict" => usage_from_dict(input),
        "ledger_script" => ledger_script(input),
        "lane_script" => lane_script(input),
        "telemetry" => telemetry_case(input),
        "repeating_tail_cut" => guard_cut(input),
        "inspect_stream_repeat" => guard_inspect(input),
        "tool_fingerprint" => guard_fingerprint(input),
        "identical_tool_should_block" => guard_block(input),
        "execution_profile" => execution_profile_case(input),
        "plan_tool_schema" => plan_schema(input),
        "validated_plan_args" => validated(input),
        "plan_fallback_instruction" => json!(plan_fallback_instruction(
            &names_of(input),
            input["summary"].as_bool().unwrap()
        )),
        "parse_plan_text" => parse_plan(input),
        "plan_max_tokens" => max_tokens(input),
        "plan_usage" => plan_usage(input),
        "plan_turn" => plan_turn(input),
        other => panic!("unknown function {other}"),
    }
}

#[test]
fn every_golden_case_is_what_the_crate_answers() {
    let mut checked = 0;
    let mut failures = Vec::new();
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let (name, func) = (case["case"].as_str().unwrap(), case["fn"].as_str().unwrap());
        let got = run(func, &case["input"]);
        if got != case["output"] {
            failures.push(format!(
                "{name} ({func}):\n  want {}\n  got  {got}",
                case["output"]
            ));
        }
        checked += 1;
    }
    assert!(checked > 600, "only {checked} cases were replayed");
    assert!(
        failures.is_empty(),
        "{} of {checked} cases differ:\n{}",
        failures.len(),
        failures
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
