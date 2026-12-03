// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/soft_stop.py @ ea08fcd.
//!
//! The one wind-down: how a run that must stop early still delivers an
//! answer. Say so (a localised notice in the transcript), take the tools away
//! (the surface becomes the terminal tool, plus the artifact sealer while an
//! artifact is open - [`restricted_policy`], applied last by the engine's
//! effective tool policy), make it write, let it finish
//! (`stop_reason="soft_stop"`). Every step is a `STATE_CHANGED` reason.
//!
//! The state the pin keeps on the engine as `_soft_stop_cause` and
//! `_soft_stop_stage` is [`SoftStopState`], the engine's slot of this
//! module; `_run_cause` is the engine state's `run_cause`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::llm::ProviderFailure;
use crate::contracts::outcome::{RunCause, RunOutcome};
use crate::contracts::runtime_constants::{LoopConstants, override_text, text_or_default};
use crate::contracts::tool_registry::ToolVisibilityPolicy;
use crate::contracts::types::{
    Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_SOFT_STOP,
};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::runtime::events::{EventType, TurnEvent};
use crate::runtime::longfile_convergence::{self, LongfileState};
use crate::runtime::query_engine::QueryEngine;
use crate::runtime::query_engine::history::this_run_messages;

pub use crate::runtime::turn_policies::soft_stop_causes::{
    CAUSE_DEADLINE, CAUSE_MAX_TURNS, CAUSE_MODEL_NO_PROGRESS, CAUSE_OUTPUT_TOKEN_BUDGET,
    CAUSE_PROVIDER_ERROR, CAUSE_TOOL_CALL_BUDGET, STOP_REASON,
};

/// Logger of the module.
pub const LOGGER: &str = "protocore.runtime.soft_stop";

/// `CAUSES` (`soft_stop.py:76`).
pub const CAUSES: [&str; 6] = [
    CAUSE_TOOL_CALL_BUDGET,
    CAUSE_MAX_TURNS,
    CAUSE_OUTPUT_TOKEN_BUDGET,
    CAUSE_DEADLINE,
    CAUSE_PROVIDER_ERROR,
    CAUSE_MODEL_NO_PROGRESS,
];

/// `FAILING_CAUSES` (`:93`): after these a wound-down run has failed.
pub const FAILING_CAUSES: [&str; 2] = [CAUSE_PROVIDER_ERROR, CAUSE_MODEL_NO_PROGRESS];

/// No wind-down stage.
pub const STAGE_NONE: &str = "";
/// The model was told the run is winding down.
pub const STAGE_NOTIFIED: &str = "notified";
/// The tools were withdrawn from the request.
pub const STAGE_WITHDRAWN: &str = "tools_withdrawn";
/// The run was finalised.
pub const STAGE_FINALIZED: &str = "finalized";

/// The reason recorded when the model is told.
pub const REASON_NOTIFIED: &str = "soft_stop_notified";
/// The reason recorded when the tools are withdrawn.
pub const REASON_WITHDRAWN: &str = "soft_stop_tools_withdrawn";
/// The reason recorded when the run is finalised.
pub const REASON_FINALIZED: &str = "soft_stop_finalized";

/// `NO_TOOL_SENTINEL` (`:170`): a name no tool can have, so a whitelist
/// can say "no tools".
pub const NO_TOOL_SENTINEL: &str = "\x00protocore.no-tool";

/// `outcome_of(cause_name)` (`:98`).
pub fn outcome_of(cause_name: &str) -> RunOutcome {
    if FAILING_CAUSES.contains(&cause_name) {
        RunOutcome::Failed
    } else {
        RunOutcome::WoundDown
    }
}

/// The engine's wind-down state (`query_engine.py:1584-1585`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SoftStopState {
    /// `_soft_stop_cause`: `None` or empty is not armed.
    pub cause: Option<String>,
    /// `_soft_stop_stage`.
    pub stage: String,
}

impl SoftStopState {
    /// The state's keys of `QueryEngine.snapshot()` (`soft_stop_cause`,
    /// `soft_stop_stage`; `run_cause` is the engine state's).
    pub fn snapshot_fields(&self) -> Vec<(&'static str, Value)> {
        vec![
            (
                "soft_stop_cause",
                self.cause.clone().map_or(Value::Null, Value::from),
            ),
            ("soft_stop_stage", Value::from(self.stage.clone())),
        ]
    }

    /// `is_armed(engine)` (`:126`).
    pub fn is_armed(&self) -> bool {
        self.cause.as_deref().is_some_and(|c| !c.is_empty())
    }

    /// `cause(engine)` (`:131`).
    pub fn cause(&self) -> Option<&str> {
        self.cause.as_deref().filter(|c| !c.is_empty())
    }

    /// `stage(engine)` (`:135`).
    pub fn stage(&self) -> &str {
        &self.stage
    }

    /// `tools_withdrawn(engine)` (`:139`).
    pub fn tools_withdrawn(&self) -> bool {
        self.stage == STAGE_WITHDRAWN || self.stage == STAGE_FINALIZED
    }
}

/// `ValueError` of [`enter`] for a cause that is not one of [`CAUSES`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown soft-stop cause: {0}")]
#[non_exhaustive]
pub struct UnknownCause(pub String);

/// `is_enabled(engine)` (`:122`).
pub fn is_enabled(rc: &LoopConstants) -> bool {
    rc.soft_stop_enabled
}

/// `terminal_surface(engine)` (`:182`): the terminal tool, plus the sealer
/// while an artifact is open; empty without a terminal tool.
pub fn terminal_surface_of(
    expected_terminal_tool: Option<&str>,
    rc: &LoopConstants,
    roles: &crate::contracts::tool_roles::ToolRoleMap,
    longfile: &LongfileState,
) -> BTreeSet<String> {
    let Some(terminal_tool) = expected_terminal_tool.filter(|t| !t.is_empty()) else {
        return BTreeSet::new();
    };
    let mut names = BTreeSet::from([terminal_tool.to_string()]);
    if longfile.terminal_seal_required(rc)
        && let Some(sealing) = longfile_convergence::sealing_tool_name(roles)
    {
        names.insert(sealing);
    }
    names
}

/// `restricted_policy(policy, allowed)` (`:214`): `visible` becomes exactly
/// the allowed set (the sentinel when it is empty), `pinned` and
/// `forced_pinned` are reduced to it.
pub fn restricted_policy(
    policy: &ToolVisibilityPolicy,
    allowed: &BTreeSet<String>,
) -> ToolVisibilityPolicy {
    let visible = if allowed.is_empty() {
        BTreeSet::from([NO_TOOL_SENTINEL.to_string()])
    } else {
        allowed.clone()
    };
    ToolVisibilityPolicy {
        visible,
        blocked: policy.blocked.clone(),
        run_disabled: Default::default(),
        pinned: policy.pinned.intersection(allowed).cloned().collect(),
        forced_pinned: policy
            .forced_pinned
            .intersection(allowed)
            .cloned()
            .collect(),
    }
}

/// `notification_text(engine, *, cause_name)` (`:240`).
pub fn notification_text(rc: &LoopConstants, cause_name: &str) -> String {
    let or_general = |own: &str| -> String {
        if own.is_empty() {
            rc.soft_stop_notice_text.clone()
        } else {
            own.to_string()
        }
    };
    let template = match cause_name {
        CAUSE_PROVIDER_ERROR => or_general(&rc.soft_stop_notice_text_provider_error),
        CAUSE_MODEL_NO_PROGRESS => or_general(&rc.soft_stop_notice_text_model_no_progress),
        CAUSE_DEADLINE => or_general(&rc.soft_stop_notice_text_deadline),
        _ => rc.soft_stop_notice_text.clone(),
    };
    if template.is_empty() {
        return String::new();
    }
    template.replace("{cause}", cause_name)
}

/// The notice message `_append_notice` appends (`:340`), or `None` when the
/// text is empty.
pub fn notice_message(rc: &LoopConstants, cause_name: &str) -> Option<Message> {
    let text = notification_text(rc, cause_name);
    if text.is_empty() {
        return None;
    }
    let mut message = Message::text_message(MessageRole::User, text);
    message.metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
        Value::from(SYNTHETIC_RECOVERY_SOFT_STOP),
    );
    Some(message)
}

fn is_notice(message: &Message) -> bool {
    message
        .metadata
        .get(SYNTHETIC_RECOVERY_METADATA_KEY)
        .and_then(Value::as_str)
        == Some(SYNTHETIC_RECOVERY_SOFT_STOP)
}

/// How many notices a history carries, kept with it and brought up to
/// date by the messages appended since
/// ([`crate::ports::history::HistoryFact`]).
#[derive(Default)]
pub struct Notices {
    /// In the whole history.
    all: usize,
    /// In this run's messages (`_this_run_messages`).
    of_this_run: usize,
}

impl crate::ports::history::HistoryFact for Notices {
    fn take(&mut self, _index: usize, message: &std::sync::Arc<Message>) {
        if !is_notice(message) {
            return;
        }
        self.all += 1;
        if message
            .metadata
            .get(crate::contracts::types::SESSION_HISTORY_SEED_METADATA_KEY)
            != Some(&Value::Bool(true))
        {
            self.of_this_run += 1;
        }
    }
}

/// `_has_notice(engine)` (`:333`): this run's history carries the notice.
pub fn has_notice(history: &HistorySnapshot) -> bool {
    history.fact(|notices: &Notices| notices.of_this_run > 0)
}

/// [`has_notice`] by a pass over the whole history, as the reference makes
/// it: what the kept count is checked against.
#[doc(hidden)]
pub fn has_notice_by_pass(history: &HistorySnapshot) -> bool {
    this_run_messages(history).any(is_notice)
}

/// The history without the notices (`leave`, `:381`), and how many were
/// removed.
pub fn without_notices(history: &HistorySnapshot) -> (HistorySnapshot, usize) {
    let removed = history.fact(|notices: &Notices| notices.all);
    if removed == 0 {
        return (history.clone(), 0);
    }
    let kept = (0..history.len())
        .filter_map(|index| history.get_shared(index))
        .filter(|m| !is_notice(m))
        .cloned()
        .collect();
    (kept, removed)
}

/// `_state_event(engine, reason, *, cause_name, **extra)` (`:424`).
pub fn state_event(
    run_id: &str,
    state_value: &str,
    reason: &str,
    cause_name: &str,
    extra: Map<String, Value>,
) -> TurnEvent {
    let mut payload = Map::new();
    payload.insert("from".into(), Value::from(state_value));
    payload.insert("to".into(), Value::from(state_value));
    payload.insert("reason".into(), Value::from(reason));
    payload.insert("soft_stop_cause".into(), Value::from(cause_name));
    payload.extend(extra);
    TurnEvent::new(EventType::StateChanged, run_id, payload)
}

// ---- over the engine --------------------------------------------------------

fn with_slot<R>(engine: &QueryEngine, f: impl FnOnce(&mut SoftStopState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

/// The engine's wind-down state, copied.
pub fn state(engine: &QueryEngine) -> SoftStopState {
    with_slot(engine, |s| s.clone())
}

/// `is_armed(engine)`.
pub fn is_armed(engine: &QueryEngine) -> bool {
    with_slot(engine, |s| s.is_armed())
}

/// `cause(engine)`.
pub fn cause(engine: &QueryEngine) -> Option<String> {
    with_slot(engine, |s| s.cause().map(str::to_string))
}

/// `stage(engine)`.
pub fn stage(engine: &QueryEngine) -> String {
    with_slot(engine, |s| s.stage.clone())
}

/// `tools_withdrawn(engine)`.
pub fn tools_withdrawn(engine: &QueryEngine) -> bool {
    with_slot(engine, |s| s.tools_withdrawn())
}

/// `terminal_surface(engine)`.
pub fn terminal_surface(engine: &QueryEngine) -> BTreeSet<String> {
    let config = engine.config();
    let longfile = engine
        .slots()
        .with_unwitnessed(|l: &mut LongfileState| l.clone());
    terminal_surface_of(
        config.expected_terminal_tool.as_deref(),
        &config.rc,
        &config.tool_roles,
        &longfile,
    )
}

/// The run-constant name of the general refusal reason; a cause's own is
/// this with `_<cause>` appended.
pub const REFUSAL_REASON_FIELD: &str = "soft_stop_refusal_reason";

/// `CAUSE_REFUSAL_REASONS`: what each cause says about itself where a refused
/// call is explained to the model, read off the run constants' own defaults
/// (one per cause, by name). A run's own wording is [`refusal_reason`].
pub fn cause_refusal_reasons() -> Vec<(&'static str, String)> {
    let defaults = LoopConstants::default().to_document();
    let mut names = CAUSES;
    names.sort_unstable();
    names
        .into_iter()
        .map(|name| {
            let field = format!("{REFUSAL_REASON_FIELD}_{name}");
            let reason = defaults
                .get(&field)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (name, reason)
        })
        .collect()
}

/// `REFUSAL_REASON_UNKNOWN`: the reason given when the wind-down is in force
/// but names no known cause (a snapshot written by a build that kept none).
pub fn refusal_reason_unknown() -> String {
    text_or_default(None, REFUSAL_REASON_FIELD)
}

/// `refusal_reason(engine)`: the reason to give a model whose call the
/// wind-down refuses - the run's constant for the bound that ended it. A
/// cause whose own constant is blank takes that cause's default wording, so
/// clearing an override never loses the cause; a wind-down that recorded no
/// cause takes the general reason, which itself falls back to its default.
pub fn refusal_reason(engine: &QueryEngine) -> String {
    let rc = engine.rc();
    let own = match cause(engine).as_deref() {
        Some(CAUSE_TOOL_CALL_BUDGET) => &rc.soft_stop_refusal_reason_tool_call_budget,
        Some(CAUSE_MAX_TURNS) => &rc.soft_stop_refusal_reason_max_turns,
        Some(CAUSE_OUTPUT_TOKEN_BUDGET) => &rc.soft_stop_refusal_reason_output_token_budget,
        Some(CAUSE_DEADLINE) => &rc.soft_stop_refusal_reason_deadline,
        Some(CAUSE_PROVIDER_ERROR) => &rc.soft_stop_refusal_reason_provider_error,
        Some(CAUSE_MODEL_NO_PROGRESS) => &rc.soft_stop_refusal_reason_model_no_progress,
        _ => return override_text(&rc, REFUSAL_REASON_FIELD),
    };
    // A cleared field is its cause's own default, never the general reason:
    // the cause is the fact the refusal exists to state.
    if !own
        .chars()
        .all(crate::runtime::text_analysis::pystr::is_space)
    {
        return own.clone();
    }
    let name = cause(engine).unwrap_or_default();
    cause_refusal_reasons()
        .into_iter()
        .find(|(cause_name, _)| *cause_name == name)
        .map(|(_, reason)| reason)
        .unwrap_or_default()
}

/// `refusal_message(engine, tool_name, terminal_tool)`: what a call the
/// wind-down refuses is answered with. With a terminal tool the model is told
/// to call it; without one there is nothing left to call, and it is told to
/// write its answer instead.
pub fn refusal_message(
    engine: &QueryEngine,
    tool_name: &str,
    terminal_tool: Option<&str>,
) -> String {
    let rc = engine.rc();
    let terminal_tool = terminal_tool.filter(|t| !t.is_empty());
    let template = override_text(
        &rc,
        if terminal_tool.is_some() {
            "soft_stop_refusal_text"
        } else {
            "soft_stop_refusal_text_no_terminal"
        },
    );
    template
        .replace("{tool}", tool_name)
        .replace("{reason}", &refusal_reason(engine))
        .replace("{terminal_tool}", terminal_tool.unwrap_or(""))
}

/// `record_refusal(engine, tool_call_id)`: note that the wind-down refused
/// the call `tool_call_id`, to be reported once its snapshot is out.
///
/// Idempotent per call id: a call re-driven after a pod change, with the id
/// it already had, is the same refusal and counts once.
pub fn record_refusal(engine: &QueryEngine, tool_call_id: &str) {
    engine.with_state_host(|s| {
        if s.refused_tool_call_ids.insert(tool_call_id.to_owned()) {
            s.refused_calls_unreported += 1;
        }
    });
}

/// `await report_refusals(engine)`: hand the refusals not yet reported to
/// the host's refused-call counter.
///
/// Called after the snapshot holding the call ids was written, never before:
/// reporting first and persisting second would, on a pod lost in between,
/// report the call again when the run is re-driven. Attributed to the root
/// run, like the tool-error count. Never raises - it is telemetry.
pub async fn report_refusals(engine: &QueryEngine, cx: &CallCx) -> Result<(), PortError> {
    let pending = engine.with_state_host(|s| s.refused_calls_unreported);
    if pending <= 0 {
        return Ok(());
    }
    let state = engine.run_state();
    // The counter is the host's, read off its object of the state now. The
    // pin reads it off the state directly and never raises here: a host that
    // cannot be read leaves the counter as the handle last held it, and the
    // refusals stay owed until the read goes through.
    match state.pull_from_host(cx) {
        Ok(()) => {}
        Err(PortError::Exception(raised)) if !raised.is_instance("protocore._rs.UnbuiltError") => {
            tracing::warn!(
                target: LOGGER,
                "refused_call_counter read of the run state failed run_id={}",
                engine.config().run_id
            );
            return Ok(());
        }
        Err(other) => return Err(other),
    }
    engine.with_state_host(|s| s.refused_calls_unreported = 0);
    let Some(counter) = state.with(|d| d.refused_call_counter.clone()) else {
        return Ok(());
    };
    let target = state
        .with(|d| d.root_run_id.clone())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| engine.config().run_id.clone());
    match counter
        .increment_refused_tool_calls_count(cx, &target, pending)
        .await
    {
        Ok(()) => Ok(()),
        Err(PortError::Exception(raised)) if !raised.is_instance("protocore._rs.UnbuiltError") => {
            tracing::warn!(
                target: LOGGER,
                "refused_call_counter increment failed run_id={target}"
            );
            Ok(())
        }
        Err(other) => Err(other),
    }
}

/// Put the wind-down notice of `cause_name` at the end of the engine's history.
pub fn append_notice(engine: &QueryEngine, cause_name: &str) {
    if let Some(message) = notice_message(&engine.rc(), cause_name) {
        engine.set_history(engine.history().pushed(message));
    }
}

/// `enter(engine, *, cause_name, detail, failure)` (`:271`): idempotent; a
/// second call returns no events.
pub fn enter(
    engine: &QueryEngine,
    cause_name: &str,
    detail: &str,
    failure: Option<ProviderFailure>,
) -> Result<Vec<TurnEvent>, UnknownCause> {
    if is_armed(engine) {
        return Ok(Vec::new());
    }
    if !CAUSES.contains(&cause_name) {
        return Err(UnknownCause(
            crate::runtime::longfile_convergence::py_str_repr(cause_name),
        ));
    }
    with_slot(engine, |s| {
        s.cause = Some(cause_name.to_string());
        s.stage = STAGE_NOTIFIED.to_string();
    });
    engine.with_state_host(|s| {
        s.run_cause = Some(RunCause {
            kind: cause_name.to_string(),
            detail: detail.to_string(),
            failure,
        });
    });
    append_notice(engine, cause_name);

    let config = engine.config();
    let allowed = terminal_surface(engine);
    let extra = || {
        let mut extra = Map::new();
        if !detail.is_empty() {
            extra.insert("soft_stop_detail".into(), Value::from(detail));
        }
        extra
    };
    let state_value = engine.state().as_str();
    let mut events = vec![state_event(
        &config.run_id,
        state_value,
        REASON_NOTIFIED,
        cause_name,
        extra(),
    )];
    with_slot(engine, |s| s.stage = STAGE_WITHDRAWN.to_string());
    let mut withdrawn = Map::new();
    withdrawn.insert(
        "allowed_tools".into(),
        Value::Array(allowed.iter().cloned().map(Value::from).collect()),
    );
    withdrawn.extend(extra());
    events.push(state_event(
        &config.run_id,
        engine.state().as_str(),
        REASON_WITHDRAWN,
        cause_name,
        withdrawn,
    ));
    let joined = allowed.iter().cloned().collect::<Vec<_>>().join(",");
    tracing::warn!(
        target: LOGGER,
        "DIAG query.soft_stop.entered run={} tenant={} cause={} allowed_tools={}",
        config.run_id,
        config.tenant_id,
        cause_name,
        if joined.is_empty() { "-" } else { &joined },
    );
    Ok(events)
}

/// `restore(engine)` (`:351`): put the notice back in front of a resumed run
/// that is still wound down.
pub fn restore(engine: &QueryEngine) {
    if engine.is_terminal() {
        return;
    }
    let armed = with_slot(engine, |s| {
        s.is_armed().then(|| s.cause().unwrap_or("").to_string())
    });
    if let Some(cause_name) = armed
        && !has_notice(&engine.history())
    {
        append_notice(engine, &cause_name);
    }
}

/// `leave(engine)` (`:369`): take the notices out of history; how many.
pub fn leave(engine: &QueryEngine) -> usize {
    let (kept, removed) = without_notices(&engine.history());
    engine.set_history(kept);
    removed
}

/// `finalize(engine)` (`:394`): mark the wind-down complete, once.
pub fn finalize(engine: &QueryEngine) -> Option<TurnEvent> {
    let cause_name = with_slot(engine, |s| {
        if !s.is_armed() || s.stage == STAGE_FINALIZED {
            return None;
        }
        s.stage = STAGE_FINALIZED.to_string();
        Some(s.cause().unwrap_or("").to_string())
    })?;
    let mut extra = Map::new();
    extra.insert(
        "has_final_answer".into(),
        Value::Bool(engine.has_final_answer()),
    );
    Some(state_event(
        &engine.config().run_id,
        engine.state().as_str(),
        REASON_FINALIZED,
        &cause_name,
        extra,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_policy_narrows_to_the_allowed_set() {
        let policy = ToolVisibilityPolicy {
            visible: BTreeSet::new(),
            blocked: BTreeSet::from(["x".to_string()]),
            run_disabled: Default::default(),
            pinned: BTreeSet::from(["Read".to_string(), "Done".to_string()]),
            forced_pinned: BTreeSet::from(["Done".to_string(), "Grep".to_string()]),
        };
        let allowed = BTreeSet::from(["Done".to_string()]);
        let narrowed = restricted_policy(&policy, &allowed);
        assert_eq!(narrowed.visible, allowed);
        assert_eq!(narrowed.pinned, allowed);
        assert_eq!(narrowed.forced_pinned, allowed);
        assert_eq!(narrowed.blocked, policy.blocked);
        let none = restricted_policy(&policy, &BTreeSet::new());
        assert_eq!(none.visible, BTreeSet::from([NO_TOOL_SENTINEL.to_string()]));
        assert!(none.pinned.is_empty() && none.forced_pinned.is_empty());
    }

    #[test]
    fn the_cause_that_is_not_a_budget_names_itself() {
        let mut rc = LoopConstants {
            soft_stop_notice_text: "general {cause}".into(),
            soft_stop_notice_text_provider_error: "provider {cause}".into(),
            soft_stop_notice_text_deadline: String::new(),
            ..LoopConstants::default()
        };
        assert_eq!(
            notification_text(&rc, CAUSE_PROVIDER_ERROR),
            "provider provider_error"
        );
        assert_eq!(notification_text(&rc, CAUSE_DEADLINE), "general deadline");
        assert_eq!(notification_text(&rc, CAUSE_MAX_TURNS), "general max_turns");
        rc.soft_stop_notice_text = String::new();
        assert!(notice_message(&rc, CAUSE_MAX_TURNS).is_none());
    }

    #[test]
    fn outcomes_and_state() {
        assert_eq!(outcome_of(CAUSE_PROVIDER_ERROR), RunOutcome::Failed);
        assert_eq!(outcome_of(CAUSE_MAX_TURNS), RunOutcome::WoundDown);
        let mut s = SoftStopState::default();
        assert!(!s.is_armed() && !s.tools_withdrawn());
        s.cause = Some(String::new());
        assert!(!s.is_armed());
        s.cause = Some(CAUSE_DEADLINE.into());
        s.stage = STAGE_WITHDRAWN.into();
        assert!(s.is_armed() && s.tools_withdrawn());
    }

    #[test]
    fn leaving_removes_every_notice() {
        let rc = LoopConstants::default();
        let notice = notice_message(&rc, CAUSE_MAX_TURNS).expect("default notice");
        let history: HistorySnapshot = vec![
            Message::text_message(MessageRole::User, "q"),
            notice.clone(),
            notice,
        ]
        .into();
        assert!(has_notice(&history));
        let (kept, removed) = without_notices(&history);
        assert_eq!((kept.len(), removed), (1, 2));
    }
}
