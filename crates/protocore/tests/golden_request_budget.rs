// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Token estimation and the request budget against the reference's answers
//! (`export/gate/golden/request_budget.jsonl`, recorded on the pin by
//! `export/gate/golden_cases/request_budget.py`).

use std::sync::Arc;

use protocore::contracts::llm::LLMRequest;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{ContractModel, Message, ToolDefinition};
use protocore::runtime::context::compaction::{
    TokenEstimator, estimate_history_tokens, estimate_history_tokens_uncalibrated,
    estimate_message_tokens,
};
use protocore::runtime::request_budget as rb;
use protocore::runtime::tool_image_retention::evicted_image_tokens;
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/request_budget.jsonl"
));

fn rc_with(overrides: &Value) -> LoopConstants {
    let mut base = serde_json::to_value(LoopConstants::default()).unwrap();
    for (key, value) in overrides.as_object().unwrap() {
        base[key] = value.clone();
    }
    serde_json::from_value(base).unwrap()
}

#[test]
fn every_case_answers_as_the_pin() {
    let mut history: Vec<Arc<Message>> = Vec::new();
    let mut cases = 0;
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["case"].as_str().unwrap();
        if let Some(items) = case["history"].as_array() {
            history = items
                .iter()
                .map(|m| Arc::new(Message::from_json(m.clone()).expect("a message of the pin")))
                .collect();
        }
        let rc = rc_with(&case["rc"]);
        let tools: Vec<ToolDefinition> = case["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| ToolDefinition::from_json(t.clone()).unwrap())
            .collect();
        let observed = &case["observed"];
        let tokens: Vec<i64> = history
            .iter()
            .map(|m| estimate_message_tokens(m, &rc))
            .collect();
        assert_eq!(
            json!(tokens),
            observed["message_tokens"],
            "{name}: message tokens"
        );
        // A fresh estimator agrees with the shared one.
        let fresh = TokenEstimator::default();
        assert_eq!(
            json!(fresh.estimate_history(history.iter(), &rc)),
            observed["history_tokens"],
            "{name}: fresh"
        );
        assert_eq!(
            json!(estimate_history_tokens(history.iter(), &rc)),
            observed["history_tokens"],
            "{name}"
        );
        assert_eq!(
            json!(estimate_history_tokens_uncalibrated(history.iter(), &rc)),
            observed["history_tokens_uncalibrated"],
            "{name}: uncalibrated"
        );
        assert_eq!(
            json!(evicted_image_tokens(
                history.iter().map(|m| m.as_ref()),
                &rc
            )),
            observed["evicted_image_tokens"],
            "{name}: evicted images"
        );
        let mut extra = Map::new();
        extra.insert("cache_breakpoints".into(), json!([]));
        extra.insert("reasoning_effort".into(), json!("low"));
        let request = LLMRequest {
            tools,
            max_tokens: case["max_tokens"].as_i64().unwrap(),
            extra,
            ..LLMRequest::from_shared("m-1", history.clone())
        };
        let digests = rb::request_digests(&request);
        let message_digests: Vec<&str> = digests.messages.iter().map(|d| d.as_ref()).collect();
        assert_eq!(
            json!(message_digests),
            observed["message_digests"],
            "{name}: digests"
        );
        assert_eq!(json!(digests.frame), observed["frame"], "{name}: frame");
        assert_eq!(json!(digests.key()), observed["key"], "{name}: key");
        assert_eq!(
            json!(rb::estimate_request_prompt_tokens(&request, &rc)),
            observed["prompt_tokens"],
            "{name}: prompt"
        );
        assert_eq!(
            json!(rb::estimate_request_prompt_tokens_uncalibrated(
                &request, &rc
            )),
            observed["prompt_tokens_uncalibrated"],
            "{name}: prompt uncalibrated"
        );
        assert_eq!(
            json!(rb::estimate_request_overhead_tokens_uncalibrated(
                &request, &rc
            )),
            observed["overhead_uncalibrated"],
            "{name}: overhead"
        );
        let fit = match rb::fit_request_to_context(request, &rc) {
            Ok(fitted) => json!(fitted.max_tokens),
            Err(error) => json!({"error": error.to_string()}),
        };
        assert_eq!(fit, observed["fit"], "{name}: fit");
        cases += 1;
    }
    assert!(cases >= 50);
}
