// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_maybe_run_settled_event` and `_classify_reasoning_effort`
//! (`runtime/query.py:1230`, `:3098`): when the two events are produced, what
//! they carry, and what the classifier's refusals leave behind.

#[path = "policies/fake_state.rs"]
pub mod fake_state;
#[path = "policies/log_capture.rs"]
pub mod log_capture;
#[path = "policies/rig.rs"]
pub mod rig;
#[path = "policies/support.rs"]
pub mod support;

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use protocore::contracts::reasoning_effort::EffortRequest;
use protocore::contracts::types::Message;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::policy::ReasoningEffortClassifier;
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::turn_policies::effort_classifier::{EffortHost, classify_reasoning_effort};
use protocore::runtime::turn_policies::run_settled::{SettledHost, maybe_run_settled_event};
use rig::*;
use serde_json::{Map, Value, json};

struct Settled {
    enabled: bool,
    emitted: RefCell<bool>,
    state: LoopState,
    answered: bool,
}

impl SettledHost for Settled {
    fn run_settled_enabled(&self) -> bool {
        self.enabled
    }
    fn run_settled_emitted(&self) -> bool {
        *self.emitted.borrow()
    }
    fn latch_run_settled(&self) {
        *self.emitted.borrow_mut() = true;
    }
    fn state(&self) -> LoopState {
        self.state
    }
    fn run_id(&self) -> String {
        "run-1".to_owned()
    }
    fn turn_id(&self) -> String {
        "run-1:turn-3".to_owned()
    }
    fn has_final_answer(&self) -> bool {
        self.answered
    }
    fn tool_call_ledger(&self) -> Vec<Map<String, Value>> {
        vec![
            json!({"ordinal": 1, "name": "Read"})
                .as_object()
                .unwrap()
                .clone(),
        ]
    }
    fn tool_call_ledger_truncated(&self) -> bool {
        false
    }
}

fn settled(enabled: bool, state: LoopState) -> Settled {
    Settled {
        enabled,
        emitted: RefCell::new(false),
        state,
        answered: true,
    }
}

#[test]
fn the_event_carries_the_facts_of_the_run_and_latches() {
    let host = settled(true, LoopState::Running);
    let event = maybe_run_settled_event(&host).expect("an event");
    assert_eq!(event.kind, EventType::RunSettled);
    assert_eq!(event.run_id, "run-1");
    assert_eq!(
        Value::Object(event.payload),
        json!({
            "turn_id": "run-1:turn-3",
            "phase_was": "running",
            "will_continue": false,
            "has_final_answer": true,
            "tool_calls": [{"ordinal": 1, "name": "Read"}],
            "tool_calls_truncated": false,
        })
    );
    assert!(maybe_run_settled_event(&host).is_none(), "once per run");
}

#[test]
fn the_event_waits_for_the_switch_and_for_the_end_of_a_compaction() {
    assert!(maybe_run_settled_event(&settled(false, LoopState::Running)).is_none());
    let compacting = settled(true, LoopState::Compacting);
    assert!(maybe_run_settled_event(&compacting).is_none());
    assert!(
        !compacting.run_settled_emitted(),
        "a skipped call does not latch"
    );
}

struct Classifier {
    answer: Result<Option<String>, PortError>,
    asked: LevelLock<Vec<EffortRequest>>,
}

impl ReasoningEffortClassifier for Classifier {
    fn choose_effort<'a>(
        &'a self,
        _: &CallCx,
        request: EffortRequest,
    ) -> PortFuture<'a, Option<String>> {
        self.asked.with(|asked| asked.push(request));
        ready(self.answer.clone())
    }
}

struct Effort {
    classifier: Option<Arc<Classifier>>,
    classified: AtomicBool,
    live: bool,
    chosen: LevelLock<Option<String>>,
}

impl EffortHost for Effort {
    fn classifier(&self) -> Option<Arc<dyn ReasoningEffortClassifier>> {
        self.classifier
            .clone()
            .map(|c| c as Arc<dyn ReasoningEffortClassifier>)
    }
    fn already_classified(&self) -> bool {
        self.classified.load(Ordering::SeqCst)
    }
    fn live_effort_in_force(&self) -> bool {
        self.live
    }
    fn mark_classified(&self) {
        self.classified.store(true, Ordering::SeqCst);
    }
    fn base_effort(&self) -> String {
        "medium".to_owned()
    }
    fn tenant_id(&self) -> String {
        "tenant-1".to_owned()
    }
    fn run_id(&self) -> String {
        "run-1".to_owned()
    }
    fn session_id(&self) -> String {
        "session-1".to_owned()
    }
    fn turn_id(&self) -> String {
        "run-1:turn-3".to_owned()
    }
    fn model(&self) -> String {
        "model-x".to_owned()
    }
    fn latest_user_message(&self) -> Option<Message> {
        Some(fake_state::user("go"))
    }
    fn state(&self) -> LoopState {
        LoopState::Running
    }
    fn set_classified_effort(&self, effort: &str) {
        self.chosen.with(|c| *c = Some(effort.to_owned()));
    }
}

fn asked_of(host: &Effort) -> Vec<EffortRequest> {
    host.classifier
        .as_ref()
        .unwrap()
        .asked
        .with(|asked| asked.clone())
}

fn effort(answer: Result<Option<String>, PortError>) -> Effort {
    Effort {
        classifier: Some(Arc::new(Classifier {
            answer,
            asked: LevelLock::new(Level::Cell, Vec::new()),
        })),
        classified: AtomicBool::new(false),
        live: false,
        chosen: LevelLock::new(Level::Cell, None),
    }
}

fn classify(
    host: &Effort,
) -> (
    Option<protocore::runtime::events::envelope::TurnEvent>,
    Vec<log_capture::Record3>,
) {
    let rig = Rig::new();
    let (out, records) =
        log_capture::capture(|| block_on(classify_reasoning_effort(&rig.cx, host)));
    (out.expect("no error"), records)
}

#[test]
fn a_chosen_effort_is_announced_and_kept() {
    let host = effort(Ok(Some("high".to_owned())));
    let (event, records) = classify(&host);
    let event = event.expect("an event");
    assert_eq!(event.kind, EventType::StateChanged);
    assert_eq!(
        Value::Object(event.payload),
        json!({
            "from": "running",
            "to": "running",
            "reason": "reasoning_effort_chosen",
            "reasoning_effort": "high",
            "base_reasoning_effort": "medium",
            "turn_id": "run-1:turn-3",
        })
    );
    assert_eq!(host.chosen.with(|c| c.clone()).as_deref(), Some("high"));
    assert!(records.is_empty());
    let asked = asked_of(&host);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].base_effort, "medium");
    assert_eq!(asked[0].model, "model-x");
}

#[test]
fn the_classifier_is_not_asked_without_one_twice_or_over_a_live_effort() {
    let mut no_classifier = effort(Ok(None));
    no_classifier.classifier = None;
    assert!(classify(&no_classifier).0.is_none());

    let host = effort(Ok(Some("high".to_owned())));
    assert!(classify(&host).0.is_some());
    assert!(classify(&host).0.is_none(), "a second time in one turn");
    assert_eq!(asked_of(&host).len(), 1);

    let mut live = effort(Ok(Some("high".to_owned())));
    live.live = true;
    assert!(classify(&live).0.is_none());
    assert!(
        !live.classified.load(Ordering::SeqCst),
        "the flag stays down"
    );
    assert!(asked_of(&live).is_empty());
}

#[test]
fn no_answer_leaves_the_turn_alone() {
    let host = effort(Ok(None));
    let (event, records) = classify(&host);
    assert!(event.is_none() && records.is_empty());
    assert!(host.classified.load(Ordering::SeqCst), "asked, so marked");
}

#[test]
fn an_answer_that_is_not_an_effort_is_warned_about() {
    let host = effort(Ok(Some("turbo".to_owned())));
    let (event, records) = classify(&host);
    assert!(event.is_none() && host.chosen.with(|c| c.is_none()));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].level, "WARN");
    assert_eq!(records[0].target, "protocore.runtime.query");
    assert!(
        records[0].message.starts_with(
            "reasoning effort classifier chose 'turbo' for run=run-1, which is not one of "
        ),
        "{}",
        records[0].message
    );
    assert!(records[0].message.ends_with("; the turn runs at medium"));
}

#[test]
fn a_classifier_that_raises_is_warned_about_and_a_cancellation_is_not_swallowed() {
    let host = effort(Err(PortError::exception(["builtins.RuntimeError"], "boom")));
    let (event, records) = classify(&host);
    assert!(event.is_none());
    assert_eq!(
        records[0].message,
        "reasoning effort classifier failed for run=run-1 (err=boom); the turn runs at medium"
    );

    let host = effort(Err(PortError::cancelled()));
    let rig = Rig::new();
    let out = block_on(classify_reasoning_effort(&rig.cx, &host));
    assert!(matches!(out, Err(PortError::Cancelled(_))));
}

/// A classifier part the wheel has not built is not a classifier that
/// failed: its `UnbuiltError` leaves the turn, with no warning and no
/// effort chosen.
#[test]
fn a_classifier_part_not_built_is_not_swallowed() {
    let host = effort(Err(protocore::runtime::query_engine::unbuilt_port_error(
        "policies",
        "EffortRequest",
    )));
    let rig = Rig::new();
    let (out, records) =
        log_capture::capture(|| block_on(classify_reasoning_effort(&rig.cx, &host)));
    let error = out.expect_err("the UnbuiltError goes on");
    assert!(error.is_unbuilt(), "{error:?}");
    assert!(records.is_empty(), "{records:?}");
    assert!(host.chosen.with(|c| c.is_none()));
}
