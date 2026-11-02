// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Direct and deep — the one pre-action step a turn may take.
//!
//! Two orthogonal axes drive a run: the loop strategy, which is this, and
//! whether native reasoning is on, which the turn threads onto the request
//! itself. The turn branches once on the run mode and calls the strategy
//! immediately before the shared assistant-message loop. Everything the loop
//! already owns — the context build, dispatch, pairing, recovery, the
//! terminal gate — stays shared; a strategy contributes only the step before
//! the action.
//!
//! Direct contributes nothing at all. Deep contributes one forced planning
//! call over a plan-only surface, recorded as exactly one reasoning step and
//! one planning turn, after which the shared loop drives the real action with
//! the full surface. The plan never dispatches anything itself: it records
//! intent.
//!
//! Measured against a serving endpoint, the forced native plan tool respects
//! the enumeration of what may come next, where a schema hint did not, and
//! native reasoning already carries the "why" — so the lean shape of a plan, a
//! next tool and a done flag is the cheapest one that actually enforces.
//!
//! What is here is the shape of the plan and the reading of it. The stream
//! that elicits one belongs to the turn.

use serde_json::{Map, Value};

use crate::json_utils::{parse_complete_json, strip_thinking, structured_json_candidates};

/// The name the forced planning call is made under.
///
/// An internal deep-mode call and never part of the standing surface. The
/// reasoning step's own field names are unrelated to it and do not change with
/// it.
pub const PLAN_TOOL_NAME: &str = "Plan";

/// The longest a plan's own summary of its reasoning may be.
pub const PLAN_SUMMARY_MAX_LENGTH: usize = 280;

/// The transient attribute carrying the reasoning the plan stream produced.
///
/// Consumed and cleared where the planning turn is recorded, so a later turn
/// cannot inherit a stale one.
pub const DEEP_PLAN_REASONING_ATTR: &str = "_deep_plan_reasoning";

/// The response formats the prompted fallback steps down through.
///
/// The primary elicitation is the forced native tool with a strict schema,
/// which most endpoints accept and which is what enforces the enumeration.
/// Some refuse a strict forced call outright, and the adapter classifies that
/// refusal as one worth falling back on. The fallback asks for the same object
/// as prompted text instead: a JSON-object mode first, then plain. That mode
/// requires the word itself to appear in the prompt, which the instruction
/// carries, and rejects a schema — so those two rungs are the ones every such
/// endpoint survives. Ordered most constrained first; the first rung the
/// endpoint accepts wins.
pub const PLAN_FALLBACK_RESPONSE_FORMATS: [Option<&str>; 2] = [Some("json_object"), None];

/// What the planning turn's synthetic result tells the model to do next.
pub const PLAN_RECORDED_RESULT: &str = "Plan recorded. Now perform the planned next_tool. If the task needs real sources/citations, delegate source-gathering to a configured subagent if one is available (see your subagent catalog) and cite ONLY tool-returned URLs — never write sources, authors, titles, DOIs, or provenance from memory; if you cannot reach a requested count from real hits, say so and stop. When you report results, reference any written/read file by its path plus a short summary; do NOT paste a file's full body or a large Read/tool output into the final answer (quote at most a few lines).";

/// The forced planning tool's schema.
///
/// The enumeration of what may come next is the live per-turn surface, so the
/// model can only plan a call it could actually make. The optional summary
/// field is prepended when it is asked for; leaving it off keeps the lean
/// shape, which is measurably cheaper.
pub fn plan_tool_schema(surface_names: &[String], include_summary: bool) -> Map<String, Value> {
    let mut properties = Map::new();
    if include_summary {
        properties.insert(
            "reasoning_summary".to_string(),
            serde_json::json!({"type": "string", "maxLength": PLAN_SUMMARY_MAX_LENGTH}),
        );
    }
    properties.insert(
        "plan".to_string(),
        serde_json::json!({"type": "array", "items": {"type": "string"}, "minItems": 1}),
    );
    properties.insert(
        "next_tool".to_string(),
        serde_json::json!({"type": "string", "enum": surface_names}),
    );
    properties.insert(
        "task_complete".to_string(),
        serde_json::json!({"type": "boolean"}),
    );
    let mut required: Vec<Value> = Vec::new();
    if include_summary {
        required.push(Value::from("reasoning_summary"));
    }
    required.push(Value::from("plan"));
    required.push(Value::from("next_tool"));
    required.push(Value::from("task_complete"));

    let mut parameters = Map::new();
    parameters.insert("type".to_string(), Value::from("object"));
    parameters.insert("properties".to_string(), Value::Object(properties));
    parameters.insert("required".to_string(), Value::Array(required));
    parameters.insert("additionalProperties".to_string(), Value::Bool(false));

    let mut function = Map::new();
    function.insert("name".to_string(), Value::from(PLAN_TOOL_NAME));
    function.insert(
        "description".to_string(),
        Value::from(
            "Record reasoning before acting: an ordered plan and the single next tool to call.",
        ),
    );
    function.insert("parameters".to_string(), Value::Object(parameters));

    let mut schema = Map::new();
    schema.insert("type".to_string(), Value::from("function"));
    schema.insert("function".to_string(), Value::Object(function));
    schema
}

/// Validate and canonicalise parsed plan arguments against the schema.
///
/// Returns a NEW mapping holding only the schema's own keys, so even where an
/// endpoint ignores the instruction not to add fields, those never reach the
/// reasoning step, the transcript or a later prompt.
///
/// Nothing comes back when the payload breaks the shape: the plan must be a
/// non-empty list of strings, the next tool must be one the live surface
/// carries, and the done flag must actually be a boolean. The summary is
/// required and bounded in the variant that asks for it, and merely tolerated
/// and bounded in the one that does not — there, an over-long or wrongly typed
/// summary is dropped rather than failing the whole plan.
pub fn validated_plan_args(
    raw_args: Option<&Map<String, Value>>,
    surface_names: &[String],
    include_summary: bool,
) -> Option<Map<String, Value>> {
    let raw_args = raw_args?;
    let Some(Value::Array(plan)) = raw_args.get("plan") else {
        return None;
    };
    if plan.is_empty() || !plan.iter().all(|step| matches!(step, Value::String(_))) {
        return None;
    }
    let Some(Value::String(next_tool)) = raw_args.get("next_tool") else {
        return None;
    };
    if !surface_names.iter().any(|name| name == next_tool) {
        return None;
    }
    let Some(Value::Bool(task_complete)) = raw_args.get("task_complete") else {
        return None;
    };

    let mut canonical = Map::new();
    canonical.insert("plan".to_string(), Value::Array(plan.clone()));
    canonical.insert("next_tool".to_string(), Value::from(next_tool.clone()));
    canonical.insert("task_complete".to_string(), Value::Bool(*task_complete));

    let summary = raw_args.get("reasoning_summary");
    if include_summary {
        let Some(Value::String(summary)) = summary else {
            return None;
        };
        if summary.chars().count() > PLAN_SUMMARY_MAX_LENGTH {
            return None;
        }
        canonical.insert(
            "reasoning_summary".to_string(),
            Value::from(summary.clone()),
        );
    } else if let Some(Value::String(summary)) = summary
        && summary.chars().count() <= PLAN_SUMMARY_MAX_LENGTH
    {
        canonical.insert(
            "reasoning_summary".to_string(),
            Value::from(summary.clone()),
        );
    }
    Some(canonical)
}

/// The prompted instruction the no-forced-tool fallback asks the plan with.
///
/// Describes the same object the forced tool enforces, plus the enumeration of
/// what the live surface carries. Bilingual, and the word an object-mode
/// endpoint requires in the prompt is present, so that rung is accepted. The
/// model only records intent here — the shared loop drives the real call — so
/// this never asks it to act.
pub fn plan_fallback_instruction(surface_names: &[String], include_summary: bool) -> String {
    let enumerated = surface_names.join(", ");
    let summary_en = if include_summary {
        format!(
            "  \"reasoning_summary\": a short string (<={PLAN_SUMMARY_MAX_LENGTH} chars) summarising your reasoning,\n"
        )
    } else {
        String::new()
    };
    let summary_ru = if include_summary {
        format!(
            "  \"reasoning_summary\": короткая строка (<={PLAN_SUMMARY_MAX_LENGTH} символов) с кратким обоснованием,\n"
        )
    } else {
        String::new()
    };
    format!(
        "Before acting, record your reasoning as a SINGLE json object and nothing else (no prose, no markdown fences). The json object must have exactly these fields:\n  \"plan\": a non-empty array of short ordered step strings,\n{summary_en}  \"next_tool\": the single next tool to call — one of [{enumerated}],\n  \"task_complete\": a boolean (true if no tool call is needed).\nDo NOT call any tool now; only return the json plan object.\n\nПрежде чем действовать, запиши рассуждение как ОДИН json-объект и ничего больше (без текста и markdown). Поля json-объекта строго:\n  \"plan\": непустой массив коротких строк-шагов по порядку,\n{summary_ru}  \"next_tool\": единственный следующий инструмент — один из [{enumerated}],\n  \"task_complete\": булево (true, если вызов инструмента не нужен).\nНе вызывай инструменты сейчас; верни только json-объект плана."
    )
}

/// Recover a plan object from the model's own text.
///
/// Tolerant, and reuses the parser the rest of the runtime uses rather than
/// adding another: the reasoning spans come off, the first balanced top-level
/// object is taken, and a strict whole-string parse is the fallback. Nothing
/// comes back when no object can be recovered; the canonicalisation and the
/// schema check stay where they are.
pub fn parse_plan_text(text: &str, max_depth: usize) -> Option<Map<String, Value>> {
    if text.trim().is_empty() {
        return None;
    }
    if let Some(first) = structured_json_candidates(text).into_iter().next() {
        return Some(first);
    }
    parse_complete_json(&strip_thinking(text), max_depth).ok()
}

/// The per-call output cap for the planning step.
///
/// The loop's existing output share of the window, with a floor of one token
/// so the cap is always positive.
pub fn plan_max_tokens(window: i64, output_ratio: f64) -> i64 {
    std::cmp::max(1, (window as f64 * output_ratio) as i64)
}

/// The reasoning step one plan produces.
pub fn reasoning_step_payload(turn_id: &str, plan_args: &Map<String, Value>) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert("turn_id".to_string(), Value::from(turn_id));
    payload.insert(
        "plan".to_string(),
        match plan_args.get("plan") {
            Some(Value::Array(steps)) => Value::Array(steps.clone()),
            _ => Value::Array(Vec::new()),
        },
    );
    payload.insert(
        "next_tool".to_string(),
        plan_args.get("next_tool").cloned().unwrap_or(Value::Null),
    );
    payload.insert(
        "task_complete".to_string(),
        Value::Bool(matches!(
            plan_args.get("task_complete"),
            Some(Value::Bool(true))
        )),
    );
    if let Some(Value::String(summary)) = plan_args.get("reasoning_summary")
        && !summary.is_empty()
    {
        payload.insert(
            "reasoning_summary".to_string(),
            Value::from(summary.clone()),
        );
    }
    payload
}

/// The reasoning a recorded planning turn carries, which is never empty.
///
/// In order: what the plan stream actually produced, then the plan's own
/// summary of its reasoning, then a minimal bilingual line naming the tool it
/// planned. Never empty, because an endpoint in reasoning mode refuses the
/// action turn when an assistant turn in the context it is handed omits the
/// field — and a synthetic planning turn is exactly such a turn.
pub fn plan_turn_reasoning(captured: &str, plan_args: &Map<String, Value>) -> String {
    if !captured.trim().is_empty() {
        return captured.to_string();
    }
    if let Some(Value::String(summary)) = plan_args.get("reasoning_summary")
        && !summary.trim().is_empty()
    {
        return summary.clone();
    }
    let next_tool = match plan_args.get("next_tool") {
        Some(Value::String(name)) if !name.is_empty() => name.as_str(),
        _ => "—",
    };
    format!(
        "Planned next step: call {next_tool}. / Запланирован следующий шаг: вызвать {next_tool}."
    )
}

/// The strategy a run mode selects — the single branch point.
///
/// The mode is validated when the run is configured; direct is the safe
/// fallback for anything unexpected, so the loop never wedges on a mode it
/// does not know.
pub fn select_strategy(run_mode: &str) -> &'static str {
    if run_mode == "deep" { "deep" } else { "direct" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::MAX_DATA_NESTING_DEPTH;

    fn surface() -> Vec<String> {
        vec!["Read".to_string(), "Bash".to_string()]
    }

    #[test]
    fn the_lean_schema_names_three_fields_and_forbids_more() {
        let schema = plan_tool_schema(&surface(), false);
        let parameters = &schema["function"]["parameters"];
        assert_eq!(parameters["additionalProperties"], Value::Bool(false));
        assert_eq!(
            parameters["required"],
            serde_json::json!(["plan", "next_tool", "task_complete"])
        );
        assert_eq!(
            parameters["properties"]["next_tool"]["enum"],
            serde_json::json!(["Read", "Bash"])
        );
        assert_eq!(schema["function"]["name"], Value::from(PLAN_TOOL_NAME));
    }

    #[test]
    fn the_summary_variant_puts_it_first_and_requires_it() {
        let schema = plan_tool_schema(&surface(), true);
        let parameters = &schema["function"]["parameters"];
        assert_eq!(
            parameters["required"],
            serde_json::json!(["reasoning_summary", "plan", "next_tool", "task_complete"])
        );
        let keys: Vec<&String> = parameters["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .collect();
        assert_eq!(keys[0], "reasoning_summary");
    }

    fn plan(next_tool: &str) -> Map<String, Value> {
        let mut args = Map::new();
        args.insert("plan".to_string(), serde_json::json!(["one", "two"]));
        args.insert("next_tool".to_string(), Value::from(next_tool));
        args.insert("task_complete".to_string(), Value::Bool(false));
        args
    }

    #[test]
    fn a_well_formed_plan_canonicalises_to_the_schema_keys_only() {
        let mut args = plan("Read");
        args.insert("invented".to_string(), Value::from("nope"));
        let canonical = validated_plan_args(Some(&args), &surface(), false).expect("a plan");
        let keys: Vec<&String> = canonical.keys().collect();
        assert_eq!(keys, vec!["plan", "next_tool", "task_complete"]);
    }

    #[test]
    fn a_next_tool_outside_the_surface_is_refused() {
        assert!(validated_plan_args(Some(&plan("Elsewhere")), &surface(), false).is_none());
    }

    #[test]
    fn a_broken_shape_is_refused() {
        assert!(validated_plan_args(None, &surface(), false).is_none());
        let mut empty_plan = plan("Read");
        empty_plan.insert("plan".to_string(), serde_json::json!([]));
        assert!(validated_plan_args(Some(&empty_plan), &surface(), false).is_none());
        let mut wrong_steps = plan("Read");
        wrong_steps.insert("plan".to_string(), serde_json::json!(["one", 2]));
        assert!(validated_plan_args(Some(&wrong_steps), &surface(), false).is_none());
        let mut wrong_flag = plan("Read");
        wrong_flag.insert("task_complete".to_string(), Value::from("true"));
        assert!(validated_plan_args(Some(&wrong_flag), &surface(), false).is_none());
    }

    #[test]
    fn the_summary_is_required_where_it_is_asked_for() {
        assert!(validated_plan_args(Some(&plan("Read")), &surface(), true).is_none());
        let mut with_summary = plan("Read");
        with_summary.insert("reasoning_summary".to_string(), Value::from("because"));
        assert!(validated_plan_args(Some(&with_summary), &surface(), true).is_some());
        let mut too_long = plan("Read");
        too_long.insert(
            "reasoning_summary".to_string(),
            Value::from("x".repeat(PLAN_SUMMARY_MAX_LENGTH + 1)),
        );
        assert!(validated_plan_args(Some(&too_long), &surface(), true).is_none());
    }

    #[test]
    fn the_lean_variant_tolerates_a_bounded_summary_and_drops_the_rest() {
        let mut with_summary = plan("Read");
        with_summary.insert("reasoning_summary".to_string(), Value::from("because"));
        let canonical =
            validated_plan_args(Some(&with_summary), &surface(), false).expect("a plan");
        assert_eq!(canonical["reasoning_summary"], Value::from("because"));

        let mut too_long = plan("Read");
        too_long.insert(
            "reasoning_summary".to_string(),
            Value::from("x".repeat(PLAN_SUMMARY_MAX_LENGTH + 1)),
        );
        let canonical = validated_plan_args(Some(&too_long), &surface(), false).expect("a plan");
        assert!(!canonical.contains_key("reasoning_summary"));
    }

    #[test]
    fn the_instruction_carries_the_surface_and_both_languages() {
        let instruction = plan_fallback_instruction(&surface(), false);
        assert!(instruction.contains("[Read, Bash]"));
        assert!(instruction.contains("json object"));
        assert!(instruction.contains("json-объект"));
        assert!(!instruction.contains("reasoning_summary"));
        assert!(plan_fallback_instruction(&surface(), true).contains("reasoning_summary"));
    }

    #[test]
    fn a_plan_is_recovered_from_prose_and_from_fences() {
        let fenced = "here you go\n```json\n{\"plan\": [\"a\"], \"next_tool\": \"Read\", \"task_complete\": false}\n```";
        let parsed = parse_plan_text(fenced, MAX_DATA_NESTING_DEPTH).expect("a plan");
        assert_eq!(parsed["next_tool"], Value::from("Read"));
        let bare = "{\"plan\": [\"a\"], \"next_tool\": \"Read\", \"task_complete\": true}";
        assert!(parse_plan_text(bare, MAX_DATA_NESTING_DEPTH).is_some());
    }

    #[test]
    fn text_with_no_object_recovers_nothing() {
        assert!(parse_plan_text("", MAX_DATA_NESTING_DEPTH).is_none());
        assert!(parse_plan_text("   ", MAX_DATA_NESTING_DEPTH).is_none());
        assert!(parse_plan_text("no json here", MAX_DATA_NESTING_DEPTH).is_none());
    }

    #[test]
    fn the_output_cap_is_a_share_of_the_window_with_a_floor() {
        assert_eq!(plan_max_tokens(200_000, 0.1), 20_000);
        assert_eq!(plan_max_tokens(0, 0.1), 1);
        assert_eq!(plan_max_tokens(200_000, 0.0), 1);
    }

    #[test]
    fn the_reasoning_step_carries_the_plan_and_the_turn() {
        let mut args = plan("Read");
        args.insert("reasoning_summary".to_string(), Value::from("because"));
        let payload = reasoning_step_payload("turn-1", &args);
        assert_eq!(payload["turn_id"], Value::from("turn-1"));
        assert_eq!(payload["plan"], serde_json::json!(["one", "two"]));
        assert_eq!(payload["next_tool"], Value::from("Read"));
        assert_eq!(payload["task_complete"], Value::Bool(false));
        assert_eq!(payload["reasoning_summary"], Value::from("because"));
    }

    #[test]
    fn a_missing_plan_reports_an_empty_one_rather_than_nothing() {
        let payload = reasoning_step_payload("turn-1", &Map::new());
        assert_eq!(payload["plan"], serde_json::json!([]));
        assert_eq!(payload["next_tool"], Value::Null);
        assert_eq!(payload["task_complete"], Value::Bool(false));
        assert!(!payload.contains_key("reasoning_summary"));
    }

    #[test]
    fn the_planning_turn_always_carries_some_reasoning() {
        let args = plan("Read");
        assert_eq!(
            plan_turn_reasoning("what I thought", &args),
            "what I thought"
        );
        let mut with_summary = plan("Read");
        with_summary.insert("reasoning_summary".to_string(), Value::from("because"));
        assert_eq!(plan_turn_reasoning("   ", &with_summary), "because");
        let fallback = plan_turn_reasoning("", &args);
        assert!(fallback.contains("call Read"));
        assert!(fallback.contains("вызвать Read"));
        assert!(plan_turn_reasoning("", &Map::new()).contains("—"));
    }

    #[test]
    fn an_unknown_mode_falls_back_to_direct() {
        assert_eq!(select_strategy("deep"), "deep");
        assert_eq!(select_strategy("direct"), "direct");
        assert_eq!(select_strategy("whatever"), "direct");
    }
}
