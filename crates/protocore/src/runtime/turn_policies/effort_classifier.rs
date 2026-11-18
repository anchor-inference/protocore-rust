// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_classify_reasoning_effort` (`runtime/query.py:3098` @ 5e0f073): ask the
//! host's classifier for this turn's reasoning effort, once, and say what it
//! chose.
//!
//! Not asked while a live effort is in force - that is the user's standing
//! choice and would win anyway - nor a second time in one turn, a resumed one
//! included. An answer that is not one of the core's efforts, and a
//! classifier that raises, leave the turn at the effort it had.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::contracts::reasoning_effort::EffortRequest;
use crate::contracts::types::Message;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::ReasoningEffortClassifier;
use crate::runtime::context::manager::py_str_repr;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::loop_state::LoopState;
use crate::runtime::query_engine::config::REASONING_EFFORTS;
use crate::runtime::turn_policies::await_port;

/// The logger of `runtime/query.py` (`get_logger(__name__)`).
const LOGGER: &str = "protocore.runtime.query";

/// What `_classify_reasoning_effort` reads of the engine and writes to it.
pub trait EffortHost: Send + Sync {
    /// `engine.config.reasoning_effort_classifier`.
    fn classifier(&self) -> Option<Arc<dyn ReasoningEffortClassifier>>;
    /// `engine._reasoning_effort_classified`.
    fn already_classified(&self) -> bool;
    /// `engine._live_reasoning_effort is not None`.
    fn live_effort_in_force(&self) -> bool;
    /// `engine._reasoning_effort_classified = True`.
    fn mark_classified(&self);
    /// `engine.config.reasoning_effort`.
    fn base_effort(&self) -> String;
    /// `engine.config.tenant_id` / `run_id` / `session_id`.
    fn tenant_id(&self) -> String;
    /// The run's id.
    fn run_id(&self) -> String;
    /// The run's session.
    fn session_id(&self) -> String;
    /// `engine.turn_id()`.
    fn turn_id(&self) -> String;
    /// `engine.effective_model_name`.
    fn model(&self) -> String;
    /// `engine.latest_user_message`.
    fn latest_user_message(&self) -> Option<Message>;
    /// `engine.state`.
    fn state(&self) -> LoopState;
    /// `engine._classified_reasoning_effort = chosen`.
    fn set_classified_effort(&self, effort: &str);
}

/// `_classify_reasoning_effort`. A raise that is an `Exception` of the
/// classifier is logged and leaves the turn as it was; a cancellation or a
/// `BaseException` leaves the turn (`except Exception`), and so does an
/// `UnbuiltError`: a classifier part not built is not a classifier that failed.
pub async fn classify_reasoning_effort(
    cx: &CallCx,
    host: &dyn EffortHost,
) -> Result<Option<TurnEvent>, PortError> {
    let Some(classifier) = host.classifier() else {
        return Ok(None);
    };
    if host.already_classified() || host.live_effort_in_force() {
        return Ok(None);
    }
    host.mark_classified();
    let base = host.base_effort();
    let request = EffortRequest {
        tenant_id: host.tenant_id(),
        run_id: host.run_id(),
        session_id: host.session_id(),
        turn_id: host.turn_id(),
        model: host.model(),
        message: host.latest_user_message(),
        base_effort: base.clone(),
    };
    let chosen = match await_port(cx, classifier.choose_effort(cx, request)).await {
        Ok(chosen) => chosen,
        Err(error) => {
            let error = error.swallow_unless_unbuilt()?;
            tracing::warn!(
                target: LOGGER,
                "reasoning effort classifier failed for run={} (err={}); the turn runs at {}",
                host.run_id(),
                error.raised().message(),
                base,
            );
            return Ok(None);
        }
    };
    let Some(chosen) = chosen else {
        return Ok(None);
    };
    if !REASONING_EFFORTS.contains(&chosen.as_str()) {
        tracing::warn!(
            target: LOGGER,
            "reasoning effort classifier chose {} for run={}, which is not one of {}; the turn runs at {}",
            py_str_repr(&chosen),
            host.run_id(),
            REASONING_EFFORTS.join(", "),
            base,
        );
        return Ok(None);
    }
    host.set_classified_effort(&chosen);
    let state = host.state().as_str();
    let payload = json!({
        "from": state,
        "to": state,
        "reason": "reasoning_effort_chosen",
        "reasoning_effort": chosen,
        "base_reasoning_effort": base,
        "turn_id": host.turn_id(),
    });
    let Value::Object(payload) = payload else {
        unreachable!("a json! object literal is an object")
    };
    Ok(Some(TurnEvent::new(
        EventType::StateChanged,
        host.run_id(),
        payload,
    )))
}
