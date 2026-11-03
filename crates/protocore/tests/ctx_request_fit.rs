// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The hard output ceiling for a given prompt estimate. The reference's test
//! patches `estimate_request_prompt_tokens`; the crate fits through
//! `fit_request_to_prompt_tokens`, which takes the estimate as an argument.

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::contract::LLMRequest;
use protocore::runtime::query::request::{RequestArgs, build_llm_request};
use protocore::runtime::request_budget::{BudgetError, fit_request_to_prompt_tokens};

fn request(max_tokens: i64) -> LLMRequest {
    build_llm_request(RequestArgs {
        model: "test-model".into(),
        messages: vec![Arc::new(Message::text_message(MessageRole::User, "hello"))],
        max_tokens,
        ..RequestArgs::default()
    })
    .unwrap()
}

#[test]
fn request_fitting_wires_default_margin_into_the_hard_ceiling() {
    let rc = LoopConstants {
        model_context_window: 65_536,
        ..LoopConstants::default()
    };
    let fitted = fit_request_to_prompt_tokens(request(8_192), &rc, 56_832).unwrap();
    assert_eq!(fitted.max_tokens, 7_680);
    assert!(57_345 + fitted.max_tokens <= 65_536);
}

#[test]
fn an_estimate_that_fills_the_usable_window_is_refused() {
    let rc = LoopConstants {
        model_context_window: 8_192,
        ..LoopConstants::default()
    };
    let usable = rc.model_context_window - rc.request_context_safety_tokens;
    let fitted = fit_request_to_prompt_tokens(request(4_096), &rc, usable - 1).unwrap();
    assert_eq!(fitted.max_tokens, 1);
    assert!(matches!(
        fit_request_to_prompt_tokens(request(4_096), &rc, usable),
        Err(BudgetError::ContextWindowExceeded(_))
    ));
}
