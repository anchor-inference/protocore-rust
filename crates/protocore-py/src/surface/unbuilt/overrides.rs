// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The private steps of a pin class that the native class does not call.
//!
//! The pin's `ToolDispatcher.dispatch` calls `self._post_tool_use(...)`, its
//! `HookManager` calls `self._call(...)`, a pydantic model of the pin runs the
//! validators its class body names: a host that subclasses the class and
//! redefines such a step (or puts one on an instance) changes what the pin
//! does. The native class runs its own translation of the step and never
//! looks the name up, so the redefinition would be passed over in silence.
//!
//! Every name of [`STEPS`] is therefore refused where it is defined, once:
//!
//! * on a subclass, when the class statement runs: the native class gets an
//!   `__init_subclass__` that walks the new class's MRO down to it and
//!   raises `UnbuiltError` naming the step, the class that defines it and
//!   why the native class does not call it (the class's own
//!   `__init_subclass__`, when it had one, runs first);
//! * on an instance (`instance`), for a class whose objects carry a
//!   dictionary: the class's `__setattr__` refuses the name the same way
//!   and passes every other one to the `__setattr__` it had.
//!
//! Nothing is added to a call of the class or to any method the turn runs.
//! `unbuilt_steps()` lists the table for the gate (`member_parity`), which
//! holds it to the exceptions the gate allows.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple, PyType};

use super::{UnbuiltError, note_unbuilt_hit};
use crate::surface::namespace;

/// One class: its module, its name, the steps refused, why the native class
/// does not call them, and whether its instances carry a dictionary the
/// steps could be written into.
pub(crate) struct Steps {
    pub module: &'static str,
    pub class: &'static str,
    pub names: &'static [&'static str],
    pub why: &'static str,
    pub instance: bool,
}

const STATE: &str = "state the pin's object keeps in an attribute and the native object keeps in \
                     the crate, where nothing reads the attribute";

const POLICY: &str = "a step of the pin's turn policy; the native policy runs its own step \
                      (its apply refuses a replaced one too, later, when the turn applies it)";

const VALIDATOR: &str = "a validator or hook of the pin's model; the native model validates in \
                         the crate and never calls a method of this name";

macro_rules! steps {
    ($($module:literal $class:literal [$($name:literal),* $(,)?] $why:expr, $instance:literal;)*) => {
        /// The table, in module order.
        pub(crate) const STEPS: &[Steps] = &[
            $(Steps {
                module: $module,
                class: $class,
                names: &[$($name),*],
                why: $why,
                instance: $instance,
            },)*
        ];
    };
}

steps! {
    "protocore.contracts.attempt_ledger" "AttemptLedger" ["_coerce_declarations", "model_post_init"]
        VALIDATOR, false;
    "protocore.contracts.config" "ConstantGroup" ["_validate_group"]
        "the native group checks its invariants in the crate", false;
    "protocore.contracts.config" "ConstantSpec" ["_validate_descriptor", "_within_bounds"] VALIDATOR, false;
    "protocore.contracts.config" "CrossGroupInvariant" ["_validate_invariant", "_validate_span"] VALIDATOR, false;
    "protocore.contracts.config" "GroupInvariant" ["_validate_invariant"] VALIDATOR, false;
    "protocore.contracts.evidence" "CandidateBundle" ["_require_deliverable_content"] VALIDATOR, false;
    "protocore.contracts.evidence" "CandidateReleasedProjection" ["_require_reader_delivery_decision"]
        VALIDATOR, false;
    "protocore.contracts.evidence" "CitationSpan" ["_validate_offsets"] VALIDATOR, false;
    "protocore.contracts.evidence" "EvidenceLedger" ["_require_unique_record_ids"] VALIDATOR, false;
    "protocore.contracts.evidence" "EvidenceProducerBinding" ["_require_identifier"] VALIDATOR, false;
    "protocore.contracts.evidence" "EvidenceRecord" ["_freeze_metadata", "_serialize_metadata"] VALIDATOR, false;
    "protocore.contracts.evidence" "InheritedEvidencePrefix"
        ["_require_identifier", "_require_unique_nonempty_record_ids"] VALIDATOR, false;
    "protocore.contracts.evidence" "RequirementsManifest" ["_freeze_requirements", "_serialize_requirements"]
        VALIDATOR, false;
    "protocore.contracts.evidence" "RunTreeOrigin" ["_validate_run_tree_binding"] VALIDATOR, false;
    "protocore.contracts.evidence" "VerificationLifecycle" ["_validate_semantic_invariants"] VALIDATOR, false;
    "protocore.contracts.memory" "MemoryWriteVerdict" ["_refusal_says_why"] VALIDATOR, false;
    "protocore.contracts.runtime_constants" "LoopConstants" ["_validate_relationships"] VALIDATOR, false;
    "protocore.contracts.types" "AgentEnvelope" ["_cap_payload"] VALIDATOR, false;
    "protocore.contracts.types" "Event" ["_reject_non_finite_payload"] VALIDATOR, false;
    "protocore.contracts.types" "ExecutionReport" ["_enforce_caps"] VALIDATOR, false;
    "protocore.contracts.types" "Message" [
        "_empty_reasoning_items_are_absent", "_freeze_content_blocks", "_omit_absent_reasoning_items",
        "_reject_non_finite_metadata", "_validate_blocks",
    ] VALIDATOR, false;
    "protocore.contracts.types" "SubagentTask" ["_cap_task"] VALIDATOR, false;
    "protocore.contracts.types" "TextBlock" ["_omit_default_visibility"] VALIDATOR, false;
    "protocore.contracts.types" "ToolCallRecord" ["_cap_arguments"] VALIDATOR, false;
    "protocore.contracts.types" "ToolResult"
        ["_cap_images", "_reject_non_finite_ui_payload", "_validate_evidence_records"] VALIDATOR, false;
    "protocore.contracts.types" "ToolResultBlock"
        ["_cap_images", "_omit_absent_images", "_reject_non_finite_metadata"] VALIDATOR, false;
    "protocore.contracts.types" "ToolResultImage" [
        "_compact_dump", "_data_as_base64", "_decode_base64_data", "_image_media_type", "_one_source",
        "_reject_non_finite_metadata",
    ] VALIDATOR, false;
    "protocore.contracts.types" "ToolUseBlock" ["_cap_arguments"] VALIDATOR, false;
    "protocore.contracts.workspace" "WorkspaceUnit" ["_decode_content", "_serialize_content"] VALIDATOR, false;
    "protocore.hooks.manager" "HookManager" ["_call", "_call_around"]
        "the native manager runs a hook itself and never calls this step", false;
    "protocore.hooks.manager" "HookManager" ["_by_point", "_seq"] STATE, false;
    "protocore.providers.chain" "ListProviderChain" ["_materialise", "_unusable", "_window"]
        "the native chain walks its rungs in the crate and never calls this step", true;
    "protocore.providers.chain" "ListProviderChain" [
        "_advance_lock", "_index", "_prompt_tokens", "_providers", "_resting", "_ruled_out", "_rungs",
        "_window_of",
    ] STATE, true;
    "protocore.providers.context_window" "ContextWindowResolver" ["_ask"]
        "the native resolver asks the provider in the crate and never calls this step", true;
    "protocore.providers.context_window" "ContextWindowResolver" [
        "_clock", "_locks", "_miss_ttl", "_probe", "_probed", "_refused", "_resolved", "_ttl",
    ] STATE, true;
    "protocore.runtime.context.manager" "ContextManager" ["_fold", "_run_pass", "_settle_pass"]
        "the native manager folds and runs its passes in the crate and never calls this step", true;
    "protocore.runtime.context.manager" "ContextManager" [
        "_called_tools", "_discovered_tools", "_discovery_clock", "_token_estimator", "_tool_groups",
    ] STATE, true;
    "protocore.runtime.history_persist" "OrderedHistoryPersister" ["_run"]
        "the native persister runs its queue in the crate and never calls this step", false;
    "protocore.runtime.tool_dispatch" "ToolDispatcher" [
        "_apply_consecutive_error_cap", "_check_tool_preconditions", "_emit_failure", "_fail",
        "_invoke_within_lifecycle", "_nearest_admitted_names", "_post_tool_use",
        "_record_precondition_satisfaction", "_record_tool_error", "_reset_consecutive_error_streak",
        "_resolve_consecutive_error_cap", "_resolve_preconditions_enabled",
        "_resolve_string_type_terminal_cap", "_resolve_transport_down_threshold",
        "_store_inline_images", "_track_string_type_streak", "_track_transport_down_streak",
    ] "the native dispatcher runs a call in the crate and never calls this step", true;
    "protocore.runtime.tool_registry" "ToolRegistry" ["_floored_visible_tools", "_rank"]
        "the native registry answers visibility and search in the crate and never calls this step", false;
    "protocore.runtime.tool_registry" "ToolRegistry" ["_groups", "_index_lock", "_lexicon_choice", "_lock", "_tools"]
        STATE, false;
    "protocore.runtime.turn_policies.empty_completion" "EmptyCompletionGuardPolicy" ["_empty"] POLICY, false;
    "protocore.runtime.turn_policies.empty_model_turn" "EmptyModelTurnPolicy"
        ["_length_cut", "_nothing_consumable", "_thinking_trap"] POLICY, false;
    "protocore.runtime.turn_policies.longfile" "LongFileConvergencePolicy" ["_converge"] POLICY, false;
    "protocore.runtime.turn_policies.output_cap" "OutputCapRecoveryPolicy" [
        "_cut_mid_call", "_cut_mid_prose", "_dispatch_the_siblings", "_exhausted", "_land_the_partials",
        "_salvageable",
    ] POLICY, false;
    "protocore.runtime.turn_policies.provider_failure" "ProviderFailurePolicy" [
        "_crash", "_recover", "_retry_in_place", "_shrink_the_request", "_stored_failure_is_the_outcome",
        "_terminal",
    ] POLICY, false;
    "protocore.runtime.turn_policies.run_ceilings" "RunCeilingsPolicy"
        ["_at_the_turn_cap", "_before_the_message", "_spent_turn_budget", "_wind_down"] POLICY, false;
    "protocore.runtime.turn_policies.truncated_tool_call" "TruncatedToolCallRecoveryPolicy"
        ["_dispatch_the_rest", "_teach_one"] POLICY, false;
    "protocore.tools.ask_user" "AskUserInput" ["_validate_input"] VALIDATOR, false;
    "protocore.tools.ask_user" "AskUserQuestion" ["_validate_question"] VALIDATOR, false;
    "protocore.tools.memory" "RecallInput" ["_coalesce_kind"] VALIDATOR, false;
    "protocore.tools.memory" "RememberInput" ["_coalesce_kind"] VALIDATOR, false;
    "protocore.tools.tool_search" "ToolSearchInput" ["_something_asked", "_split_names"] VALIDATOR, false;
}

fn refusal(steps: &Steps, owner: &str, name: &str) -> PyErr {
    note_unbuilt_hit();
    UnbuiltError::new_err(format!(
        "{}.{}.{name} is not built yet: {} defines it, but {}, so the redefinition would change \
         nothing the pin's class would change",
        steps.module, steps.class, owner, steps.why
    ))
}

/// The first class of `sub`'s MRO above `native` whose own dictionary
/// defines a step of `steps`.
fn refuse_subclass(
    sub: &Bound<'_, PyType>,
    native: &Bound<'_, PyType>,
    steps: &'static Steps,
) -> PyResult<()> {
    for klass in sub.mro().iter() {
        if klass.is(native) {
            break;
        }
        let own = klass.getattr("__dict__")?;
        for name in steps.names {
            if own.contains(*name)? {
                return Err(refusal(
                    steps,
                    &klass.getattr("__qualname__")?.extract::<String>()?,
                    name,
                ));
            }
        }
    }
    Ok(())
}

fn install_one(py: Python<'_>, class: &Bound<'_, PyType>, steps: &'static Steps) -> PyResult<()> {
    let builtins = py.import("builtins")?;
    let classmethod = builtins.getattr("classmethod")?;
    // What a subclass's creation called on this class before: the class's
    // own hook (a model's), else whatever its bases answer.
    let own = class.getattr("__dict__")?;
    let previous = own.get_item("__init_subclass__").ok().map(Bound::unbind);
    let native = class.clone().unbind();
    let hook = pyo3::types::PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<'_, PyTuple>, kwargs: Option<&Bound<'_, PyDict>>| -> PyResult<()> {
            let py = args.py();
            let sub = args.get_item(0)?.cast_into::<PyType>()?;
            let native = native.bind(py);
            match &previous {
                Some(previous) => {
                    previous
                        .bind(py)
                        .call_method1("__get__", (py.None(), &sub))?
                        .call((), kwargs)?;
                }
                None => {
                    py.import("builtins")?
                        .getattr("super")?
                        .call1((native, &sub))?
                        .getattr("__init_subclass__")?
                        .call((), kwargs)?;
                }
            }
            refuse_subclass(&sub, native, steps)
        },
    )?;
    class.setattr("__init_subclass__", classmethod.call1((hook,))?)?;
    // A class with an assignment of its own (`ContextManager`) refuses the
    // steps there ([`refuse_assignment`]): its slot cannot be wrapped from
    // Python on every interpreter (3.12 refuses to apply the native slot
    // through a wrapper of another type).
    if steps.instance && !own.contains("__setattr__")? {
        let setattr = class.getattr("__setattr__")?.unbind();
        let guard = pyo3::types::PyCFunction::new_closure(
            py,
            None,
            None,
            move |args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>| -> PyResult<()> {
                let py = args.py();
                let name = args.get_item(1)?;
                if let Ok(text) = name.extract::<&str>()
                    && steps.names.contains(&text)
                {
                    let owner = format!("{} object", args.get_item(0)?.get_type().qualname()?);
                    return Err(refusal(steps, &owner, text));
                }
                setattr.bind(py).call1(args)?;
                Ok(())
            },
        )?;
        let method = bound_setattr(py, guard.into_any())?;
        class.setattr("__setattr__", method)?;
    }
    Ok(())
}

/// The refusal of an assignment of `name` to an object of the class
/// `module.class`, for a class whose own `__setattr__` asks it (one of
/// [`STEPS`] with `instance`); `Ok` for any other name.
pub(crate) fn refuse_assignment(
    obj: &Bound<'_, PyAny>,
    module: &str,
    class: &str,
    name: &str,
) -> PyResult<()> {
    for steps in STEPS {
        if steps.instance
            && steps.class == class
            && steps.module == module
            && steps.names.contains(&name)
        {
            let owner = format!("{} object", obj.get_type().qualname()?);
            return Err(refusal(steps, &owner, name));
        }
    }
    Ok(())
}

/// `guard` as a function that binds to an instance (a builtin closure does
/// not), so it can stand as a class's `__setattr__`.
fn bound_setattr<'py>(py: Python<'py>, guard: Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let ns = PyDict::new(py);
    ns.set_item("guard", guard)?;
    py.run(
        c"def __setattr__(self, name, value):\n    guard(self, name, value)\n",
        Some(&ns),
        None,
    )?;
    ns.get_item("__setattr__")?
        .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("__setattr__ was not defined"))
}

/// Put the refusals on every class of [`STEPS`]; run once every class is
/// registered.
pub(crate) fn install(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    for steps in STEPS {
        let class = namespace::module(m, steps.module)?
            .getattr(steps.class)?
            .cast_into::<PyType>()?;
        install_one(py, &class, steps)?;
    }
    Ok(())
}

/// `unbuilt_steps()`: one dict per row of the table, `{"class":
/// "<module>.<class>", "names": [...], "instance": bool, "why": str}`.
#[pyfunction]
fn unbuilt_steps(py: Python<'_>) -> PyResult<Bound<'_, pyo3::types::PyList>> {
    let out = pyo3::types::PyList::empty(py);
    for steps in STEPS {
        let entry = PyDict::new(py);
        entry.set_item("class", format!("{}.{}", steps.module, steps.class))?;
        entry.set_item("names", steps.names.to_vec())?;
        entry.set_item("instance", steps.instance)?;
        entry.set_item("why", steps.why)?;
        out.append(entry)?;
    }
    Ok(out)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(unbuilt_steps, m)?)?;
    Ok(())
}
