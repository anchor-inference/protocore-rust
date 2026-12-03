// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_CORE_TURN_POLICIES` (`query.py:13714`): the core's policy set as the
//! reference builds it, a `TurnPolicyRegistry` of the policy classes over
//! the module's own functions, so a host reads its `policies`, asks it
//! `at(coordinate)` and merges its own set into it (`merged_with`) as on
//! the pin.
//!
//! The objects are the host's view of the core's set. Where one of them is
//! applied - by a registry the host consults, by the host itself, or as a
//! policy the host installs on an engine - and it is still exactly the
//! object the set was built with (its callables not replaced), the crate's
//! policy of the same name runs instead of the object's callables: the
//! same decision the turn makes, made by the code the turn runs. A turn
//! never reads these objects; it merges the host's set into the crate's
//! own natively.

use std::sync::Arc;

use protocore::runtime::query::policies::skeleton_core_policies;
use protocore::runtime::turn_policies::NativeTurnPolicy;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyTuple};

use super::common::MODULE;

/// One keyword argument of a policy's constructor in the reference's set.
enum Arg {
    /// A name of the module, or an attribute path under one
    /// (`_soft_stop.is_armed`).
    Name(&'static str),
    /// `RunCounter(read=..., charge=..., reset=...)`.
    Counter(&'static str, &'static str, &'static str),
    /// Another class of the module over keyword arguments.
    Object(&'static str, &'static [(&'static str, Arg)]),
}

use Arg::{Counter, Name, Object};

/// The reference's set (`query.py:13714-13895`), constructor by constructor.
const SET: &[(&str, &[(&str, Arg)])] = &[
    (
        "LongFileConvergencePolicy",
        &[
            ("seal", Name("_maybe_seal_longfile_at_voluntary_finish")),
            ("drive", Name("_maybe_drive_longfile_convergence")),
        ],
    ),
    (
        "AnswerFloorPolicy",
        &[
            ("applies", Name("_plain_stop_answer_floor_applies")),
            ("pointer", Name("_pointer_answer_evidence")),
            ("charge_pointer", Name("_charge_pointer_answer_repair")),
            ("release_pointer", Name("_release_pointer_answer_repair")),
            (
                "spend_short_answer_repair",
                Name("_spend_short_answer_repair"),
            ),
            ("append_repair", Name("_append_answer_floor_repair_turn")),
            ("log", Name("_log_answer_floor_repair")),
            ("state_change", Name("_policy_state_change")),
        ],
    ),
    (
        "RunCeilingsPolicy",
        &[
            (
                "tool_call_budget_reached",
                Name("_tool_call_budget_reached"),
            ),
            ("deadline_reached", Name("_terminal_deadline_reached")),
            (
                "has_terminal_tool_result",
                Name("_history_has_terminal_tool_result"),
            ),
            ("has_final_answer", Name("run_has_final_answer")),
            ("enter_wind_down", Name("_enter_soft_stop")),
            ("wind_down_budget", Name("_soft_stop_turn_budget")),
            ("llm_terminal", Name("_emit_llm_terminal")),
            (
                "precondition_exhausted",
                Name("_preconditions.is_exhausted"),
            ),
            (
                "precondition_terminal",
                Name("_emit_tool_precondition_terminal"),
            ),
            ("wind_down_armed", Name("_soft_stop.is_armed")),
            ("wind_down_finalize", Name("_soft_stop.finalize")),
            ("pair_orphans", Name("_policy_pair_orphan_tool_calls")),
            ("transition_event", Name("_emit_state_change")),
            ("message_stop", Name("_policy_message_stop")),
            (
                "log_output_budget_exhausted",
                Name("_log_output_token_budget_exhausted"),
            ),
        ],
    ),
    (
        "EmptyModelTurnPolicy",
        &[
            (
                "empty_rounds",
                Counter(
                    "_empty_rounds_spent",
                    "_charge_empty_round",
                    "_reset_empty_rounds",
                ),
            ),
            (
                "reasoning_cut_rounds",
                Counter(
                    "_reasoning_cut_rounds_spent",
                    "_charge_reasoning_cut_round",
                    "_reset_reasoning_cut_rounds",
                ),
            ),
            (
                "post_tool_nudges",
                Counter(
                    "_post_tool_nudges_spent",
                    "_charge_post_tool_nudge",
                    "_reset_post_tool_nudges",
                ),
            ),
            (
                "append_continue_prompt",
                Name("_append_thinking_continue_prompt"),
            ),
            (
                "append_post_tool_nudge",
                Name("_append_post_tool_empty_nudge"),
            ),
            (
                "continue_prompt_event",
                Name("_policy_continue_prompt_event"),
            ),
            ("reasoning_cut_step", Name("_step_reasoning_after_cut")),
            (
                "reasoning_cut_restore",
                Name("_restore_reasoning_after_cut"),
            ),
            (
                "append_reasoning_cut_nudge",
                Name("_append_reasoning_cut_nudge"),
            ),
            ("reasoning_cut_event", Name("_policy_reasoning_cut_event")),
            ("enter_wind_down", Name("_enter_soft_stop")),
            ("wind_down_budget", Name("_soft_stop_turn_budget")),
            ("llm_terminal", Name("_emit_llm_terminal")),
            ("state_change", Name("_policy_state_change")),
            ("forcing_terminal_call", Name("_forcing_this_request")),
        ],
    ),
    (
        "EmptyCompletionGuardPolicy",
        &[
            (
                "has_terminal_tool_result",
                Name("_history_has_terminal_tool_result"),
            ),
            ("has_final_answer", Name("run_has_final_answer")),
            ("redrives_spent", Name("_empty_completion_redrives_spent")),
            ("charge_redrive", Name("_charge_empty_completion_redrive")),
            (
                "append_redrive_nudge",
                Name("_append_empty_completion_redrive_nudge"),
            ),
            ("empty_terminal", Name("_emit_empty_completion_terminal")),
            ("voluntary_completion", Name("_emit_voluntary_completion")),
            ("state_change", Name("_policy_state_change")),
        ],
    ),
    (
        "PerIterationCompactionPolicy",
        &[
            ("compact", Name("_run_compaction")),
            ("protect_index", Name("current_tool_batch_protect_index")),
            ("prompt_tokens", Name("_current_prompt_tokens")),
        ],
    ),
    (
        "TerminalNudgePolicy",
        &[
            ("required", Name("_terminal_tool_nudge_required")),
            ("append", Name("_append_terminal_tool_nudge")),
            ("state_change", Name("_policy_state_change")),
            (
                "forced",
                Object(
                    "ForcedTerminalCall",
                    &[
                        ("answer_delivered", Name("_terminal_answer_delivered")),
                        ("tool_registered", Name("_terminal_tool_registered")),
                        ("arm", Name("_arm_forced_terminal_call")),
                        ("armed", Name("_forced_terminal.is_armed")),
                        ("release", Name("_release_forced_terminal_call")),
                        (
                            "question_pending",
                            Name("_forced_terminal_question_pending"),
                        ),
                        ("working_again", Name("_forced_terminal_working_again")),
                        ("work_requested", Name("_forced_terminal_work_requested")),
                        (
                            "write_first_before_sealing",
                            Name("_forced_terminal_write_first_before_sealing"),
                        ),
                        ("slot_taken", Name("_forced_terminal_slot_taken")),
                        ("charge", Name("_forced_terminal.charge_attempt")),
                        ("set_mode", Name("_forced_terminal.set_request_mode")),
                        ("exhausted", Name("_forced_terminal.exhausted")),
                        ("complete", Name("_complete_on_delivered_answer")),
                    ],
                ),
            ),
        ],
    ),
    (
        "CancellationPolicy",
        &[("teardown", Name("_emit_dispatch_cancel_teardown"))],
    ),
    (
        "OutputCapRecoveryPolicy",
        &[
            (
                "recoveries",
                Counter(
                    "_output_recoveries_spent",
                    "_charge_output_recovery",
                    "_reset_output_recoveries",
                ),
            ),
            (
                "salvage",
                Object(
                    "TruncationSalvage",
                    &[
                        ("state_path", Name("_truncated_call_state_path")),
                        ("partial_content", Name("_salvage_truncated_content")),
                        ("land_partial", Name("_salvage_truncated_write_to_disk")),
                        (
                            "recovery_text",
                            Name("_build_truncation_chunk_recovery_text"),
                        ),
                        (
                            "is_content_mutation",
                            Name("_is_content_mutation_truncation"),
                        ),
                        ("paths", Name("_truncated_call_paths")),
                        ("driver_enabled", Name("_longfile.is_enabled")),
                        ("chunkable_names", Name("_run_chunkable_write_names")),
                        ("note_truncated", Name("_longfile.note_truncated_mutation")),
                        ("register_turn", Name("_longfile.register_completed_turn")),
                    ],
                ),
            ),
            ("dispatch", Name("_dispatch_tool")),
            ("admit", Name("_admit_tool_calls")),
            ("wound_down", Name("_wind_down_refuses_every_call")),
            ("hold_message_calls", Name("_hold_message_calls")),
            ("release_message_calls", Name("_release_message_calls")),
            ("park", Name("_park_pause_interrupt")),
            ("parked_event", Name("_interrupt_parked_event")),
            (
                "result_is_terminal",
                Name("_history_tool_result_is_terminal"),
            ),
            ("pair_orphans", Name("_policy_pair_orphan_tool_calls")),
            (
                "recovery_result_event",
                Name("_policy_truncation_result_event"),
            ),
            ("wind_down", Name("_enter_soft_stop")),
            ("wind_down_budget", Name("_soft_stop_turn_budget")),
            ("pin_backstop", Name("_pin_terminal_backstop")),
            ("llm_terminal", Name("_emit_llm_terminal")),
            ("state_event", Name("_policy_state_payload_event")),
        ],
    ),
    (
        "TerminalToolFinishPolicy",
        &[("pair_orphans", Name("_policy_pair_orphan_tool_calls"))],
    ),
    (
        "StreamLoopGuardPolicy",
        &[
            (
                "nudges",
                Counter(
                    "_loop_guard_nudges_spent",
                    "_charge_loop_guard_nudge",
                    "_reset_loop_guard_nudges",
                ),
            ),
            ("block_identical", Name("_block_identical_tools")),
            ("guard_event", Name("_policy_loop_guard_event")),
        ],
    ),
    (
        "ProviderFailurePolicy",
        &[
            ("advance_chain", Name("_advance_provider_chain")),
            ("context_overflow", Name("_handle_context_window_exceeded")),
            (
                "has_preserved_answer",
                Name("_preserve_completed_answer_on_stream_error"),
            ),
            (
                "has_terminal_tool_result",
                Name("_history_has_terminal_tool_result"),
            ),
            ("has_final_answer", Name("run_has_final_answer")),
            ("produced_output", Name("_run_produced_output")),
            (
                "preserved_finish",
                Name("_complete_run_on_preserved_answer"),
            ),
            ("wind_down", Name("_enter_soft_stop")),
            ("wind_down_budget", Name("_soft_stop_turn_budget")),
            ("llm_terminal", Name("_emit_llm_terminal")),
            ("fallback_event", Name("_policy_fallback_event")),
            ("retry_event", Name("_policy_transient_retry_event")),
            ("commit_usage", Name("_policy_commit_usage")),
            ("backoff", Name("_transient_retry_backoff_seconds")),
            ("may_retry", Name("_transient_retry_permitted")),
            ("await_backoff", Name("_await_transient_retry_backoff")),
            (
                "retries",
                Counter(
                    "_transient_retries_spent",
                    "_charge_transient_retry",
                    "_reset_transient_retries",
                ),
            ),
            ("log_crash", Name("_policy_log_stream_crash")),
            ("log_failure", Name("_policy_log_stream_failure")),
            ("model_changed_event", Name("_model_changed_event")),
            ("current_rung", Name("_current_chain_rung")),
            ("draw_retry", Name("_draw_transient_retry")),
        ],
    ),
    (
        "TruncatedToolCallRecoveryPolicy",
        &[
            (
                "recoveries",
                Counter(
                    "_truncation_recoveries_spent",
                    "_charge_truncation_recovery",
                    "_reset_truncation_recoveries",
                ),
            ),
            ("llm_terminal", Name("_emit_llm_terminal")),
            ("dispatch", Name("_dispatch_tool")),
            ("admit", Name("_admit_tool_calls")),
            ("carry_message_calls", Name("_carry_message_calls")),
            ("release_message_calls", Name("_release_message_calls")),
            ("park", Name("_park_pause_interrupt")),
            ("parked_event", Name("_interrupt_parked_event")),
            (
                "result_is_terminal",
                Name("_history_tool_result_is_terminal"),
            ),
            ("pair_orphans", Name("_policy_pair_orphan_tool_calls")),
            (
                "recovery_result_event",
                Name("_policy_truncation_result_event"),
            ),
        ],
    ),
];

/// The keywords a constructor was given, with the objects.
type Given = Vec<(String, Py<PyAny>)>;

/// One policy of the set: the object, the name the crate knows its policy
/// by, and the callables it was built with (`self._<keyword>`).
struct Member {
    policy: Py<PyAny>,
    name: String,
    fields: Given,
}

struct CoreSet {
    registry: Py<PyAny>,
    members: Vec<Member>,
}

static CORE: PyOnceLock<CoreSet> = PyOnceLock::new();

/// `getattr` along a dotted path of the module.
fn resolve<'py>(module: &Bound<'py, PyAny>, path: &str) -> PyResult<Bound<'py, PyAny>> {
    let mut at = module.clone();
    for part in path.split('.') {
        at = at.getattr(part)?;
    }
    Ok(at)
}

fn value<'py>(module: &Bound<'py, PyAny>, arg: &Arg) -> PyResult<Bound<'py, PyAny>> {
    match arg {
        Name(path) => resolve(module, path),
        Counter(read, charge, reset) => {
            let kw = PyDict::new(module.py());
            kw.set_item("read", resolve(module, read)?)?;
            kw.set_item("charge", resolve(module, charge)?)?;
            kw.set_item("reset", resolve(module, reset)?)?;
            module.getattr("RunCounter")?.call((), Some(&kw))
        }
        Object(class, args) => construct(module, class, args).map(|(made, _)| made),
    }
}

/// `class(**args)` of the module, and the keywords it was given.
fn construct<'py>(
    module: &Bound<'py, PyAny>,
    class: &str,
    args: &[(&str, Arg)],
) -> PyResult<(Bound<'py, PyAny>, Given)> {
    let kw = PyDict::new(module.py());
    let mut given = Vec::with_capacity(args.len());
    for (name, arg) in args {
        let made = value(module, arg)?;
        given.push(((*name).to_owned(), made.clone().unbind()));
        kw.set_item(*name, made)?;
    }
    Ok((module.getattr(class)?.call((), Some(&kw))?, given))
}

fn build(py: Python<'_>) -> PyResult<CoreSet> {
    // While the facade module runs its body this is the module object it
    // fills, every name above `_CORE_TURN_POLICIES` already in it.
    let module = py.import(MODULE)?.into_any();
    let mut members = Vec::with_capacity(SET.len());
    let mut policies = Vec::with_capacity(SET.len());
    for (class, args) in SET {
        let (policy, fields) = construct(&module, class, args)?;
        let name: String = policy.getattr("name")?.extract()?;
        members.push(Member {
            policy: policy.clone().unbind(),
            name,
            fields,
        });
        policies.push(policy);
    }
    let registry = module
        .getattr("TurnPolicyRegistry")?
        .call1((PyTuple::new(py, policies)?,))?;
    Ok(CoreSet {
        registry: registry.unbind(),
        members,
    })
}

fn core_set(py: Python<'_>) -> PyResult<&CoreSet> {
    if let Some(made) = CORE.get(py) {
        return Ok(made);
    }
    // Reading the facade module runs it when it is not loaded yet, and its
    // own import of this name builds the set first: take that one then.
    py.import(MODULE)?;
    if let Some(made) = CORE.get(py) {
        return Ok(made);
    }
    let made = build(py)?;
    let _ = CORE.set(py, made);
    Ok(CORE.get(py).expect("the core set was just set"))
}

/// `_CORE_TURN_POLICIES`, built when first read.
pub(super) fn core_registry(py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(core_set(py)?.registry.clone_ref(py))
}

/// Whether an object of the core set is changed now: set when a policy
/// object is written to ([`note_changed`]), so a turn asks without taking
/// the GIL while the set is as it was built.
static MODIFIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a core policy object may be changed (see [`MODIFIED`]).
pub(crate) fn any_modified() -> bool {
    MODIFIED.load(std::sync::atomic::Ordering::Acquire)
}

/// A policy object was written to: when it is one of the core set's, the
/// flag follows whether any of the set is changed now.
pub(crate) fn note_changed(py: Python<'_>) -> PyResult<()> {
    let Some(set) = CORE.get(py) else {
        return Ok(());
    };
    let mut changed = false;
    for member in &set.members {
        if pristine(member.policy.bind(py))?.is_none() {
            changed = true;
            break;
        }
    }
    MODIFIED.store(changed, std::sync::atomic::Ordering::Release);
    Ok(())
}

/// The objects of the core set the host changed since they were built.
pub(crate) fn modified(py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
    let Some(set) = CORE.get(py) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for member in &set.members {
        if pristine(member.policy.bind(py))?.is_none() {
            out.push(member.policy.clone_ref(py));
        }
    }
    Ok(out)
}

/// The crate's name for `policy` when it is one of the core set's objects
/// with every callable it was built with still in place. Before the set is
/// built no object is one of it.
pub(crate) fn pristine(policy: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let py = policy.py();
    let Some(set) = CORE.get(py) else {
        return Ok(None);
    };
    let Some(member) = set.members.iter().find(|m| m.policy.bind(py).is(policy)) else {
        return Ok(None);
    };
    for (keyword, given) in &member.fields {
        // A class that keeps no `_<keyword>` attribute (a frozen one) cannot
        // have it replaced.
        if let Some(now) = policy.getattr_opt(format!("_{keyword}").as_str())?
            && !now.is(given.bind(py))
        {
            return Ok(None);
        }
    }
    Ok(Some(member.name.clone()))
}

/// The crate's core policy `name` over `engine`.
fn crate_policy(
    engine: &protocore::runtime::query_engine::QueryEngine,
    name: &str,
) -> PyResult<Arc<dyn NativeTurnPolicy>> {
    skeleton_core_policies(engine)
        .policies()
        .iter()
        .find(|p| p.name() == name)
        .cloned()
        .ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err(format!(
                "the core's policy set has no policy {name:?}"
            ))
        })
}

/// `async for evt in policy.apply(turn)` for a policy of the core set as
/// it was built: the crate's policy of its name, over the turn's engine.
/// `None` for any other object.
pub(crate) fn apply_if_core(
    policy: &Bound<'_, PyAny>,
    turn: &Bound<'_, PyAny>,
) -> PyResult<Option<Py<PyAny>>> {
    let Some(name) = pristine(policy)? else {
        return Ok(None);
    };
    crate::bind::terminal::policies::apply_native(turn, move |engine| crate_policy(engine, &name))
        .map(Some)
}
