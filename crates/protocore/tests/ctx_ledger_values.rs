// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A ledger persisted with values `int()` / `float()` refuse is refused with
//! the error the pin raises, and counts a host put near the end of `i64` do
//! not overflow what the ledger and the compaction pass add to them.

#[path = "ctx/mod.rs"]
mod ctx;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole};
use protocore::runtime::context::compaction::{CompactionHistory, CompactionState};
use protocore::runtime::context::ledger::{
    LEDGER_METADATA_KEY, Ledger, LedgerValueError, ledger_from_history, omission_line,
};
use protocore::runtime::context::manager::{ContextManager, PassRequest};
use protocore::tests_support::adapters::{InMemoryBlobStore, InMemoryLLMProvider};
use serde_json::json;

#[test]
fn a_string_int_refuses_is_the_pins_value_error() {
    for (key, value, text) in [
        (
            "operator_dropped",
            json!("many"),
            "invalid literal for int() with base 10: 'many'",
        ),
        (
            "seeded_dropped",
            json!("1.5"),
            "invalid literal for int() with base 10: '1.5'",
        ),
        (
            "files_seeded",
            json!("x"),
            "invalid literal for int() with base 10: 'x'",
        ),
        (
            "compacted_messages",
            json!(" 3x"),
            "invalid literal for int() with base 10: ' 3x'",
        ),
    ] {
        let refused = Ledger::from_dict(&json!({ key: value })).unwrap_err();
        assert_eq!(refused, LedgerValueError::Value(text.into()), "{key}");
    }
    let refused = Ledger::from_dict(&json!({"plan_at": "soon"})).unwrap_err();
    assert_eq!(
        refused,
        LedgerValueError::Value("could not convert string to float: 'soon'".into())
    );
}

#[test]
fn a_value_of_a_type_int_refuses_is_the_pins_type_error() {
    let refused = Ledger::from_dict(&json!({"operator_dropped": [1]})).unwrap_err();
    assert_eq!(
        refused,
        LedgerValueError::Type(
            "int() argument must be a string, a bytes-like object or a real number, not 'list'"
                .into()
        )
    );
    let refused = Ledger::from_dict(&json!({"earlier_plan_at": {"a": 1}})).unwrap_err();
    assert!(matches!(refused, LedgerValueError::Type(text) if text.contains("not 'dict'")));
    let refused = Ledger::from_dict(&json!({"identifiers": {"k": ["url", [1]]}})).unwrap_err();
    assert!(matches!(refused, LedgerValueError::Type(_)));
}

#[test]
fn what_int_takes_is_read_as_it_does() {
    let held = Ledger::from_dict(&json!({
        "operator_dropped": " 7 ", "seeded_dropped": 2.9, "compacted_messages": true,
        "plan_at": "1e2", "earlier_plan_at": 3, "operator": [], "files": {}, "errors": [],
    }))
    .unwrap();
    assert_eq!(
        (
            held.operator_dropped,
            held.seeded_dropped,
            held.compacted_messages
        ),
        (7, 2, 1)
    );
    assert_eq!((held.plan_at, held.earlier_plan_at), (100.0, 3.0));
    // A falsy value is the default, whatever its type.
    let held =
        Ledger::from_dict(&json!({"operator_dropped": "", "plan_at": [], "seeded_dropped": null}))
            .unwrap();
    assert_eq!((held.operator_dropped, held.plan_at), (0, 0.0));
}

#[test]
fn a_ledger_message_of_the_history_refuses_the_run_that_reads_it() {
    let mut message = Message::new(MessageRole::User, vec![]);
    message.metadata.insert(
        LEDGER_METADATA_KEY.into(),
        json!({"operator_dropped": "many"}),
    );
    assert!(ledger_from_history([&message]).is_err());
}

#[test]
fn counts_near_the_end_of_i64_do_not_overflow_the_ledger() {
    let mut held = Ledger::from_dict(&json!({
        "operator_dropped": i64::MAX, "seeded_dropped": i64::MAX,
    }))
    .unwrap();
    held.as_earlier_run();
    assert_eq!(held.seeded_dropped, i64::MAX);
    assert_eq!(held.operator_dropped, 0);
    let line = omission_line(&[], i64::MAX, "passages");
    assert!(line.contains(&i64::MAX.to_string()), "{line}");
}

#[tokio::test]
async fn a_prompt_a_host_measured_near_the_end_of_i64_does_not_overflow_a_pass() {
    let mut base = serde_json::to_value(LoopConstants::default()).unwrap();
    base["model_context_window"] = json!(16_384);
    let rc: Arc<LoopConstants> = Arc::new(serde_json::from_value(base).unwrap());
    let manager = ContextManager::new(
        rc,
        Arc::new(InMemoryBlobStore::new()),
        None,
        None,
        Default::default(),
    );
    for (overhead, measured) in [
        (i64::MAX, None),
        (0, Some(i64::MAX)),
        (i64::MAX, Some(i64::MAX)),
    ] {
        let (cx, _drive) = ctx::harness::cx_with(
            Arc::new(InMemoryLLMProvider::new()),
            Arc::new(InMemoryBlobStore::new()),
        );
        let mut history: CompactionHistory = vec![Arc::new(Message::text_message(
            MessageRole::User,
            "x ".repeat(40_000),
        ))];
        let mut state = CompactionState::default();
        let request = PassRequest {
            tenant_id: "t".into(),
            llm_tiers: false,
            overhead_tokens: overhead,
            measured_prompt_tokens: measured,
            ..PassRequest::default()
        };
        let _ = manager
            .run_compaction(&cx, &mut history, &mut state, None, &request)
            .await;
        // The gate that asks before the pass adds the same overhead.
        assert!(manager.needs_compaction(&history, overhead, None));
    }
}
