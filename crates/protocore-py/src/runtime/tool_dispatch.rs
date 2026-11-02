// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::time::Instant;

use indexmap::IndexMap;
use pyo3::exceptions::{PyException, PyTimeoutError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PySet, PyTuple, PyType};
use serde_json::Value;

use protocore::constants::MAX_DATA_NESTING_DEPTH;
use protocore::contracts::tool_registry::TOOL_VISIBILITY_POLICY_METADATA_KEY;
use protocore::contracts::types::{
    TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY, TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY,
};
use protocore::runtime::events::types::EventType;
use protocore::runtime::tool_dispatch::{
    self as dispatch, CONSECUTIVE_ERROR_STATE_KEY, CapConfig, ConsecutiveErrorState,
    DEFAULT_CONSECUTIVE_ERROR_CAP, DEFAULT_SANDBOX_DOWN_THRESHOLD,
    DEFAULT_STRING_TYPE_TERMINAL_CAP, DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY,
    DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY, DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY,
    DISPATCH_STRUCTURED_ERROR_METADATA_KEY, DispatchErrorKind, HELPER_RUN_CANCEL_EVENT_KEY,
    HELPER_RUN_WORK_LEDGER_KEY, HELPER_SUBAGENT_TREE_BUDGET_KEY, HELPER_SUBAGENT_TREE_PERMIT_KEY,
    RUN_SCOPED_HELPER_KEYS, SANDBOX_DOWN_INJECTION_PENDING_KEY, SANDBOX_DOWN_STREAK_STATE_KEY,
    STRING_TYPE_STREAK_STATE_KEY, STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY,
    STRUCTURED_ERROR_REASON_KEY, SandboxDownState, StreakSnapshot, StringTypeState,
    TOOL_CALL_SOFT_CAP_COUNTS_KEY, TOOL_CALL_SOFT_CAP_LOCK_KEY, TOOL_CALL_SOFT_CAP_METADATA_KEY,
    TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY, TOOL_CALL_SOFT_CAP_WARNINGS_KEY,
    TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY, TOOL_CALL_SOFT_CAPS_HELPER_KEY,
    TOOL_CANCEL_DRAIN_FALLBACK_SECONDS, TOOL_SHARED_STATE_LOCK_HELPER_KEY,
};

use crate::compat::{facade_member, json_to_py, py_to_value, register_submodule};
use crate::coroutine::{
    self, NativeAsyncGenerator, NativeCoroutine, Settled, Shared, await_py, emit, shared,
};
use crate::runtime::events::envelope::turn_event_to_py;
use crate::runtime::tool_preconditions::arguments_from_py;

const FACADE: &str = "protocore.runtime.tool_dispatch";
const HELPERS_METADATA_KEY: &str = "protocore.helpers";

/// The facade's interned error-kind member, so a caller compares by identity.
fn intern_error_kind(py: Python<'_>, kind: DispatchErrorKind) -> PyResult<Py<PyAny>> {
    facade_member(py, FACADE, "DispatchErrorKind", kind.as_str())
}

fn error_kind_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Option<DispatchErrorKind>> {
    if obj.is_none() {
        return Ok(None);
    }
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    Ok(DispatchErrorKind::parse(&text))
}

/// The field table a frozen dataclass carries.
///
/// The reference declares both of these envelopes as frozen dataclasses, and a
/// caller rebuilds one with a field replaced rather than by naming every field
/// again. That only works on something the dataclass machinery recognises, so
/// the table it reads is published here — built once, when the class is
/// created.
pub(crate) fn dataclass_fields(py: Python<'_>, names: &[&str]) -> PyResult<Py<PyAny>> {
    let dataclasses = py.import("dataclasses")?;
    let kind = dataclasses.getattr("_FIELD")?;
    let table = PyDict::new(py);
    for name in names {
        let field = dataclasses.call_method0("field")?;
        field.setattr("name", name)?;
        field.setattr("type", py.None())?;
        field.setattr("_field_type", &kind)?;
        table.set_item(name, field)?;
    }
    Ok(table.into_any().unbind())
}

/// A frozen dataclass refuses an assignment with this class.
fn frozen_dataclass_error(py: Python<'_>) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1(("cannot assign to field",))?))
    };
    built()
        .unwrap_or_else(|_| pyo3::exceptions::PyAttributeError::new_err("cannot assign to field"))
}

/// The outcome of one dispatch, whatever happened.
///
/// The caller reads it to append a tool result to history and to decide whether
/// the run has to pause. Every failure mode arrives here rather than as a raised
/// exception — the one exception being a run-level cancel, which is not a
/// failure of the call.
#[pyclass(
    frozen,
    subclass,
    name = "DispatchOutcome",
    module = "protocore.runtime.tool_dispatch"
)]
pub(crate) struct PyDispatchOutcome {
    tool_call: Py<PyAny>,
    success: bool,
    content: String,
    is_error: bool,
    error_kind: Option<DispatchErrorKind>,
    approval_required: bool,
    approval_token: Option<String>,
    ask_user_required: bool,
    ask_user_payload: Option<Py<PyAny>>,
    duration_ms: i64,
    metadata: Option<Py<PyAny>>,
    evidence_records: Py<PyAny>,
    evidence_producer: Option<Py<PyAny>>,
}

#[pymethods]
impl PyDispatchOutcome {
    #[classattr]
    fn __dataclass_fields__(py: Python<'_>) -> PyResult<Py<PyAny>> {
        dataclass_fields(
            py,
            &[
                "tool_call",
                "success",
                "content",
                "is_error",
                "error_kind",
                "approval_required",
                "approval_token",
                "ask_user_required",
                "ask_user_payload",
                "duration_ms",
                "metadata",
                "evidence_records",
                "evidence_producer",
            ],
        )
    }

    #[new]
    #[pyo3(signature = (tool_call, success, content, is_error, error_kind=None, approval_required=false, approval_token=None, ask_user_required=false, ask_user_payload=None, duration_ms=0, metadata=None, evidence_records=None, evidence_producer=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        tool_call: Bound<'_, PyAny>,
        success: bool,
        content: String,
        is_error: bool,
        error_kind: Option<Bound<'_, PyAny>>,
        approval_required: bool,
        approval_token: Option<String>,
        ask_user_required: bool,
        ask_user_payload: Option<Bound<'_, PyAny>>,
        duration_ms: i64,
        metadata: Option<Bound<'_, PyAny>>,
        evidence_records: Option<Bound<'_, PyAny>>,
        evidence_producer: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let error_kind = match error_kind {
            Some(kind) => error_kind_from_py(&kind)?,
            None => None,
        };
        let records: Vec<Py<PyAny>> = match evidence_records {
            Some(value) if !value.is_none() => {
                let mut out = Vec::new();
                for record in value.try_iter()? {
                    out.push(record?.unbind());
                }
                out
            }
            _ => Vec::new(),
        };
        Ok(Self {
            tool_call: tool_call.unbind(),
            success,
            content,
            is_error,
            error_kind,
            approval_required,
            approval_token,
            ask_user_required,
            ask_user_payload: ask_user_payload
                .filter(|value| !value.is_none())
                .map(Bound::unbind),
            duration_ms,
            metadata: metadata.filter(|value| !value.is_none()).map(Bound::unbind),
            evidence_records: PyTuple::new(py, records)?.into_any().unbind(),
            evidence_producer: evidence_producer
                .filter(|value| !value.is_none())
                .map(Bound::unbind),
        })
    }

    #[getter]
    fn tool_call(&self, py: Python<'_>) -> Py<PyAny> {
        self.tool_call.clone_ref(py)
    }
    #[getter]
    fn success(&self) -> bool {
        self.success
    }
    #[getter]
    fn content(&self) -> String {
        self.content.clone()
    }
    #[getter]
    fn is_error(&self) -> bool {
        self.is_error
    }
    #[getter]
    fn error_kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.error_kind {
            Some(kind) => intern_error_kind(py, kind),
            None => Ok(py.None()),
        }
    }
    #[getter]
    fn approval_required(&self) -> bool {
        self.approval_required
    }
    #[getter]
    fn approval_token(&self, py: Python<'_>) -> Py<PyAny> {
        optional_str(py, self.approval_token.as_deref())
    }
    #[getter]
    fn ask_user_required(&self) -> bool {
        self.ask_user_required
    }
    #[getter]
    fn ask_user_payload(&self, py: Python<'_>) -> Py<PyAny> {
        match &self.ask_user_payload {
            Some(payload) => payload.clone_ref(py),
            None => py.None(),
        }
    }
    #[getter]
    fn duration_ms(&self) -> i64 {
        self.duration_ms
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> Py<PyAny> {
        match &self.metadata {
            Some(metadata) => metadata.clone_ref(py),
            None => py.None(),
        }
    }
    #[getter]
    fn evidence_records(&self, py: Python<'_>) -> Py<PyAny> {
        self.evidence_records.clone_ref(py)
    }
    #[getter]
    fn evidence_producer(&self, py: Python<'_>) -> Py<PyAny> {
        match &self.evidence_producer {
            Some(producer) => producer.clone_ref(py),
            None => py.None(),
        }
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_dataclass_error(py))
    }

    fn __eq__(&self, py: Python<'_>, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(other) = other.cast::<Self>() else {
            return Ok(false);
        };
        let other = other.get();
        if (
            self.success,
            self.is_error,
            self.approval_required,
            self.ask_user_required,
        ) != (
            other.success,
            other.is_error,
            other.approval_required,
            other.ask_user_required,
        ) || self.content != other.content
            || self.error_kind != other.error_kind
            || self.approval_token != other.approval_token
            || self.duration_ms != other.duration_ms
        {
            return Ok(false);
        }
        let same = |left: &Option<Py<PyAny>>, right: &Option<Py<PyAny>>| -> PyResult<bool> {
            match (left, right) {
                (None, None) => Ok(true),
                (Some(left), Some(right)) => left.bind(py).eq(right.bind(py)),
                _ => Ok(false),
            }
        };
        Ok(self.tool_call.bind(py).eq(other.tool_call.bind(py))?
            && same(&self.ask_user_payload, &other.ask_user_payload)?
            && same(&self.metadata, &other.metadata)?
            && same(&self.evidence_producer, &other.evidence_producer)?
            && self
                .evidence_records
                .bind(py)
                .eq(other.evidence_records.bind(py))?)
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        let kind = match self.error_kind {
            Some(kind) => kind.as_str(),
            None => "None",
        };
        let name = self
            .tool_call
            .bind(py)
            .getattr("name")
            .and_then(|value| value.extract::<String>())
            .unwrap_or_default();
        format!(
            "DispatchOutcome(tool_call={name:?}, success={}, error_kind={kind})",
            if self.success { "True" } else { "False" }
        )
    }
}

fn optional_str(py: Python<'_>, value: Option<&str>) -> Py<PyAny> {
    match value {
        Some(text) => text.into_pyobject(py).expect("a str").into_any().unbind(),
        None => py.None(),
    }
}

/// Raise the cancel signal a run-level cancel produces.
///
/// It subclasses the cancellation the event loop already uses, so every handler
/// that unwinds on one treats it identically while the distinct class keeps the
/// origin readable.
fn dispatch_cancelled(py: Python<'_>, run_id: &str) -> PyErr {
    let message = format!(
        "tool dispatch cancelled for run {}",
        dispatch::quoted(run_id)
    );
    let built = || -> PyResult<PyErr> {
        let cls = py.import(FACADE)?.getattr("ToolDispatchCancelled")?;
        Ok(PyErr::from_value(cls.call1((message.as_str(),))?))
    };
    built().unwrap_or_else(|_| pyo3::exceptions::PyRuntimeError::new_err(message))
}

/// Advance the streaks on a context's bag and hand back what the model is told.
///
/// Without a bag there is nowhere to keep a streak, so the error is surfaced as
/// it stands.
fn apply_cap(
    py: Python<'_>,
    ctx: &Py<PyAny>,
    tool_name: &str,
    kind: DispatchErrorKind,
    message: &str,
    emit_diagnostics: bool,
) -> (DispatchErrorKind, String) {
    let Some(helpers) = helpers_of(py, ctx) else {
        return (kind, message.to_string());
    };
    let snapshot = read_streaks(&helpers);
    let update = dispatch::apply_consecutive_error_cap(
        &snapshot,
        tool_name,
        kind,
        message,
        &cap_config(py, ctx),
    );
    let _ = write_streaks(py, &helpers, &update);
    if update.capped && emit_diagnostics {
        let run_id = ctx
            .bind(py)
            .getattr("run_id")
            .and_then(|value| value.extract::<String>())
            .unwrap_or_default();
        warn(
            py,
            &format!(
                "DIAG tool_dispatch.error_cap run={run_id} tool={tool_name} count={}",
                update.capped_count
            ),
        );
    }
    (update.kind, update.message)
}

/// Drop every streak this module keeps on a context's bag.
fn reset_streaks(py: Python<'_>, ctx: &Py<PyAny>) {
    let Some(helpers) = helpers_of(py, ctx) else {
        return;
    };
    for key in [
        CONSECUTIVE_ERROR_STATE_KEY,
        SANDBOX_DOWN_STREAK_STATE_KEY,
        SANDBOX_DOWN_INJECTION_PENDING_KEY,
        STRING_TYPE_STREAK_STATE_KEY,
    ] {
        let _ = helpers.del_item(key);
    }
}

/// The run a tool error is counted against.
///
/// A subagent's own id is internal and has no row to update, so the error is
/// attributed to the root run whose id the bag carries.
fn error_attribution_run_id(py: Python<'_>, ctx: &Py<PyAny>) -> String {
    if let Some(helpers) = helpers_of(py, ctx) {
        if let Ok(Some(root)) = helpers.get_item("root_run_id") {
            if let Ok(root) = root.extract::<String>() {
                if !root.is_empty() {
                    return root;
                }
            }
        }
    }
    ctx.bind(py)
        .getattr("run_id")
        .and_then(|value| value.extract::<String>())
        .unwrap_or_default()
}

/// The denial for the first precondition a call has not satisfied.
fn check_preconditions_for(
    py: Python<'_>,
    ctx: &Py<PyAny>,
    tool: &Py<PyAny>,
    arguments: &Py<PyAny>,
) -> Option<String> {
    if !preconditions_enabled(py, ctx) {
        return None;
    }
    let definition = tool.bind(py).getattr("definition").ok()?;
    let declared = definition.getattr("preconditions").ok()?;
    if declared.is_none() {
        return None;
    }
    let mut patterns: Vec<String> = Vec::new();
    for pattern in declared.try_iter().ok()? {
        if let Ok(pattern) = pattern.and_then(|p| p.extract::<String>()) {
            patterns.push(pattern);
        }
    }
    if patterns.is_empty() {
        return None;
    }
    let satisfied = satisfied_set(py, ctx);
    let arguments = arguments_from_py(Some(arguments.bind(py))).ok()?;
    protocore::runtime::tool_preconditions::check_preconditions(&patterns, &arguments, &satisfied)
}

/// The run's satisfied-precondition set as the bag holds it.
fn satisfied_set(py: Python<'_>, ctx: &Py<PyAny>) -> std::collections::HashSet<String> {
    let Some(helpers) = helpers_of(py, ctx) else {
        return Default::default();
    };
    match helpers.get_item(protocore::runtime::tool_preconditions::SATISFIED_PRECONDITIONS_KEY) {
        Ok(Some(raw)) => crate::runtime::tool_preconditions::stored_satisfied_from_py(&raw),
        _ => Default::default(),
    }
}

/// Persist that a call satisfied whatever it satisfies.
fn record_satisfaction_for(
    py: Python<'_>,
    ctx: &Py<PyAny>,
    tool: &Py<PyAny>,
    tool_name: &str,
    arguments: &Py<PyAny>,
) {
    if !preconditions_enabled(py, ctx) {
        return;
    }
    let Some(helpers) = helpers_of(py, ctx) else {
        return;
    };
    let path_fields: Option<Vec<String>> = tool
        .bind(py)
        .getattr("definition")
        .ok()
        .and_then(|definition| definition.getattr("path_fields").ok())
        .filter(|fields| !fields.is_none())
        .and_then(|fields| {
            let mut out = Vec::new();
            for field in fields.try_iter().ok()? {
                if let Ok(field) = field.and_then(|f| f.extract::<String>()) {
                    out.push(field);
                }
            }
            Some(out)
        });
    let Ok(arguments) = arguments_from_py(Some(arguments.bind(py))) else {
        return;
    };
    let mut satisfied = satisfied_set(py, ctx);
    protocore::runtime::tool_preconditions::record_satisfaction(
        tool_name,
        &arguments,
        &mut satisfied,
        path_fields.as_deref(),
    );
    let stored = protocore::runtime::tool_preconditions::sorted_satisfied(&satisfied);
    let _ = PyList::new(py, stored).and_then(|list| {
        helpers.set_item(
            protocore::runtime::tool_preconditions::SATISFIED_PRECONDITIONS_KEY,
            list,
        )
    });
}

/// The per-run helper bag, when the context carries one.
fn helpers_of<'py>(py: Python<'py>, ctx: &Py<PyAny>) -> Option<Bound<'py, PyDict>> {
    let metadata = ctx.bind(py).getattr("metadata").ok()?;
    let metadata = metadata.cast::<PyDict>().ok()?;
    let raw = metadata.get_item(HELPERS_METADATA_KEY).ok()??;
    raw.cast::<PyDict>().ok().cloned()
}

/// Read one integer from the run's constants snapshot, with a floor.
fn resolve_cap(
    py: Python<'_>,
    ctx: &Py<PyAny>,
    attribute: &str,
    default: i64,
    minimum: i64,
) -> i64 {
    let Some(helpers) = helpers_of(py, ctx) else {
        return default;
    };
    let Ok(Some(rc)) = helpers.get_item("rc") else {
        return default;
    };
    if rc.is_none() {
        return default;
    }
    let Ok(raw) = rc.getattr(attribute) else {
        return default;
    };
    let Some(value) = as_int(&raw) else {
        return default;
    };
    if value >= minimum { value } else { default }
}

/// Read a whole number the way the reference language's `int` reads one: a
/// float truncates and a numeric string parses, and anything else is refused.
fn as_int(raw: &Bound<'_, PyAny>) -> Option<i64> {
    if let Ok(value) = raw.extract::<i64>() {
        return Some(value);
    }
    if let Ok(value) = raw.extract::<f64>() {
        return Some(value as i64);
    }
    raw.extract::<String>()
        .ok()
        .and_then(|text| text.trim().parse::<i64>().ok())
}

/// Whether the run's constants snapshot leaves preconditions enforced.
fn preconditions_enabled(py: Python<'_>, ctx: &Py<PyAny>) -> bool {
    let Some(helpers) = helpers_of(py, ctx) else {
        return true;
    };
    let Ok(Some(rc)) = helpers.get_item("rc") else {
        return true;
    };
    if rc.is_none() {
        return true;
    }
    match rc.getattr("tool_preconditions_enabled") {
        Ok(value) => value.is_truthy().unwrap_or(true),
        Err(_) => true,
    }
}

/// The caps in force for this run.
fn cap_config(py: Python<'_>, ctx: &Py<PyAny>) -> CapConfig {
    CapConfig {
        consecutive_error_cap: resolve_cap(
            py,
            ctx,
            "tool_dispatch_consecutive_error_cap",
            DEFAULT_CONSECUTIVE_ERROR_CAP,
            2,
        ),
        sandbox_down_threshold: resolve_cap(
            py,
            ctx,
            "sandbox_down_system_message_threshold",
            DEFAULT_SANDBOX_DOWN_THRESHOLD,
            1,
        ),
        string_type_terminal_cap: resolve_cap(
            py,
            ctx,
            "tool_dispatch_string_type_terminal_cap",
            DEFAULT_STRING_TYPE_TERMINAL_CAP,
            2,
        ),
    }
}

fn cell_str(cell: &Bound<'_, PyDict>, key: &str) -> Option<String> {
    cell.get_item(key).ok()??.extract::<String>().ok()
}

fn cell_count(cell: &Bound<'_, PyDict>) -> i64 {
    match cell.get_item("count") {
        Ok(Some(raw)) => match raw.extract::<i64>() {
            Ok(count) if count >= 0 => count,
            _ => 0,
        },
        _ => 0,
    }
}

/// The three streak cells as the bag holds them.
fn read_streaks(helpers: &Bound<'_, PyDict>) -> StreakSnapshot {
    let cell = |key: &str| -> Option<Bound<'_, PyDict>> {
        helpers.get_item(key).ok()??.cast::<PyDict>().ok().cloned()
    };
    StreakSnapshot {
        consecutive: cell(CONSECUTIVE_ERROR_STATE_KEY).map(|c| ConsecutiveErrorState {
            tool_name: cell_str(&c, "tool_name"),
            signature: cell_str(&c, "signature"),
            count: cell_count(&c),
        }),
        sandbox_down: cell(SANDBOX_DOWN_STREAK_STATE_KEY).map(|c| SandboxDownState {
            signature: cell_str(&c, "signature").unwrap_or_default(),
            count: cell_count(&c),
        }),
        string_type: cell(STRING_TYPE_STREAK_STATE_KEY).map(|c| StringTypeState {
            tool_name: cell_str(&c, "tool_name"),
            count: cell_count(&c),
        }),
    }
}

/// Write the three streak cells back, clearing the ones this error broke.
fn write_streaks(
    py: Python<'_>,
    helpers: &Bound<'_, PyDict>,
    update: &dispatch::CapUpdate,
) -> PyResult<()> {
    let consecutive = PyDict::new(py);
    consecutive.set_item("tool_name", update.consecutive.tool_name.clone())?;
    consecutive.set_item("signature", update.consecutive.signature.clone())?;
    consecutive.set_item("count", update.consecutive.count)?;
    helpers.set_item(CONSECUTIVE_ERROR_STATE_KEY, consecutive)?;

    match &update.sandbox_down {
        Some(state) => {
            let cell = PyDict::new(py);
            cell.set_item("signature", state.signature.clone())?;
            cell.set_item("count", state.count)?;
            helpers.set_item(SANDBOX_DOWN_STREAK_STATE_KEY, cell)?;
        }
        None => {
            let _ = helpers.del_item(SANDBOX_DOWN_STREAK_STATE_KEY);
        }
    }
    if update.arm_sandbox_injection {
        helpers.set_item(SANDBOX_DOWN_INJECTION_PENDING_KEY, true)?;
    }

    match &update.string_type {
        Some(state) => {
            let cell = PyDict::new(py);
            cell.set_item("tool_name", state.tool_name.clone())?;
            cell.set_item("count", state.count)?;
            helpers.set_item(STRING_TYPE_STREAK_STATE_KEY, cell)?;
        }
        None => {
            let _ = helpers.del_item(STRING_TYPE_STREAK_STATE_KEY);
        }
    }
    Ok(())
}

/// Whether the value is a live cancel event rather than something that merely
/// looks like one. Anything else leaves the plain await path in place.
fn cancel_event_of(py: Python<'_>, ctx: &Py<PyAny>) -> Option<Py<PyAny>> {
    let helpers = helpers_of(py, ctx)?;
    let candidate = helpers.get_item(HELPER_RUN_CANCEL_EVENT_KEY).ok()??;
    let event_class = py.import("asyncio").ok()?.getattr("Event").ok()?;
    if candidate.is_instance(&event_class).ok()? {
        return Some(candidate.unbind());
    }
    None
}

/// The bounded drain a cancelled in-flight tool task gets.
fn cancel_drain_seconds(py: Python<'_>, ctx: &Py<PyAny>) -> f64 {
    let Some(helpers) = helpers_of(py, ctx) else {
        return TOOL_CANCEL_DRAIN_FALLBACK_SECONDS;
    };
    let Ok(Some(rc)) = helpers.get_item("rc") else {
        return TOOL_CANCEL_DRAIN_FALLBACK_SECONDS;
    };
    let Ok(raw) = rc.getattr("tool_cancel_drain_seconds") else {
        return TOOL_CANCEL_DRAIN_FALLBACK_SECONDS;
    };
    if raw.is_instance_of::<pyo3::types::PyBool>() {
        return TOOL_CANCEL_DRAIN_FALLBACK_SECONDS;
    }
    match raw.extract::<f64>() {
        Ok(drain) if drain > 0.0 => drain,
        _ => TOOL_CANCEL_DRAIN_FALLBACK_SECONDS,
    }
}

/// Whether a Python value nests containers deeper than `max_depth`.
///
/// Walked on an explicit stack, so measuring a pathological structure is not
/// itself what exhausts the stack. Only the containers a JSON encoder descends
/// into are counted.
fn py_nesting_exceeds(obj: &Bound<'_, PyAny>, max_depth: usize) -> PyResult<bool> {
    let mut stack: Vec<(Py<PyAny>, usize)> = vec![(obj.clone().unbind(), 0)];
    let py = obj.py();
    while let Some((item, depth)) = stack.pop() {
        let item = item.bind(py);
        let children: Vec<Bound<'_, PyAny>> = if let Ok(dict) = item.cast::<PyDict>() {
            dict.values().iter().collect()
        } else if let Ok(list) = item.cast::<PyList>() {
            list.iter().collect()
        } else if let Ok(tuple) = item.cast::<PyTuple>() {
            tuple.iter().collect()
        } else {
            continue;
        };
        if depth >= max_depth {
            return Ok(true);
        }
        for child in children {
            stack.push((child.unbind(), depth + 1));
        }
    }
    Ok(false)
}

/// A metadata mapping as a Python dict, or nothing.
fn metadata_to_py(py: Python<'_>, metadata: &IndexMap<String, Value>) -> PyResult<Py<PyAny>> {
    json_to_py(py, &Value::Object(metadata.clone().into_iter().collect()))
}

/// Build the per-turn envelope for one dispatch event.
fn turn_event(
    py: Python<'_>,
    kind: EventType,
    run_id: &str,
    payload: IndexMap<String, Value>,
) -> PyResult<Py<PyAny>> {
    turn_event_to_py(
        py,
        protocore::runtime::events::envelope::TurnEvent {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            run_id: run_id.to_string(),
            payload: payload.into_iter().collect(),
            schema_version: 1,
            server_ts_ms: protocore::runtime::events::envelope::utcnow_ms(),
        },
    )
}

/// Log a warning through the facade's logger, so a host sees it where it
/// expects to.
fn warn(py: Python<'_>, message: &str) {
    let _ = (|| -> PyResult<()> {
        py.import(FACADE)?
            .getattr("_logger")?
            .call_method1("warning", ("%s", message))?;
        Ok(())
    })();
}

/// Everything one dispatch needs, kept together so the steps read in order.
struct DispatchRun {
    shared: Shared,
    registry: Py<PyAny>,
    gate: Py<PyAny>,
    hooks: Option<Py<PyAny>>,
    counter: Option<Py<PyAny>>,
    tool_call: Py<PyAny>,
    ctx: Py<PyAny>,
    visibility_policy: Py<PyAny>,
    timeout_seconds: i64,
    subagent_whitelist: Option<Py<PyAny>>,
    preapproved_tool_call_id: Option<String>,
    admit_evidence: Option<Py<PyAny>>,
}

impl DispatchRun {
    fn attr(&self, py: Python<'_>, object: &Py<PyAny>, name: &str) -> String {
        object
            .bind(py)
            .getattr(name)
            .and_then(|value| value.extract::<String>())
            .unwrap_or_default()
    }

    fn run_id(&self, py: Python<'_>) -> String {
        self.attr(py, &self.ctx, "run_id")
    }

    fn call_id(&self, py: Python<'_>) -> String {
        self.attr(py, &self.tool_call, "id")
    }

    fn tool_name(&self, py: Python<'_>) -> String {
        self.attr(py, &self.tool_call, "name")
    }

    fn arguments(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.tool_call.bind(py).getattr("arguments")?.unbind())
    }

    /// Advance the streaks and hand back what the model is told.
    ///
    /// Without a bag there is nowhere to keep a streak, so the error is
    /// surfaced as it stands.
    fn apply_cap(
        &self,
        py: Python<'_>,
        tool_name: &str,
        kind: DispatchErrorKind,
        message: &str,
    ) -> (DispatchErrorKind, String) {
        apply_cap(py, &self.ctx, tool_name, kind, message, true)
    }

    /// A successful call ends every streak this module keeps.
    fn reset_streaks(&self, py: Python<'_>) {
        reset_streaks(py, &self.ctx);
    }

    /// The run a tool error is counted against.
    fn error_attribution_run_id(&self, py: Python<'_>) -> String {
        error_attribution_run_id(py, &self.ctx)
    }

    /// Count one tool error, best effort: telemetry must never fail a call.
    ///
    /// Best effort covers an ordinary failure of the host's counter. A
    /// cancellation is not one of those and travels, or a run cancelled while
    /// the counter was in flight would carry on emitting events.
    async fn record_tool_error(&self) -> PyResult<()> {
        let Some(counter) = self.counter.as_ref() else {
            return Ok(());
        };
        let started = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let target = self.error_attribution_run_id(py);
            Ok(counter
                .bind(py)
                .call_method1("increment_tool_errors_count", (target, 1))?
                .unbind())
        });
        let outcome = match started {
            Ok(awaitable) => await_py(&self.shared, awaitable).await,
            Err(err) => Err(err),
        };
        if let Err(err) = outcome {
            return Python::attach(|py| {
                if !err.is_instance_of::<PyException>(py) {
                    return Err(err);
                }
                let target = self.error_attribution_run_id(py);
                warn(
                    py,
                    &format!(
                        "tool_error_counter increment failed run_id={target}: {}",
                        err.value(py)
                    ),
                );
                Ok(())
            });
        }
        Ok(())
    }

    async fn emit(&self, item: Py<PyAny>) -> PyResult<()> {
        emit(&self.shared, item).await
    }

    /// The terminal error envelope, after counting the error.
    async fn emit_failure(&self, kind: DispatchErrorKind, message: &str) -> PyResult<()> {
        self.record_tool_error().await?;
        let event = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let mut error = IndexMap::new();
            error.insert("kind".to_string(), Value::from(kind.as_str()));
            error.insert("message".to_string(), Value::from(message));
            let mut payload = IndexMap::new();
            payload.insert("tool_call_id".to_string(), Value::from(self.call_id(py)));
            payload.insert("success".to_string(), Value::Bool(false));
            payload.insert(
                "error".to_string(),
                Value::Object(error.into_iter().collect()),
            );
            payload.insert(
                "content_blocks".to_string(),
                serde_json::json!([{"type": "text", "text": message}]),
            );
            turn_event(py, EventType::ToolResult, &self.run_id(py), payload)
        })?;
        self.emit(event).await?;
        Ok(())
    }

    /// Emit a failing outcome, with the replay metadata a caller reads back.
    #[allow(clippy::too_many_arguments)]
    async fn emit_failure_outcome(
        &self,
        surfaced_kind: DispatchErrorKind,
        surfaced_message: &str,
        original_kind: DispatchErrorKind,
        original_message: &str,
        extra: Option<IndexMap<String, Value>>,
        duration_ms: i64,
    ) -> PyResult<()> {
        self.emit_failure_outcome_with(
            surfaced_kind,
            surfaced_message,
            original_kind,
            original_message,
            extra,
            None,
            duration_ms,
        )
        .await
    }

    /// The same, with one entry that travels as the object it already is.
    #[allow(clippy::too_many_arguments)]
    async fn emit_failure_outcome_with(
        &self,
        surfaced_kind: DispatchErrorKind,
        surfaced_message: &str,
        original_kind: DispatchErrorKind,
        original_message: &str,
        extra: Option<IndexMap<String, Value>>,
        live: Option<(&str, Py<PyAny>)>,
        duration_ms: i64,
    ) -> PyResult<()> {
        self.emit_failure(surfaced_kind, surfaced_message).await?;
        let outcome = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let metadata =
                dispatch::dispatch_replay_metadata(original_kind, original_message, extra);
            let rendered = metadata_to_py(py, &metadata)?;
            if let Some((key, value)) = live.as_ref() {
                rendered
                    .bind(py)
                    .cast::<PyDict>()?
                    .set_item(*key, value.bind(py))?;
            }
            Py::new(
                py,
                PyDispatchOutcome {
                    tool_call: self.tool_call.clone_ref(py),
                    success: false,
                    content: surfaced_message.to_string(),
                    is_error: true,
                    error_kind: Some(surfaced_kind),
                    approval_required: false,
                    approval_token: None,
                    ask_user_required: false,
                    ask_user_payload: None,
                    duration_ms,
                    metadata: Some(rendered),
                    evidence_records: PyTuple::empty(py).into_any().unbind(),
                    evidence_producer: None,
                },
            )
            .map(|outcome| outcome.into_any())
        })?;
        self.emit(outcome).await?;
        Ok(())
    }
}

/// How the tool's invocation ended, once the raised error has been named.
enum InvokeFailure {
    Timeout,
    PolicyDenied(String),
    AskUser(Py<PyAny>),
    Execution(String, Option<Py<PyAny>>),
    Propagate(PyErr),
}

/// Name a raised error the way the dispatcher classifies one.
///
/// A cancellation is not an ordinary failure and travels on: it is the one
/// thing that leaves this function as an exception rather than as a result.
fn classify_invoke_error(py: Python<'_>, err: PyErr, tool_name: &str) -> InvokeFailure {
    let value = err.value(py).clone();
    if err.is_instance_of::<PyTimeoutError>(py) {
        return InvokeFailure::Timeout;
    }
    let denied = py
        .import("protocore.contracts.tools")
        .and_then(|m| m.getattr("ToolPolicyDenied"));
    if let Ok(cls) = denied {
        if value.is_instance(&cls).unwrap_or(false) {
            let reason = value.str().map(|s| s.to_string()).unwrap_or_default();
            let reason = if reason.is_empty() {
                "tool policy denied".to_string()
            } else {
                reason
            };
            return InvokeFailure::PolicyDenied(reason);
        }
    }
    let pause = py
        .import("protocore.tools.ask_user")
        .and_then(|m| m.getattr("AskUserPauseRequested"));
    if let Ok(cls) = pause {
        if value.is_instance(&cls).unwrap_or(false) {
            match value
                .getattr("payload")
                .and_then(|payload| crate::compat::dumped_document(&payload))
            {
                Ok(dumped) => return InvokeFailure::AskUser(dumped.unbind()),
                Err(err) => return InvokeFailure::Propagate(err),
            }
        }
    }
    if err.is_instance_of::<PyException>(py) {
        let text = value.str().map(|s| s.to_string()).unwrap_or_default();
        let message = format!(
            "tool {} execution failed: {text}",
            dispatch::quoted(tool_name)
        );
        // The signal a tool attached travels as it stands: a host reads it back
        // off the outcome, and reading it as data first would drop whatever in
        // it is not data.
        let structured = value
            .getattr("structured_error")
            .ok()
            .filter(|value| value.cast::<PyDict>().is_ok())
            .map(Bound::unbind);
        return InvokeFailure::Execution(message, structured);
    }
    InvokeFailure::Propagate(err)
}

/// Whether an error is the event loop's own cancellation.
fn is_cancellation(py: Python<'_>, err: &PyErr) -> bool {
    py.import("asyncio")
        .and_then(|asyncio| asyncio.getattr("CancelledError"))
        .map(|cls| err.value(py).is_instance(&cls).unwrap_or(false))
        .unwrap_or(false)
}

impl DispatchRun {
    /// Await the tool inside the flat budget.
    async fn invoke_plain(
        &self,
        tool: &Py<PyAny>,
        final_args: &Py<PyAny>,
        timeout: f64,
    ) -> PyResult<Py<PyAny>> {
        let awaitable = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let coro = tool
                .bind(py)
                .call_method1("invoke", (self.ctx.bind(py), final_args.bind(py)))?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("timeout", timeout)?;
            Ok(py
                .import("asyncio")?
                .call_method("wait_for", (coro,), Some(&kwargs))?
                .unbind())
        })?;
        await_py(&self.shared, awaitable).await
    }

    /// Cancel and settle both children so neither is left running.
    async fn settle(&self, tasks: &[&Py<PyAny>]) {
        for task in tasks {
            let _ = Python::attach(|py| -> PyResult<()> {
                let task = task.bind(py);
                if !task.call_method0("done")?.is_truthy()? {
                    task.call_method0("cancel")?;
                }
                Ok(())
            });
        }
        for task in tasks {
            let awaitable = Python::attach(|py| task.clone_ref(py));
            let _ = await_py(&self.shared, awaitable).await;
        }
    }

    /// Await the tool while racing the run's cancel event.
    ///
    /// On the happy path this is the plain await. When the cancel wins, the
    /// in-flight task is cancelled and given a bounded drain so a tool that
    /// owns a child run can unwind, and the run finalises promptly instead of
    /// after the whole tool. Both branches tear the loser down explicitly:
    /// waiting on a set of tasks does not cancel the one that did not finish.
    async fn invoke_raced(
        &self,
        tool: &Py<PyAny>,
        final_args: &Py<PyAny>,
        timeout: f64,
        cancel_event: &Py<PyAny>,
    ) -> PyResult<Py<PyAny>> {
        // Already cancelled before the first await: never build the coroutine.
        // A coroutine body runs everything up to its first await as soon as it
        // is stepped, so creating the task at all would let a tool start after
        // the run was cancelled.
        let already = Python::attach(|py| -> PyResult<bool> {
            cancel_event.bind(py).call_method0("is_set")?.is_truthy()
        })?;
        if already {
            return Err(Python::attach(|py| {
                warn(
                    py,
                    &format!(
                        "DIAG tool_dispatch.cancelled_before_invoke tool={} run={} — cancel already set; not starting the tool",
                        self.tool_name(py),
                        self.run_id(py)
                    ),
                );
                dispatch_cancelled(py, &self.run_id(py))
            }));
        }

        let (tool_task, cancel_task, waiting) =
            Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>, Py<PyAny>)> {
                let asyncio = py.import("asyncio")?;
                let coro = tool
                    .bind(py)
                    .call_method1("invoke", (self.ctx.bind(py), final_args.bind(py)))?;
                let kwargs = PyDict::new(py);
                kwargs.set_item("timeout", timeout)?;
                let bounded = asyncio.call_method("wait_for", (coro,), Some(&kwargs))?;
                let tool_task = asyncio.call_method1("ensure_future", (bounded,))?;
                let waiter = cancel_event.bind(py).call_method0("wait")?;
                let cancel_task = asyncio.call_method1("ensure_future", (waiter,))?;
                let both = PySet::empty(py)?;
                both.add(&tool_task)?;
                both.add(&cancel_task)?;
                let options = PyDict::new(py);
                options.set_item("return_when", asyncio.getattr("FIRST_COMPLETED")?)?;
                let waiting = asyncio.call_method("wait", (both,), Some(&options))?;
                Ok((tool_task.unbind(), cancel_task.unbind(), waiting.unbind()))
            })?;

        let settled = await_py(&self.shared, waiting).await;
        let done = match settled {
            Ok(pair) => Python::attach(|py| -> PyResult<Py<PyAny>> {
                Ok(pair.bind(py).get_item(0)?.unbind())
            })?,
            Err(err) => {
                let cancelled = Python::attach(|py| is_cancellation(py, &err));
                if cancelled {
                    self.settle(&[&tool_task, &cancel_task]).await;
                }
                return Err(err);
            }
        };

        let cancel_won = Python::attach(|py| -> PyResult<bool> {
            let is_set = cancel_event.bind(py).call_method0("is_set")?.is_truthy()?;
            let finished = done.bind(py).contains(tool_task.bind(py))?;
            Ok(is_set && !finished)
        })?;
        if cancel_won {
            let drain = Python::attach(|py| -> PyResult<Py<PyAny>> {
                tool_task.bind(py).call_method0("cancel")?;
                let seconds = cancel_drain_seconds(py, &self.ctx);
                let kwargs = PyDict::new(py);
                kwargs.set_item("timeout", seconds)?;
                Ok(py
                    .import("asyncio")?
                    .call_method("wait_for", (tool_task.bind(py),), Some(&kwargs))?
                    .unbind())
            })?;
            let _ = await_py(&self.shared, drain).await;
            return Err(Python::attach(|py| {
                warn(
                    py,
                    &format!(
                        "DIAG tool_dispatch.cancelled_in_flight tool={} run={} — run cancel raced the in-flight tool task; raising cancelled",
                        self.tool_name(py),
                        self.run_id(py)
                    ),
                );
                dispatch_cancelled(py, &self.run_id(py))
            }));
        }

        let watcher_pending = Python::attach(|py| -> PyResult<bool> {
            let done = cancel_task.bind(py).call_method0("done")?.is_truthy()?;
            if !done {
                cancel_task.bind(py).call_method0("cancel")?;
            }
            Ok(!done)
        })?;
        if watcher_pending {
            let awaitable = Python::attach(|py| cancel_task.clone_ref(py));
            let _ = await_py(&self.shared, awaitable).await;
        }
        await_py(&self.shared, tool_task).await
    }
}

impl DispatchRun {
    /// Drive one dispatch from registry lookup to terminal outcome.
    async fn run(mut self) -> PyResult<()> {
        // Freeze the call id and the live visibility policy on the context a
        // tool will see, without disturbing anything the caller already put
        // there.
        self.ctx = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let ctx = self.ctx.bind(py);
            let metadata = ctx.getattr("metadata")?.cast::<PyDict>()?.copy()?;
            if metadata.get_item("tool_call_id")?.is_none() {
                metadata.set_item("tool_call_id", self.call_id(py))?;
            }
            if metadata
                .get_item(TOOL_VISIBILITY_POLICY_METADATA_KEY)?
                .is_none()
            {
                metadata.set_item(
                    TOOL_VISIBILITY_POLICY_METADATA_KEY,
                    self.visibility_policy.bind(py),
                )?;
            }
            let update = PyDict::new(py);
            update.set_item("metadata", metadata)?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("update", update)?;
            Ok(ctx.call_method("model_copy", (), Some(&kwargs))?.unbind())
        })?;

        let tool_name = Python::attach(|py| self.tool_name(py));

        // Registry lookup.
        let tool = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let found = self
                .registry
                .bind(py)
                .call_method1("get", (tool_name.as_str(),))?;
            Ok(if found.is_none() {
                None
            } else {
                Some(found.unbind())
            })
        })?;
        let Some(tool) = tool else {
            let message = Python::attach(|py| {
                if dispatch::is_contract_hallucination(&tool_name) {
                    let finalize_terminal = helpers_of(py, &self.ctx)
                        .and_then(|helpers| helpers.get_item("rc").ok().flatten())
                        .and_then(|rc| rc.getattr("agent_finalize_tool_as_terminal").ok())
                        .and_then(|value| value.is_truthy().ok())
                        .unwrap_or(false);
                    dispatch::contract_hallucination_hint(&tool_name, finalize_terminal)
                } else {
                    format!("unknown tool: {}", dispatch::quoted(&tool_name))
                }
            });
            let (kind, surfaced) = Python::attach(|py| {
                self.apply_cap(py, &tool_name, DispatchErrorKind::UnknownTool, &message)
            });
            return self
                .emit_failure_outcome(
                    kind,
                    &surfaced,
                    DispatchErrorKind::UnknownTool,
                    &message,
                    None,
                    0,
                )
                .await;
        };

        // The producer binding is execution metadata: it comes off the tool the
        // registry resolved, is frozen into the context, and is never read back
        // out of anything the model can see.
        self.ctx = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let update = PyDict::new(py);
            update.set_item(
                "evidence_producer_binding",
                tool.bind(py).getattr("evidence_producer")?,
            )?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("update", update)?;
            Ok(self
                .ctx
                .bind(py)
                .call_method("model_copy", (), Some(&kwargs))?
                .unbind())
        })?;

        let arguments = Python::attach(|py| self.arguments(py))?;

        // The depth check comes first: serialising a pathological structure
        // signals exhaustion with an error the encoder's own handler does not
        // catch, which would take the run down from inside the dispatcher.
        // Refusing it as invalid input keeps the failure where the model can
        // see it and re-issue something flatter.
        let too_deep =
            Python::attach(|py| py_nesting_exceeds(arguments.bind(py), MAX_DATA_NESTING_DEPTH))?;
        if too_deep {
            let message = dispatch::nesting_refusal();
            let (kind, surfaced) = Python::attach(|py| {
                self.apply_cap(py, &tool_name, DispatchErrorKind::Validation, &message)
            });
            return self
                .emit_failure_outcome(
                    kind,
                    &surfaced,
                    DispatchErrorKind::Validation,
                    &message,
                    None,
                    0,
                )
                .await;
        }

        // A serialiser signals exhaustion with an error the reference's own
        // handler does not catch, and that error is meant to leave the
        // dispatcher rather than be reported to the model as bad input.
        let unserialisable = Python::attach(|py| -> PyResult<Option<String>> {
            let json = py.import("json")?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("ensure_ascii", false)?;
            match json.call_method("dumps", (arguments.bind(py),), Some(&kwargs)) {
                Ok(_) => Ok(None),
                Err(err)
                    if err.is_instance_of::<pyo3::exceptions::PyTypeError>(py)
                        || err.is_instance_of::<pyo3::exceptions::PyValueError>(py) =>
                {
                    Ok(Some(err.value(py).str()?.to_string()))
                }
                Err(err) => Err(err),
            }
        })?;
        if let Some(detail) = unserialisable {
            let message = format!("tool arguments not JSON-serialisable: {detail}");
            let (kind, surfaced) = Python::attach(|py| {
                self.apply_cap(py, &tool_name, DispatchErrorKind::Validation, &message)
            });
            return self
                .emit_failure_outcome(
                    kind,
                    &surfaced,
                    DispatchErrorKind::Validation,
                    &message,
                    None,
                    0,
                )
                .await;
        }
        let arguments_json = Python::attach(|py| py_to_value(arguments.bind(py)))?;

        // The permission gate. An approved resume still runs every stage; the
        // one narrowing is that a repeated approval request for the exact call
        // already approved outside core is treated as satisfied.
        let checking = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let kwargs = PyDict::new(py);
            kwargs.set_item("tool", tool.bind(py))?;
            kwargs.set_item("arguments", arguments.bind(py))?;
            kwargs.set_item("ctx", self.ctx.bind(py))?;
            kwargs.set_item("visibility_policy", self.visibility_policy.bind(py))?;
            match self.subagent_whitelist.as_ref() {
                Some(whitelist) => kwargs.set_item("subagent_whitelist", whitelist.bind(py))?,
                None => kwargs.set_item("subagent_whitelist", py.None())?,
            }
            match self.hooks.as_ref() {
                Some(hooks) => kwargs.set_item("hook_manager", hooks.bind(py))?,
                None => kwargs.set_item("hook_manager", py.None())?,
            }
            let preapproved = self.preapproved_tool_call_id.as_deref() == Some(&self.call_id(py));
            kwargs.set_item("skip_pre_tool_approval", preapproved)?;
            Ok(self
                .gate
                .bind(py)
                .call_method("check", (), Some(&kwargs))?
                .unbind())
        })?;
        let decision = await_py(&self.shared, checking).await?;
        let decision = Python::attach(|py| {
            crate::runtime::tool_permission::decision_from_py(decision.bind(py))
        })?;

        // The pre-hook envelope is emitted only when the hook stage actually
        // ran: an earlier stage's verdict must not advertise a hook fire.
        if self.hooks.is_some()
            && decision.stage == protocore::runtime::tool_permission::PermissionStage::Hook
        {
            let event = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let mut payload = IndexMap::new();
                payload.insert("hook_event".to_string(), Value::from("pre_tool_use"));
                payload.insert(
                    "outcome".to_string(),
                    Value::from(decision.outcome.as_str()),
                );
                payload.insert("stage".to_string(), Value::from(decision.stage.as_str()));
                payload.insert("tool_call_id".to_string(), Value::from(self.call_id(py)));
                turn_event(py, EventType::HookFired, &self.run_id(py), payload)
            })?;
            self.emit(event).await?;
        }

        if decision.requires_approval() {
            let event = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let mut payload = IndexMap::new();
                payload.insert("tool_call_id".to_string(), Value::from(self.call_id(py)));
                payload.insert("tool_name".to_string(), Value::from(tool_name.as_str()));
                payload.insert("tool_input".to_string(), arguments_json.clone());
                payload.insert("requires_approval".to_string(), Value::Bool(true));
                payload.insert(
                    "approval_token".to_string(),
                    match &decision.approval_token {
                        Some(token) => Value::from(token.as_str()),
                        None => Value::Null,
                    },
                );
                payload.insert("reason".to_string(), Value::from(decision.reason.as_str()));
                turn_event(py, EventType::ToolCallPending, &self.run_id(py), payload)
            })?;
            self.emit(event).await?;
            // No result yet: the call is paused and the pending state owns its
            // lifetime until the user resumes.
            let outcome = Python::attach(|py| -> PyResult<Py<PyAny>> {
                Ok(Py::new(
                    py,
                    PyDispatchOutcome {
                        tool_call: self.tool_call.clone_ref(py),
                        success: false,
                        content: String::new(),
                        is_error: false,
                        error_kind: None,
                        approval_required: true,
                        approval_token: decision.approval_token.clone(),
                        ask_user_required: false,
                        ask_user_payload: None,
                        duration_ms: 0,
                        metadata: None,
                        evidence_records: PyTuple::empty(py).into_any().unbind(),
                        evidence_producer: None,
                    },
                )?
                .into_any())
            })?;
            self.emit(outcome).await?;
            return Ok(());
        }

        if decision.denied() {
            let reason = if decision.reason.is_empty() {
                "blocked by policy".to_string()
            } else {
                decision.reason.clone()
            };
            let (kind, surfaced) = Python::attach(|py| {
                self.apply_cap(py, &tool_name, DispatchErrorKind::Permission, &reason)
            });
            let mut extra = IndexMap::new();
            extra.insert("stage".to_string(), Value::from(decision.stage.as_str()));
            return self
                .emit_failure_outcome(
                    kind,
                    &surfaced,
                    DispatchErrorKind::Permission,
                    &reason,
                    Some(extra),
                    0,
                )
                .await;
        }

        let final_args = Python::attach(|py| -> PyResult<Py<PyAny>> {
            match &decision.modified_input {
                Some(modified) => {
                    json_to_py(py, &Value::Object(modified.clone().into_iter().collect()))
                }
                None => Ok(arguments.clone_ref(py)),
            }
        })?;

        // A declared precondition that the run has not satisfied refuses the
        // call before the tool is invoked at all.
        let precondition_denial =
            Python::attach(|py| self.check_preconditions(py, &tool, &final_args));
        if let Some(reason) = precondition_denial {
            let message = format!("[PRECONDITION NOT MET: {reason}]");
            let (kind, surfaced) = Python::attach(|py| {
                self.apply_cap(py, &tool_name, DispatchErrorKind::Permission, &message)
            });
            let mut extra = IndexMap::new();
            extra.insert("precondition_denial".to_string(), Value::from(reason));
            return self
                .emit_failure_outcome(
                    kind,
                    &surfaced,
                    DispatchErrorKind::Permission,
                    &message,
                    Some(extra),
                    0,
                )
                .await;
        }

        self.execute(tool, final_args, tool_name).await
    }
}

impl DispatchRun {
    /// The denial for the first precondition this call has not satisfied.
    fn check_preconditions(
        &self,
        py: Python<'_>,
        tool: &Py<PyAny>,
        final_args: &Py<PyAny>,
    ) -> Option<String> {
        check_preconditions_for(py, &self.ctx, tool, final_args)
    }

    /// Persist that this call satisfied whatever it satisfies.
    fn record_satisfaction(&self, py: Python<'_>, tool: &Py<PyAny>, final_args: &Py<PyAny>) {
        record_satisfaction_for(py, &self.ctx, tool, &self.tool_name(py), final_args);
    }

    /// Invoke the tool, then turn whatever came back into events and an outcome.
    async fn execute(
        self,
        tool: Py<PyAny>,
        final_args: Py<PyAny>,
        tool_name: String,
    ) -> PyResult<()> {
        let effective_timeout = Python::attach(|py| {
            let bound = tool.bind(py);
            let defers = bound
                .getattr("should_defer")
                .ok()
                .map(|value| {
                    value.is_instance_of::<pyo3::types::PyBool>()
                        && value.is_truthy().unwrap_or(false)
                })
                .unwrap_or(false);
            let declared = bound
                .getattr("default_timeout_ms")
                .ok()
                .and_then(|value| py_to_value(&value).ok())
                .as_ref()
                .and_then(dispatch::coerce_non_negative_int);
            dispatch::resolve_tool_timeout_seconds(defers, declared, self.timeout_seconds)
        });
        let started = Instant::now();
        let cancel_event = Python::attach(|py| cancel_event_of(py, &self.ctx));

        // The stages above ran awaits, so a cancel may have landed since the
        // last check. Test it here, as close to the invoke point as possible,
        // so a cancelled run never starts a new tool.
        if let Some(event) = cancel_event.as_ref() {
            let already = Python::attach(|py| -> PyResult<bool> {
                event.bind(py).call_method0("is_set")?.is_truthy()
            })?;
            if already {
                return Err(Python::attach(|py| {
                    warn(
                        py,
                        &format!(
                            "DIAG tool_dispatch.cancelled_pre_dispatch tool={tool_name} run={} — cancel set before invoke; not starting the tool",
                            self.run_id(py)
                        ),
                    );
                    dispatch_cancelled(py, &self.run_id(py))
                }));
            }
        }

        let invoked = match cancel_event.as_ref() {
            None => {
                self.invoke_plain(&tool, &final_args, effective_timeout)
                    .await
            }
            Some(event) => {
                self.invoke_raced(&tool, &final_args, effective_timeout, event)
                    .await
            }
        };
        let elapsed_ms = || started.elapsed().as_millis() as i64;

        let tool_result = match invoked {
            Ok(result) => result,
            Err(err) => {
                let duration_ms = elapsed_ms();
                let failure = Python::attach(|py| classify_invoke_error(py, err, &tool_name));
                return match failure {
                    InvokeFailure::Propagate(err) => Err(err),
                    InvokeFailure::Timeout => {
                        let label = if effective_timeout.fract() == 0.0 {
                            format!("{}", effective_timeout as i64)
                        } else {
                            format!("{effective_timeout}")
                        };
                        let message = format!(
                            "tool {} timed out after {label}s",
                            dispatch::quoted(&tool_name)
                        );
                        let (kind, surfaced) = Python::attach(|py| {
                            self.apply_cap(py, &tool_name, DispatchErrorKind::Timeout, &message)
                        });
                        self.emit_failure_outcome(
                            kind,
                            &surfaced,
                            DispatchErrorKind::Timeout,
                            &message,
                            None,
                            duration_ms,
                        )
                        .await
                    }
                    InvokeFailure::PolicyDenied(reason) => {
                        let (kind, surfaced) = Python::attach(|py| {
                            self.apply_cap(py, &tool_name, DispatchErrorKind::Permission, &reason)
                        });
                        self.emit_failure_outcome(
                            kind,
                            &surfaced,
                            DispatchErrorKind::Permission,
                            &reason,
                            None,
                            duration_ms,
                        )
                        .await
                    }
                    InvokeFailure::AskUser(payload) => {
                        self.emit_ask_user_pause(payload, duration_ms).await
                    }
                    InvokeFailure::Execution(message, structured) => {
                        Python::attach(|py| {
                            warn(
                                py,
                                &format!(
                                    "tool dispatch raised for tool={tool_name} call_id={}",
                                    self.call_id(py)
                                ),
                            )
                        });
                        let (kind, surfaced) = Python::attach(|py| {
                            self.apply_cap(py, &tool_name, DispatchErrorKind::Execution, &message)
                        });
                        // A tool may attach a machine-readable give-up signal
                        // to what it raised; forward it verbatim so the loop
                        // can act on it instead of reading an opaque failure.
                        self.emit_failure_outcome_with(
                            kind,
                            &surfaced,
                            DispatchErrorKind::Execution,
                            &message,
                            None,
                            structured.map(|value| (DISPATCH_STRUCTURED_ERROR_METADATA_KEY, value)),
                            duration_ms,
                        )
                        .await
                    }
                };
            }
        };

        let duration_ms = elapsed_ms();
        let shaped = Python::attach(|py| -> PyResult<bool> {
            let cls = py
                .import("protocore.contracts.types")?
                .getattr("ToolResult")?;
            tool_result.bind(py).is_instance(&cls)
        })?;
        if !shaped {
            let message = Python::attach(|py| {
                let type_name = tool_result
                    .bind(py)
                    .get_type()
                    .name()
                    .map(|name| name.to_string())
                    .unwrap_or_else(|_| "object".to_string());
                format!(
                    "tool {} returned non-ToolResult shape: {type_name}",
                    dispatch::quoted(&tool_name)
                )
            });
            let (kind, surfaced) = Python::attach(|py| {
                self.apply_cap(py, &tool_name, DispatchErrorKind::Execution, &message)
            });
            return self
                .emit_failure_outcome(
                    kind,
                    &surfaced,
                    DispatchErrorKind::Execution,
                    &message,
                    None,
                    duration_ms,
                )
                .await;
        }

        self.finish(tool, final_args, tool_name, tool_result, duration_ms)
            .await
    }

    /// The pause envelope a tool asks for when it needs the user.
    async fn emit_ask_user_pause(&self, payload: Py<PyAny>, duration_ms: i64) -> PyResult<()> {
        let event = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let mut envelope = IndexMap::new();
            envelope.insert("tool_call_id".to_string(), Value::from(self.call_id(py)));
            envelope.insert("tool_name".to_string(), Value::from(self.tool_name(py)));
            envelope.insert(
                "tool_input".to_string(),
                py_to_value(self.arguments(py)?.bind(py))?,
            );
            envelope.insert("requires_approval".to_string(), Value::Bool(false));
            envelope.insert("ask_user".to_string(), Value::Bool(true));
            envelope.insert("kind".to_string(), Value::from("ask_user"));
            envelope.insert(
                "ask_user_payload".to_string(),
                py_to_value(payload.bind(py))?,
            );
            turn_event(py, EventType::ToolCallPending, &self.run_id(py), envelope)
        })?;
        self.emit(event).await?;
        let outcome = Python::attach(|py| -> PyResult<Py<PyAny>> {
            Ok(Py::new(
                py,
                PyDispatchOutcome {
                    tool_call: self.tool_call.clone_ref(py),
                    success: false,
                    content: String::new(),
                    is_error: false,
                    error_kind: None,
                    approval_required: false,
                    approval_token: None,
                    ask_user_required: true,
                    ask_user_payload: Some(payload.clone_ref(py)),
                    duration_ms,
                    metadata: None,
                    evidence_records: PyTuple::empty(py).into_any().unbind(),
                    evidence_producer: None,
                },
            )?
            .into_any())
        })?;
        self.emit(outcome).await?;
        Ok(())
    }
}

impl DispatchRun {
    /// Turn a returned result into the terminal event and outcome.
    async fn finish(
        self,
        tool: Py<PyAny>,
        final_args: Py<PyAny>,
        tool_name: String,
        tool_result: Py<PyAny>,
        duration_ms: i64,
    ) -> PyResult<()> {
        let (mut success, original_content, result_metadata) =
            Python::attach(|py| -> PyResult<(bool, String, IndexMap<String, Value>)> {
                let result = tool_result.bind(py);
                let success = !result.getattr("is_error")?.is_truthy()?;
                let content: String = result.getattr("content")?.extract()?;
                let metadata = match py_to_value(&result.getattr("metadata")?)? {
                    Value::Object(map) => map.into_iter().collect(),
                    _ => IndexMap::new(),
                };
                Ok((success, content, metadata))
            })?;
        let mut content = original_content.clone();

        let (records, producer) = self.admit_evidence(&tool_result, &mut success, &mut content)?;

        let mut soft_error_kind: Option<DispatchErrorKind> = None;
        if !success {
            // A tool may stamp a soft error as not a genuine failure: an
            // ordinary non-zero exit is a fact about the command, not a
            // malfunction of the tool. Both flags default to counting, so every
            // path that never stamps them behaves as it always did.
            let (count_as_error, cap_eligible) = (
                dispatch::metadata_flag(
                    &result_metadata,
                    TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY,
                    true,
                ),
                dispatch::metadata_flag(
                    &result_metadata,
                    TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY,
                    true,
                ),
            );
            if count_as_error {
                self.record_tool_error().await?;
            }
            if cap_eligible {
                let (kind, surfaced) = Python::attach(|py| {
                    self.apply_cap(py, &tool_name, DispatchErrorKind::Execution, &content)
                });
                content = surfaced;
                soft_error_kind = Some(kind);
            } else {
                // Not cap-eligible: leave the streak alone. A benign non-zero
                // exit is not a "repeat the same failing call" signal, so it
                // must neither advance the streak nor reset it.
                soft_error_kind = Some(DispatchErrorKind::Execution);
            }
        } else {
            // A gathered call is replayed in transcript order, and its helper
            // writes wait for that replay so a completion-order success cannot
            // satisfy a dependency ahead of a later rejection. Serial dispatch
            // commits immediately.
            let deferred = Python::attach(|py| -> PyResult<bool> {
                self.ctx
                    .bind(py)
                    .getattr("evidence_admission_deferred")?
                    .is_truthy()
            })?;
            if !deferred {
                Python::attach(|py| {
                    self.reset_streaks(py);
                    self.record_satisfaction(py, &tool, &final_args);
                });
            }
        }

        let post_tool_output_modified = self
            .run_post_hook(&mut content, success, duration_ms)
            .await?;

        let outcome_metadata: Option<IndexMap<String, Value>> = if success {
            if result_metadata.is_empty() {
                None
            } else {
                Some(result_metadata.clone())
            }
        } else {
            let extra = if post_tool_output_modified {
                let mut extra = IndexMap::new();
                extra.insert(
                    DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY.to_string(),
                    Value::Bool(true),
                );
                Some(extra)
            } else {
                None
            };
            let mut merged = result_metadata.clone();
            merged.extend(dispatch::dispatch_replay_metadata(
                DispatchErrorKind::Execution,
                &original_content,
                extra,
            ));
            Some(merged)
        };

        let event = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let mut payload = IndexMap::new();
            payload.insert("tool_call_id".to_string(), Value::from(self.call_id(py)));
            payload.insert("success".to_string(), Value::Bool(success));
            payload.insert("duration_ms".to_string(), Value::from(duration_ms));
            payload.insert(
                "content_blocks".to_string(),
                serde_json::json!([{"type": "text", "text": content}]),
            );
            if let Some(metadata) = outcome_metadata.as_ref() {
                if !metadata.is_empty() {
                    payload.insert(
                        "metadata".to_string(),
                        Value::Object(metadata.clone().into_iter().collect()),
                    );
                }
            }
            turn_event(py, EventType::ToolResult, &self.run_id(py), payload)
        })?;
        self.emit(event).await?;

        let outcome = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let metadata = match outcome_metadata.as_ref() {
                Some(metadata) if !metadata.is_empty() => Some(metadata_to_py(py, metadata)?),
                _ => None,
            };
            Ok(Py::new(
                py,
                PyDispatchOutcome {
                    tool_call: self.tool_call.clone_ref(py),
                    success,
                    content: content.clone(),
                    is_error: !success,
                    error_kind: if success { None } else { soft_error_kind },
                    approval_required: false,
                    approval_token: None,
                    ask_user_required: false,
                    ask_user_payload: None,
                    duration_ms,
                    metadata,
                    evidence_records: records.clone_ref(py),
                    evidence_producer: producer.as_ref().map(|p| p.clone_ref(py)),
                },
            )?
            .into_any())
        })?;
        self.emit(outcome).await?;
        Ok(())
    }

    /// Stamp and admit the observations a successful tool produced.
    ///
    /// Evidence is a trusted side channel: it never reaches a model-visible
    /// block, and a record that cannot be attributed to a registered producer
    /// and a run-tree origin turns the whole call into an error rather than
    /// being quietly dropped.
    fn admit_evidence(
        &self,
        tool_result: &Py<PyAny>,
        success: &mut bool,
        content: &mut String,
    ) -> PyResult<(Py<PyAny>, Option<Py<PyAny>>)> {
        Python::attach(|py| -> PyResult<(Py<PyAny>, Option<Py<PyAny>>)> {
            let empty = PyTuple::empty(py).into_any().unbind();
            let raw = tool_result.bind(py).getattr("evidence_records")?;
            let mut records: Vec<Bound<'_, PyAny>> = Vec::new();
            for record in raw.try_iter()? {
                records.push(record?);
            }
            if !*success || records.is_empty() {
                return Ok((raw.unbind(), None));
            }
            let ctx = self.ctx.bind(py);
            let producer = ctx.getattr("evidence_producer_binding")?;
            if producer.is_none() {
                *success = false;
                *content =
                    "tool evidence rejected: registered tool has no evidence producer binding"
                        .to_string();
                return Ok((empty, None));
            }
            let origin = ctx.getattr("evidence_origin")?;
            if origin.is_none() {
                *success = false;
                *content =
                    "tool evidence rejected: dispatch context has no evidence origin".to_string();
                return Ok((empty, None));
            }
            let field = |name: &str| -> PyResult<Bound<'_, PyAny>> {
                match producer.getattr(name) {
                    Ok(value) => Ok(value),
                    Err(_) => producer.get_item(name),
                }
            };
            let mut stamped: Vec<Py<PyAny>> = Vec::with_capacity(records.len());
            for record in records {
                let update = PyDict::new(py);
                update.set_item("origin", &origin)?;
                update.set_item("producer_id", field("producer_id")?)?;
                update.set_item("producer_revision", field("producer_revision")?)?;
                let kwargs = PyDict::new(py);
                kwargs.set_item("update", update)?;
                stamped.push(
                    record
                        .call_method("model_copy", (), Some(&kwargs))?
                        .unbind(),
                );
            }
            let stamped = PyTuple::new(py, stamped)?.into_any().unbind();
            if ctx.getattr("evidence_admission_deferred")?.is_truthy()? {
                return Ok((stamped, Some(producer.unbind())));
            }
            let Some(admit) = self.admit_evidence.as_ref() else {
                *success = false;
                *content =
                    "tool evidence rejected: dispatcher has no private ledger admission channel"
                        .to_string();
                return Ok((empty, None));
            };
            match admit.bind(py).call1((stamped.bind(py), &producer)) {
                Ok(_) => Ok((stamped, Some(producer.unbind()))),
                Err(err) if err.is_instance_of::<pyo3::exceptions::PyValueError>(py) => {
                    let detail = err.value(py).str()?.to_string();
                    warn(
                        py,
                        &format!(
                            "tool evidence rejected run={} call_id={} error={}",
                            self.run_id(py),
                            self.call_id(py),
                            err.get_type(py).name()?
                        ),
                    );
                    *success = false;
                    *content = format!("tool evidence rejected: {detail}");
                    Ok((empty, None))
                }
                Err(err) => Err(err),
            }
        })
    }

    /// Fire the post-tool hook, which may rewrite what the model is shown.
    ///
    /// A hook that raises is isolated: it must not turn a call that ran into a
    /// call that failed.
    async fn run_post_hook(
        &self,
        content: &mut String,
        success: bool,
        duration_ms: i64,
    ) -> PyResult<bool> {
        let Some(hooks) = self.hooks.as_ref() else {
            return Ok(false);
        };
        let started = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let payload = PyDict::new(py);
            payload.set_item("run_id", self.run_id(py))?;
            payload.set_item("tenant_id", self.ctx.bind(py).getattr("tenant_id")?)?;
            payload.set_item("tool_call_id", self.call_id(py))?;
            payload.set_item("tool_name", self.tool_name(py))?;
            payload.set_item("tool_output", content.as_str())?;
            payload.set_item("success", success)?;
            payload.set_item("duration_ms", duration_ms)?;
            let event = facade_member(
                py,
                "protocore.contracts.types",
                "HookEvent",
                "post_tool_use",
            )?;
            let tenant_id = self.ctx.bind(py).getattr("tenant_id")?;
            Ok(hooks
                .bind(py)
                .call_method1("invoke", (event, payload, tenant_id))?
                .unbind())
        });
        let result = match started {
            Ok(awaitable) => await_py(&self.shared, awaitable).await,
            Err(err) => Err(err),
        };
        let result = match result {
            Ok(result) => result,
            Err(err) => {
                let ordinary = Python::attach(|py| err.is_instance_of::<PyException>(py));
                if !ordinary {
                    return Err(err);
                }
                Python::attach(|py| {
                    warn(
                        py,
                        &format!(
                            "PostToolUse hook raised for tool={}; isolating: {}",
                            self.tool_name(py),
                            err.value(py)
                        ),
                    );
                });
                return Ok(false);
            }
        };
        if Python::attach(|py| result.bind(py).is_none()) {
            return Ok(false);
        }
        let action = Python::attach(|py| -> PyResult<String> {
            Ok(result
                .bind(py)
                .getattr("action")?
                .extract::<String>()
                .unwrap_or_default())
        })?;
        let modifies = action == protocore::contracts::hooks::HOOK_ACTION_MODIFY;
        let event = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let mut payload = IndexMap::new();
            payload.insert("hook_event".to_string(), Value::from("post_tool_use"));
            payload.insert(
                "outcome".to_string(),
                Value::from(if modifies { "modify" } else { "success" }),
            );
            payload.insert("tool_call_id".to_string(), Value::from(self.call_id(py)));
            turn_event(py, EventType::HookFired, &self.run_id(py), payload)
        })?;
        self.emit(event).await?;
        if !modifies {
            return Ok(false);
        }
        let rewritten = Python::attach(|py| -> Option<String> {
            let modifications = result.bind(py).getattr("modifications").ok()?;
            let modified = modifications.get_item("tool_output").ok()?;
            if modified.is_instance_of::<pyo3::types::PyString>() {
                modified.extract::<String>().ok()
            } else {
                None
            }
        });
        match rewritten {
            Some(text) => {
                *content = text;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

/// The single core entry point for executing one tool call.
///
/// Stateless per call: everything one dispatch needs arrives as an argument, so
/// one dispatcher serves every run on a pod.
#[pyclass(
    frozen,
    subclass,
    name = "ToolDispatcher",
    module = "protocore.runtime.tool_dispatch"
)]
pub(crate) struct PyToolDispatcher {
    registry: Py<PyAny>,
    gate: Py<PyAny>,
    hooks: Option<Py<PyAny>>,
    counter: Option<Py<PyAny>>,
}

#[pymethods]
impl PyToolDispatcher {
    /// Build a dispatcher over a registry and a permission gate.
    ///
    /// Both are stated as optional so that a subclass may be built without
    /// them. The reference is a plain class: its construction takes no
    /// arguments and its initialiser is what asks for the two, so a subclass
    /// that writes its own initialiser and never calls up is constructed
    /// perfectly happily — and the reference's own recording double does
    /// exactly that, because a registry and a gate are precisely what such a
    /// double has no use for. A dispatcher that has neither refuses when it is
    /// asked to dispatch, which is the moment it would need them.
    #[new]
    #[pyo3(signature = (*, registry=None, permission_gate=None, hook_manager=None, tool_error_counter=None))]
    fn new(
        py: Python<'_>,
        registry: Option<Bound<'_, PyAny>>,
        permission_gate: Option<Bound<'_, PyAny>>,
        hook_manager: Option<Bound<'_, PyAny>>,
        tool_error_counter: Option<Bound<'_, PyAny>>,
    ) -> Self {
        Self {
            registry: registry.map(Bound::unbind).unwrap_or_else(|| py.None()),
            gate: permission_gate
                .map(Bound::unbind)
                .unwrap_or_else(|| py.None()),
            hooks: hook_manager
                .filter(|hooks| !hooks.is_none())
                .map(Bound::unbind),
            counter: tool_error_counter
                .filter(|counter| !counter.is_none())
                .map(Bound::unbind),
        }
    }

    /// The catalogue this dispatcher resolves a call's tool against.
    #[getter]
    #[pyo3(name = "_registry")]
    fn registry(&self, py: Python<'_>) -> Py<PyAny> {
        self.registry.clone_ref(py)
    }

    /// The permission gate every call is put through before it runs.
    #[getter]
    #[pyo3(name = "_gate")]
    fn gate(&self, py: Python<'_>) -> Py<PyAny> {
        self.gate.clone_ref(py)
    }

    /// The hook manager, when the installation wired one.
    #[getter]
    #[pyo3(name = "_hooks")]
    fn hooks(&self, py: Python<'_>) -> Py<PyAny> {
        match self.hooks.as_ref() {
            Some(hooks) => hooks.clone_ref(py),
            None => py.None(),
        }
    }

    /// The counter a tool error is recorded against, when there is one.
    #[getter]
    #[pyo3(name = "_tool_error_counter")]
    fn tool_error_counter(&self, py: Python<'_>) -> Py<PyAny> {
        match self.counter.as_ref() {
            Some(counter) => counter.clone_ref(py),
            None => py.None(),
        }
    }

    /// Count one tool error against the run, best effort.
    ///
    /// The error is attributed to the root run rather than to the per-subagent
    /// one: a subagent's identifier is internal and names no durable row, so
    /// counting against it would both lose the count and raise on a column
    /// that expects the root's identifier. Telemetry must never turn into a
    /// tool error of its own, so a counter that fails is logged and not
    /// raised; a cancellation is not an ordinary failure and travels.
    #[pyo3(name = "_record_tool_error")]
    fn record_tool_error_py(&self, py: Python<'_>, ctx: Py<PyAny>) -> PyResult<Py<PyAny>> {
        let Some(counter) = self.counter.as_ref().map(|counter| counter.clone_ref(py)) else {
            return Ok(Settled::value(py, py.None())?.into_any());
        };
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let started = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let target = error_attribution_run_id(py, &ctx);
                Ok(counter
                    .bind(py)
                    .call_method1("increment_tool_errors_count", (target, 1))?
                    .unbind())
            });
            let outcome = match started {
                Ok(awaitable) => await_py(&driven_shared, awaitable).await,
                Err(err) => Err(err),
            };
            if let Err(err) = outcome {
                Python::attach(|py| -> PyResult<()> {
                    if !err.is_instance_of::<PyException>(py) {
                        return Err(err);
                    }
                    let target = error_attribution_run_id(py, &ctx);
                    warn(
                        py,
                        &format!(
                            "tool_error_counter increment failed run_id={target}: {}",
                            err.value(py)
                        ),
                    );
                    Ok(())
                })?;
            }
            Python::attach(|py| Ok(py.None()))
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Emit the one terminal error envelope a failed call produces.
    ///
    /// The call's own start and stop were emitted upstream and are not
    /// synthesised here. The run's error count is raised before the envelope
    /// is yielded, so a classifier that reads the count while the stream is
    /// still open already sees this failure.
    #[pyo3(name = "_emit_failure")]
    #[pyo3(signature = (tool_call, ctx, kind, message))]
    fn emit_failure_py(
        slf: Bound<'_, Self>,
        tool_call: Py<PyAny>,
        ctx: Py<PyAny>,
        kind: Bound<'_, PyAny>,
        message: String,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let kind = error_kind_from_py(&kind)?.unwrap_or(DispatchErrorKind::Execution);
        let dispatcher: Py<Self> = slf.unbind();
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let recording = Python::attach(|py| {
                dispatcher
                    .bind(py)
                    .call_method1("_record_tool_error", (ctx.bind(py),))
                    .map(Bound::unbind)
            })?;
            await_py(&driven_shared, recording).await?;
            let event = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let mut error = IndexMap::new();
                error.insert("kind".to_string(), Value::from(kind.as_str()));
                error.insert("message".to_string(), Value::from(message.as_str()));
                let mut payload = IndexMap::new();
                payload.insert(
                    "tool_call_id".to_string(),
                    Value::from(
                        tool_call
                            .bind(py)
                            .getattr("id")
                            .and_then(|value| value.extract::<String>())
                            .unwrap_or_default(),
                    ),
                );
                payload.insert("success".to_string(), Value::Bool(false));
                payload.insert(
                    "error".to_string(),
                    Value::Object(error.into_iter().collect()),
                );
                payload.insert(
                    "content_blocks".to_string(),
                    serde_json::json!([{"type": "text", "text": message}]),
                );
                let run_id = ctx
                    .bind(py)
                    .getattr("run_id")
                    .and_then(|value| value.extract::<String>())
                    .unwrap_or_default();
                turn_event(py, EventType::ToolResult, &run_id, payload)
            })?;
            emit(&driven_shared, event).await?;
            Ok(())
        };
        Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
    }

    /// Advance the wrong-shape streak, and say when it has become terminal.
    ///
    /// A model can spend minutes retrying one call with the wrong argument
    /// shape; the coercing validators absorb the common spellings and this is
    /// the net under the rest. The streak is keyed on the tool, so moving to a
    /// different tool restarts it at one while still reporting the same
    /// failure, and any error of another kind breaks it. Nothing is returned
    /// while the streak is under the cap.
    #[classmethod]
    #[pyo3(name = "_track_string_type_streak")]
    #[pyo3(signature = (ctx, helpers, tool_name, kind, message, *, emit_diagnostics=true))]
    fn track_string_type_streak(
        cls: &Bound<'_, PyType>,
        ctx: Py<PyAny>,
        helpers: Bound<'_, PyAny>,
        tool_name: &str,
        kind: Bound<'_, PyAny>,
        message: &str,
        emit_diagnostics: bool,
    ) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let _ = kind;
        let Ok(helpers) = helpers.cast::<PyDict>() else {
            return Ok(py.None());
        };
        if !dispatch::is_string_type_error(message) {
            // An error of any other kind breaks the streak. A successful call
            // clears it too, but that is the reset path and not this one.
            let _ = helpers.del_item(STRING_TYPE_STREAK_STATE_KEY);
            return Ok(py.None());
        }
        let prior = read_streaks(helpers).string_type.unwrap_or_default();
        let count = if prior.tool_name.as_deref() == Some(tool_name) {
            prior.count + 1
        } else {
            1
        };
        let cell = PyDict::new(py);
        cell.set_item("tool_name", tool_name)?;
        cell.set_item("count", count)?;
        helpers.set_item(STRING_TYPE_STREAK_STATE_KEY, cell)?;
        let cap = cap_config(py, &ctx).string_type_terminal_cap;
        if count < cap {
            return Ok(py.None());
        }
        if emit_diagnostics {
            let run_id = ctx
                .bind(py)
                .getattr("run_id")
                .and_then(|value| value.extract::<String>())
                .unwrap_or_default();
            warn(
                py,
                &format!(
                    "DIAG tool_dispatch.string_type_terminal_cap \
run={run_id} tool={tool_name} count={count} cap={cap}"
                ),
            );
        }
        let wrapped = dispatch::string_type_terminal_message(tool_name, count, message);
        Ok(PyTuple::new(
            py,
            [
                intern_error_kind(py, DispatchErrorKind::ConsecutiveErrorCap)?,
                wrapped.into_pyobject(py)?.into_any().unbind(),
            ],
        )?
        .into_any()
        .unbind())
    }

    /// Whether the message carries an argument-shape validation error.
    ///
    /// Matched on the text rather than on the error kind, because validation
    /// and execution can both carry the same payload depending on which branch
    /// caught it.
    #[staticmethod]
    #[pyo3(signature = (kind, message))]
    fn _is_string_type_error(kind: Bound<'_, PyAny>, message: &str) -> bool {
        let _ = kind;
        dispatch::is_string_type_error(message)
    }

    /// Collapse everything that varies between two attempts at the same call.
    #[staticmethod]
    fn _normalize_error_text(message: &str) -> String {
        dispatch::normalize_error_text(message)
    }

    /// The signature one error contributes to a streak.
    #[staticmethod]
    #[pyo3(signature = (kind, message, tool_name=None))]
    fn _error_signature(
        kind: Bound<'_, PyAny>,
        message: &str,
        tool_name: Option<String>,
    ) -> PyResult<String> {
        let kind = error_kind_from_py(&kind)?.unwrap_or(DispatchErrorKind::Execution);
        Ok(dispatch::error_signature(
            kind,
            message,
            tool_name.as_deref(),
        ))
    }

    /// Pop the one-shot sandbox-down signal off a context's helper bag.
    #[staticmethod]
    fn _consume_sandbox_down_injection_signal(py: Python<'_>, ctx: Py<PyAny>) -> PyResult<bool> {
        let Some(helpers) = helpers_of(py, &ctx) else {
            return Ok(false);
        };
        py_consume_sandbox_down_injection_signal(Some(helpers.into_any()))
    }

    /// The per-run helper bag, when the context carries one.
    #[staticmethod]
    fn _helpers_bag(py: Python<'_>, ctx: Py<PyAny>) -> Py<PyAny> {
        match helpers_of(py, &ctx) {
            Some(helpers) => helpers.into_any().unbind(),
            None => py.None(),
        }
    }

    /// The cap in force for the generic streak.
    #[staticmethod]
    fn _resolve_consecutive_error_cap(py: Python<'_>, ctx: Py<PyAny>) -> i64 {
        cap_config(py, &ctx).consecutive_error_cap
    }

    /// The count at which a sandbox-down streak arms its one-shot nudge.
    #[staticmethod]
    fn _resolve_sandbox_down_threshold(py: Python<'_>, ctx: Py<PyAny>) -> i64 {
        cap_config(py, &ctx).sandbox_down_threshold
    }

    /// The cap in force for the argument-shape streak.
    #[staticmethod]
    fn _resolve_string_type_terminal_cap(py: Python<'_>, ctx: Py<PyAny>) -> i64 {
        cap_config(py, &ctx).string_type_terminal_cap
    }

    /// Whether this run enforces declared preconditions.
    #[staticmethod]
    fn _resolve_preconditions_enabled(py: Python<'_>, ctx: Py<PyAny>) -> bool {
        preconditions_enabled(py, &ctx)
    }

    /// The run a tool error is counted against.
    #[staticmethod]
    fn _resolve_error_attribution_run_id(py: Python<'_>, ctx: Py<PyAny>) -> String {
        error_attribution_run_id(py, &ctx)
    }

    /// Advance every streak this error touches; hand back what to surface.
    ///
    /// A caller replaying a gathered dispatch has already reported the failure
    /// once and asks for the streak without the diagnostic.
    #[staticmethod]
    #[pyo3(signature = (ctx, tool_name, kind, message, *, emit_diagnostics=true))]
    fn _apply_consecutive_error_cap(
        py: Python<'_>,
        ctx: Py<PyAny>,
        tool_name: &str,
        kind: Bound<'_, PyAny>,
        message: &str,
        emit_diagnostics: bool,
    ) -> PyResult<Py<PyAny>> {
        let kind = error_kind_from_py(&kind)?.unwrap_or(DispatchErrorKind::Execution);
        let (kind, surfaced) = apply_cap(py, &ctx, tool_name, kind, message, emit_diagnostics);
        Ok(PyTuple::new(
            py,
            [
                intern_error_kind(py, kind)?,
                surfaced.into_pyobject(py)?.into_any().unbind(),
            ],
        )?
        .into_any()
        .unbind())
    }

    /// Update only the sandbox-down streak, from an already-built signature.
    #[staticmethod]
    #[pyo3(signature = (ctx, helpers, signature, *, emit_diagnostics=true))]
    fn _track_sandbox_down_streak(
        py: Python<'_>,
        ctx: Py<PyAny>,
        helpers: Bound<'_, PyAny>,
        signature: &str,
        emit_diagnostics: bool,
    ) -> PyResult<()> {
        let _ = emit_diagnostics;
        let Ok(helpers) = helpers.cast::<PyDict>() else {
            return Ok(());
        };
        let prior = read_streaks(helpers);
        let threshold = cap_config(py, &ctx).sandbox_down_threshold;
        let (next, arm) = dispatch::advance_sandbox_down_streak(&prior, signature, threshold);
        match next {
            Some(state) => {
                let cell = PyDict::new(py);
                cell.set_item("signature", state.signature)?;
                cell.set_item("count", state.count)?;
                helpers.set_item(SANDBOX_DOWN_STREAK_STATE_KEY, cell)?;
            }
            None => {
                let _ = helpers.del_item(SANDBOX_DOWN_STREAK_STATE_KEY);
            }
        }
        if arm {
            helpers.set_item(SANDBOX_DOWN_INJECTION_PENDING_KEY, true)?;
        }
        Ok(())
    }

    /// A successful call ends every streak this module keeps.
    #[staticmethod]
    fn _reset_consecutive_error_streak(py: Python<'_>, ctx: Py<PyAny>) {
        reset_streaks(py, &ctx);
    }

    /// The denial for the first precondition a call has not satisfied.
    #[staticmethod]
    #[pyo3(signature = (*, tool, arguments, ctx))]
    fn _check_tool_preconditions(
        py: Python<'_>,
        tool: Py<PyAny>,
        arguments: Option<Bound<'_, PyAny>>,
        ctx: Py<PyAny>,
    ) -> PyResult<Option<String>> {
        let arguments = match arguments {
            Some(value) => value.unbind(),
            None => PyDict::new(py).into_any().unbind(),
        };
        Ok(check_preconditions_for(py, &ctx, &tool, &arguments))
    }

    /// Persist that a call satisfied whatever it satisfies.
    #[staticmethod]
    #[pyo3(signature = (*, tool, tool_name, arguments, ctx))]
    fn _record_precondition_satisfaction(
        py: Python<'_>,
        tool: Py<PyAny>,
        tool_name: &str,
        arguments: Option<Bound<'_, PyAny>>,
        ctx: Py<PyAny>,
    ) -> PyResult<()> {
        let arguments = match arguments {
            Some(value) => value.unbind(),
            None => PyDict::new(py).into_any().unbind(),
        };
        record_satisfaction_for(py, &ctx, &tool, tool_name, &arguments);
        Ok(())
    }

    /// Drive one dispatch, producing envelopes and then the outcome.
    ///
    /// The stream ends with a `DispatchOutcome` on every path that produces
    /// one, and the caller switches on the type of each item. The stream events
    /// the model's own tool-use block produced are emitted upstream and are not
    /// synthesised again here.
    #[pyo3(signature = (*, tool_call, ctx, visibility_policy, timeout_seconds, subagent_whitelist=None, preapproved_tool_call_id=None, admit_evidence=None))]
    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &self,
        py: Python<'_>,
        tool_call: Bound<'_, PyAny>,
        ctx: Bound<'_, PyAny>,
        visibility_policy: Bound<'_, PyAny>,
        timeout_seconds: i64,
        subagent_whitelist: Option<Bound<'_, PyAny>>,
        preapproved_tool_call_id: Option<String>,
        admit_evidence: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<NativeAsyncGenerator>> {
        // The two a dispatch cannot proceed without. A dispatcher built
        // without them is refused HERE, where it would need them, rather than
        // at construction — where the reference does not refuse either.
        if self.registry.bind(py).is_none() {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "ToolDispatcher was built without a registry",
            ));
        }
        if self.gate.bind(py).is_none() {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "ToolDispatcher was built without a permission gate",
            ));
        }
        let shared = coroutine::shared();
        let run = DispatchRun {
            shared: shared.clone(),
            registry: self.registry.clone_ref(py),
            gate: self.gate.clone_ref(py),
            hooks: self.hooks.as_ref().map(|hooks| hooks.clone_ref(py)),
            counter: self.counter.as_ref().map(|counter| counter.clone_ref(py)),
            tool_call: tool_call.unbind(),
            ctx: ctx.unbind(),
            visibility_policy: visibility_policy.unbind(),
            timeout_seconds,
            subagent_whitelist: subagent_whitelist
                .filter(|value| !value.is_none())
                .map(Bound::unbind),
            preapproved_tool_call_id,
            admit_evidence: admit_evidence
                .filter(|value| !value.is_none())
                .map(Bound::unbind),
        };
        NativeAsyncGenerator::spawn(py, shared, run.run())
    }
}

/// Pop the one-shot signal a sandbox-down streak armed.
///
/// True exactly once per streak. A missing bag is no signal, and this never
/// raises: failing to read a nudge must not break the loop that asks for it.
#[pyfunction]
#[pyo3(name = "consume_sandbox_down_injection_signal", signature = (helpers))]
fn py_consume_sandbox_down_injection_signal(helpers: Option<Bound<'_, PyAny>>) -> PyResult<bool> {
    let Some(helpers) = helpers else {
        return Ok(false);
    };
    if helpers.is_none() {
        return Ok(false);
    }
    let armed = match helpers.get_item(SANDBOX_DOWN_INJECTION_PENDING_KEY) {
        Ok(value) => value.is_truthy()?,
        Err(_) => false,
    };
    let _ = helpers.del_item(SANDBOX_DOWN_INJECTION_PENDING_KEY);
    Ok(armed)
}

/// Drop this module's per-run cells from a bag; return how many went.
///
/// Anything is accepted, so a caller does not have to know what a host put on
/// the engine: a bag that cannot be written to simply has nothing to clear.
#[pyfunction]
#[pyo3(name = "clear_run_scoped_helpers", signature = (helpers))]
fn py_clear_run_scoped_helpers(helpers: Bound<'_, PyAny>) -> PyResult<usize> {
    // Anything a key can be deleted from will do: a host may keep the bag as
    // something other than a plain mapping, and a bag this cannot clear carries
    // the previous run's streaks into the next one.
    if !helpers.hasattr("__delitem__").unwrap_or(false) {
        return Ok(0);
    }
    let mut removed = 0;
    for key in RUN_SCOPED_HELPER_KEYS {
        if helpers.contains(key).unwrap_or(false) {
            helpers.del_item(key)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Count one call against a per-tool soft cap and produce the warning, if any.
///
/// The count is scoped to the bag, so a child run keeps its own. The warning is
/// advisory: the tool already ran, and nothing here changes the outcome.
#[pyfunction]
#[pyo3(name = "_record_tool_call_soft_cap_warning", signature = (*, ctx, tool_name))]
fn py_record_tool_call_soft_cap_warning(
    py: Python<'_>,
    ctx: Py<PyAny>,
    tool_name: String,
) -> PyResult<Py<crate::coroutine::NativeCoroutine>> {
    let shared = coroutine::shared();
    let inner = shared.clone();
    let driven = async move {
        let prepared = Python::attach(|py| -> PyResult<Option<(Py<PyAny>, Py<PyDict>, i64)>> {
            let Some(helpers) = helpers_of(py, &ctx) else {
                return Ok(None);
            };
            let Some(raw_limits) = helpers.get_item(TOOL_CALL_SOFT_CAPS_HELPER_KEY)? else {
                return Ok(None);
            };
            let Ok(limits) = raw_limits.cast::<PyDict>() else {
                return Ok(None);
            };
            let limit = match limits.get_item(tool_name.as_str())? {
                Some(raw) => py_to_value(&raw)
                    .ok()
                    .as_ref()
                    .and_then(dispatch::coerce_non_negative_int),
                None => None,
            };
            let Some(limit) = limit.filter(|limit| *limit != 0) else {
                return Ok(None);
            };
            let state = match helpers.get_item(TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY)? {
                Some(existing) if existing.cast::<PyDict>().is_ok() => {
                    existing.cast::<PyDict>()?.clone()
                }
                _ => {
                    let fresh = PyDict::new(py);
                    helpers.set_item(TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY, &fresh)?;
                    fresh
                }
            };
            let mut lock = state.get_item(TOOL_CALL_SOFT_CAP_LOCK_KEY)?;
            if lock.is_none() {
                lock = helpers.get_item(TOOL_SHARED_STATE_LOCK_HELPER_KEY)?;
            }
            let lock = match lock {
                Some(candidate) if candidate.hasattr("__aenter__")? => candidate,
                _ => py.import("asyncio")?.getattr("Lock")?.call0()?,
            };
            state.set_item(TOOL_CALL_SOFT_CAP_LOCK_KEY, &lock)?;
            Ok(Some((lock.unbind(), state.unbind(), limit)))
        })?;
        let Some((lock, state, limit)) = prepared else {
            return Python::attach(|py| Ok(py.None()));
        };

        let entering = Python::attach(|py| -> PyResult<Py<PyAny>> {
            Ok(lock.bind(py).call_method0("__aenter__")?.unbind())
        })?;
        await_py(&inner, entering).await?;

        let warning = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let state = state.bind(py);
            let counts = match state.get_item(TOOL_CALL_SOFT_CAP_COUNTS_KEY)? {
                Some(existing) if existing.cast::<PyDict>().is_ok() => {
                    existing.cast::<PyDict>()?.clone()
                }
                _ => PyDict::new(py),
            };
            state.set_item(TOOL_CALL_SOFT_CAP_COUNTS_KEY, &counts)?;
            let previous = match counts.get_item(tool_name.as_str())? {
                Some(raw) => py_to_value(&raw)
                    .ok()
                    .as_ref()
                    .and_then(dispatch::coerce_non_negative_int)
                    .unwrap_or(0),
                None => 0,
            };
            let count = previous + 1;
            counts.set_item(tool_name.as_str(), count)?;
            let Some(warning) = dispatch::soft_cap_warning(&tool_name, limit, count) else {
                return Ok(py.None());
            };
            let recorded =
                json_to_py(py, &Value::Object(warning.to_value().into_iter().collect()))?;
            let warnings = match state.get_item(TOOL_CALL_SOFT_CAP_WARNINGS_KEY)? {
                Some(existing) if existing.cast::<PyList>().is_ok() => {
                    existing.cast::<PyList>()?.clone()
                }
                _ => PyList::empty(py),
            };
            state.set_item(TOOL_CALL_SOFT_CAP_WARNINGS_KEY, &warnings)?;
            warnings.append(recorded.bind(py).cast::<PyDict>()?.copy()?)?;
            Ok(recorded)
        });

        let leaving = Python::attach(|py| -> PyResult<Py<PyAny>> {
            Ok(lock
                .bind(py)
                .call_method1("__aexit__", (py.None(), py.None(), py.None()))?
                .unbind())
        });
        if let Ok(leaving) = leaving {
            let _ = await_py(&inner, leaving).await;
        }
        warning
    };
    crate::coroutine::NativeCoroutine::spawn(py, shared, driven)
}

/// Append a soft-cap warning below the tool's own text.
#[pyfunction]
#[pyo3(name = "_append_soft_cap_warning_to_content", signature = (content, warning))]
fn py_append_soft_cap_warning_to_content(
    content: &str,
    warning: Bound<'_, PyAny>,
) -> PyResult<String> {
    let message = match warning.get_item("message") {
        Ok(value) if value.is_truthy()? => value.str()?.to_string(),
        _ => String::new(),
    };
    Ok(dispatch::append_soft_cap_warning_to_content(
        content, &message,
    ))
}

/// Merge a soft-cap warning into a result's metadata bag.
#[pyfunction]
#[pyo3(name = "_merge_soft_cap_warning_metadata", signature = (metadata, warning))]
fn py_merge_soft_cap_warning_metadata(
    py: Python<'_>,
    metadata: Option<Bound<'_, PyAny>>,
    warning: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let merged = PyDict::new(py);
    if let Some(metadata) = metadata.filter(|m| !m.is_none()) {
        merged.update(metadata.cast::<pyo3::types::PyMapping>()?)?;
    }
    let entry = PyDict::new(py);
    entry.update(warning.cast::<pyo3::types::PyMapping>()?)?;
    merged.set_item(TOOL_CALL_SOFT_CAP_METADATA_KEY, &entry)?;
    let history = match merged.get_item(TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY)? {
        Some(existing) if existing.cast::<PyList>().is_ok() => {
            let previous = existing.cast::<PyList>()?.clone();
            let out = PyList::empty(py);
            for item in previous.iter() {
                out.append(item)?;
            }
            out
        }
        _ => PyList::empty(py),
    };
    history.append(&entry)?;
    merged.set_item(TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY, history)?;
    Ok(merged.into_any().unbind())
}

/// Rewrite a tool-result envelope so it carries the warning too.
///
/// Anything that is not a tool result passes through untouched.
#[pyfunction]
#[pyo3(name = "_annotate_tool_result_event", signature = (event, *, warning, content, metadata))]
fn py_annotate_tool_result_event(
    py: Python<'_>,
    event: Bound<'_, PyAny>,
    warning: Bound<'_, PyAny>,
    content: String,
    metadata: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let kind: String = event.getattr("type")?.extract().unwrap_or_default();
    if kind != EventType::ToolResult.as_str() {
        return Ok(event.unbind());
    }
    let payload = event.getattr("payload")?.cast::<PyDict>()?.copy()?;
    let blocks = payload.get_item("content_blocks")?;
    let rewritten = PyList::empty(py);
    let mut replaced = false;
    if let Some(blocks) = blocks.filter(|b| b.cast::<PyList>().is_ok()) {
        for block in blocks.cast::<PyList>()?.iter() {
            let is_text = block
                .cast::<PyDict>()
                .ok()
                .and_then(|b| b.get_item("type").ok().flatten())
                .and_then(|value| value.extract::<String>().ok())
                .map(|value| value == "text")
                .unwrap_or(false);
            if !replaced && is_text {
                let next = block.cast::<PyDict>()?.copy()?;
                next.set_item("text", content.as_str())?;
                rewritten.append(next)?;
                replaced = true;
            } else {
                rewritten.append(block)?;
            }
        }
    }
    if rewritten.is_empty() {
        let block = PyDict::new(py);
        block.set_item("type", "text")?;
        block.set_item("text", content.as_str())?;
        rewritten.append(block)?;
    }
    payload.set_item("content_blocks", rewritten)?;
    payload.set_item("metadata", &metadata)?;
    if let Some(error) = payload.get_item("error")? {
        if let Ok(error) = error.cast::<PyDict>() {
            let next = error.copy()?;
            let carried = PyDict::new(py);
            carried.update(warning.cast::<pyo3::types::PyMapping>()?)?;
            next.set_item("soft_cap_warning", carried)?;
            payload.set_item("error", next)?;
        }
    }
    // A copy, not a rebuild: the envelope keeps its id, the moment it was
    // stamped, and anything else it carries that this does not know about.
    let update = PyDict::new(py);
    update.set_item("payload", payload)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    Ok(event.call_method("model_copy", (), Some(&kwargs))?.unbind())
}

/// Read a strict-boolean flag out of a tool result's metadata bag.
///
/// Only an actual boolean overrides the default: the bag is a place a hook can
/// write, and a truthy value of some other type is not a classification.
#[pyfunction]
#[pyo3(name = "_metadata_flag", signature = (metadata, key, *, default))]
fn py_metadata_flag(
    metadata: Option<&Bound<'_, PyAny>>,
    key: &str,
    default: bool,
) -> PyResult<bool> {
    let Some(metadata) = metadata else {
        return Ok(default);
    };
    let Ok(mapping) = metadata.cast::<PyDict>() else {
        return Ok(default);
    };
    if mapping.is_empty() {
        return Ok(default);
    }
    let Some(value) = mapping.get_item(key)? else {
        return Ok(default);
    };
    if value.is_instance_of::<pyo3::types::PyBool>() {
        return value.extract();
    }
    Ok(default)
}

/// The per-run helper bag a context carries, when it carries one.
#[pyfunction]
#[pyo3(name = "_helpers_of")]
fn py_helpers_of(py: Python<'_>, ctx: Py<PyAny>) -> Option<Py<PyAny>> {
    helpers_of(py, &ctx).map(|bag| bag.into_any().unbind())
}

/// One value as a whole number that is not negative, or nothing.
#[pyfunction]
#[pyo3(name = "_coerce_non_negative_int")]
fn py_coerce_non_negative_int(value: &Bound<'_, PyAny>) -> PyResult<Option<i64>> {
    if value.is_instance_of::<pyo3::types::PyBool>() {
        return Ok(None);
    }
    let stated = match crate::compat::py_to_value(value) {
        Ok(stated) => stated,
        Err(_) => return Ok(None),
    };
    Ok(dispatch::coerce_non_negative_int(&stated))
}

/// The wall-clock budget one tool invocation gets.
///
/// A tool that runs its own long-lived unit with a clock of its own declares
/// so, and gets the budget it declares; every other tool gets the flat one.
#[pyfunction]
#[pyo3(name = "_resolve_tool_timeout_seconds", signature = (tool, *, flat_timeout_seconds))]
fn py_resolve_tool_timeout_seconds(
    tool: &Bound<'_, PyAny>,
    flat_timeout_seconds: i64,
) -> PyResult<f64> {
    let should_defer = tool
        .getattr("should_defer")
        .ok()
        .filter(|value| value.is_instance_of::<pyo3::types::PyBool>())
        .and_then(|value| value.extract::<bool>().ok())
        .unwrap_or(false);
    let declared = match tool.getattr("default_timeout_ms") {
        Ok(value) => py_coerce_non_negative_int(&value)?,
        Err(_) => None,
    };
    Ok(dispatch::resolve_tool_timeout_seconds(
        should_defer,
        declared,
        flat_timeout_seconds,
    ))
}

/// The per-run cancel event out of the helper bag, when there is a real one.
#[pyfunction]
#[pyo3(name = "_run_cancel_event")]
fn py_run_cancel_event(py: Python<'_>, ctx: Py<PyAny>) -> Option<Py<PyAny>> {
    cancel_event_of(py, &ctx)
}

/// The bounded drain a cancelled in-flight tool task gets.
#[pyfunction]
#[pyo3(name = "_tool_cancel_drain_seconds")]
fn py_tool_cancel_drain_seconds(py: Python<'_>, ctx: Py<PyAny>) -> f64 {
    cancel_drain_seconds(py, &ctx)
}

/// The nudge for a name that is a contract block rather than a tool.
#[pyfunction]
#[pyo3(name = "_contract_hallucination_hint", signature = (tool_name, *, finalize_terminal=false))]
fn py_contract_hallucination_hint(tool_name: &str, finalize_terminal: bool) -> String {
    dispatch::contract_hallucination_hint(tool_name, finalize_terminal)
}

/// The metadata a replayable dispatch failure carries.
#[pyfunction]
#[pyo3(name = "_dispatch_replay_metadata", signature = (kind, message, extra=None))]
fn py_dispatch_replay_metadata(
    py: Python<'_>,
    kind: &Bound<'_, PyAny>,
    message: &str,
    extra: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let Some(kind) = error_kind_from_py(kind)? else {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "kind is not a dispatch error kind",
        ));
    };
    let carried = match extra {
        Some(extra) if !extra.is_none() => {
            crate::compat::load_value(crate::compat::py_to_value(extra)?)
                .map_err(pyo3::exceptions::PyValueError::new_err)?
        }
        _ => IndexMap::new(),
    };
    metadata_to_py(
        py,
        &dispatch::dispatch_replay_metadata(kind, message, Some(carried)),
    )
}

/// Whether a value nests containers deeper than the bound.
#[pyfunction]
#[pyo3(name = "_nesting_exceeds")]
fn py_nesting_exceeds_named(value: &Bound<'_, PyAny>, max_depth: usize) -> PyResult<bool> {
    py_nesting_exceeds(value, max_depth)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "tool_dispatch",
        "protocore._native.runtime.tool_dispatch",
    )?;
    m.add(
        "DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY",
        DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY,
    )?;
    m.add(
        "DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY",
        DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY,
    )?;
    m.add(
        "DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY",
        DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY,
    )?;
    m.add(
        "DISPATCH_STRUCTURED_ERROR_METADATA_KEY",
        DISPATCH_STRUCTURED_ERROR_METADATA_KEY,
    )?;
    m.add(
        "STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY",
        STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY,
    )?;
    m.add("STRUCTURED_ERROR_REASON_KEY", STRUCTURED_ERROR_REASON_KEY)?;
    m.add("HELPER_RUN_CANCEL_EVENT_KEY", HELPER_RUN_CANCEL_EVENT_KEY)?;
    m.add(
        "HELPER_SUBAGENT_TREE_BUDGET_KEY",
        HELPER_SUBAGENT_TREE_BUDGET_KEY,
    )?;
    m.add(
        "HELPER_SUBAGENT_TREE_PERMIT_KEY",
        HELPER_SUBAGENT_TREE_PERMIT_KEY,
    )?;
    m.add("HELPER_RUN_WORK_LEDGER_KEY", HELPER_RUN_WORK_LEDGER_KEY)?;
    m.add(
        "TOOL_CALL_SOFT_CAPS_HELPER_KEY",
        TOOL_CALL_SOFT_CAPS_HELPER_KEY,
    )?;
    m.add(
        "TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY",
        TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY,
    )?;
    m.add(
        "TOOL_CALL_SOFT_CAP_METADATA_KEY",
        TOOL_CALL_SOFT_CAP_METADATA_KEY,
    )?;
    m.add(
        "TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY",
        TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY,
    )?;
    let keys = PyFrozenSet::new(m.py(), RUN_SCOPED_HELPER_KEYS.iter())?;
    m.add("RUN_SCOPED_HELPER_KEYS", keys)?;
    m.add("SUPERVISOR_URL_PATTERN", dispatch::SUPERVISOR_URL_PATTERN)?;
    m.add(
        "_CONSECUTIVE_ERROR_STATE_KEY",
        dispatch::CONSECUTIVE_ERROR_STATE_KEY,
    )?;
    m.add(
        "_DEFAULT_CONSECUTIVE_ERROR_CAP",
        dispatch::DEFAULT_CONSECUTIVE_ERROR_CAP,
    )?;
    m.add(
        "_TOOL_SHARED_STATE_LOCK_HELPER_KEY",
        dispatch::TOOL_SHARED_STATE_LOCK_HELPER_KEY,
    )?;
    m.add(
        "_TOOL_CALL_SOFT_CAP_COUNTS_KEY",
        dispatch::TOOL_CALL_SOFT_CAP_COUNTS_KEY,
    )?;
    m.add(
        "_TOOL_CALL_SOFT_CAP_WARNINGS_KEY",
        dispatch::TOOL_CALL_SOFT_CAP_WARNINGS_KEY,
    )?;
    m.add(
        "_TOOL_CALL_SOFT_CAP_LOCK_KEY",
        dispatch::TOOL_CALL_SOFT_CAP_LOCK_KEY,
    )?;
    m.add(
        "_SANDBOX_DOWN_STREAK_STATE_KEY",
        dispatch::SANDBOX_DOWN_STREAK_STATE_KEY,
    )?;
    m.add(
        "_SANDBOX_DOWN_INJECTION_PENDING_KEY",
        dispatch::SANDBOX_DOWN_INJECTION_PENDING_KEY,
    )?;
    m.add(
        "_SANDBOX_DOWN_CANONICAL_SUFFIX",
        dispatch::SANDBOX_DOWN_CANONICAL_SUFFIX,
    )?;
    m.add(
        "_DEFAULT_SANDBOX_DOWN_THRESHOLD",
        dispatch::DEFAULT_SANDBOX_DOWN_THRESHOLD,
    )?;
    m.add(
        "_STRING_TYPE_STREAK_STATE_KEY",
        dispatch::STRING_TYPE_STREAK_STATE_KEY,
    )?;
    m.add(
        "_STRING_TYPE_CANONICAL_MARKER",
        dispatch::STRING_TYPE_CANONICAL_MARKER,
    )?;
    m.add(
        "_DEFAULT_STRING_TYPE_TERMINAL_CAP",
        dispatch::DEFAULT_STRING_TYPE_TERMINAL_CAP,
    )?;
    m.add(
        "_TOOL_CANCEL_DRAIN_FALLBACK_SECONDS",
        dispatch::TOOL_CANCEL_DRAIN_FALLBACK_SECONDS,
    )?;
    m.add("UUID_PATTERN", dispatch::UUID_PATTERN)?;
    m.add("HEX_TOKEN_PATTERN", dispatch::HEX_TOKEN_PATTERN)?;
    m.add("NUMBER_PATTERN", dispatch::NUMBER_PATTERN)?;
    m.add(
        "TIMEOUT_DURATION_PATTERN",
        dispatch::TIMEOUT_DURATION_PATTERN,
    )?;
    m.add("QUOTED_PATTERN", dispatch::QUOTED_PATTERN)?;
    m.add("FILE_PATH_PATTERN", dispatch::FILE_PATH_PATTERN)?;
    m.add("SANDBOX_DOWN_PATTERN", dispatch::SANDBOX_DOWN_PATTERN)?;
    m.add(
        "BASH_CMD_MISSING_PATTERN",
        dispatch::BASH_CMD_MISSING_PATTERN,
    )?;
    m.add(
        "STRING_TYPE_VALIDATION_PATTERN",
        dispatch::STRING_TYPE_VALIDATION_PATTERN,
    )?;
    m.add(
        "CONTRACT_HALLUCINATION_PATTERN",
        dispatch::CONTRACT_HALLUCINATION_PATTERN,
    )?;
    m.add_class::<PyDispatchOutcome>()?;
    m.add_class::<PyToolDispatcher>()?;
    m.add_function(wrap_pyfunction!(
        py_consume_sandbox_down_injection_signal,
        &m
    )?)?;
    m.add_function(wrap_pyfunction!(py_clear_run_scoped_helpers, &m)?)?;
    m.add_function(wrap_pyfunction!(py_record_tool_call_soft_cap_warning, &m)?)?;
    m.add_function(wrap_pyfunction!(py_append_soft_cap_warning_to_content, &m)?)?;
    m.add_function(wrap_pyfunction!(py_merge_soft_cap_warning_metadata, &m)?)?;
    m.add_function(wrap_pyfunction!(py_annotate_tool_result_event, &m)?)?;
    m.add_function(wrap_pyfunction!(py_metadata_flag, &m)?)?;
    m.add_function(wrap_pyfunction!(py_helpers_of, &m)?)?;
    m.add_function(wrap_pyfunction!(py_coerce_non_negative_int, &m)?)?;
    m.add_function(wrap_pyfunction!(py_resolve_tool_timeout_seconds, &m)?)?;
    m.add_function(wrap_pyfunction!(py_run_cancel_event, &m)?)?;
    m.add_function(wrap_pyfunction!(py_tool_cancel_drain_seconds, &m)?)?;
    m.add_function(wrap_pyfunction!(py_contract_hallucination_hint, &m)?)?;
    m.add_function(wrap_pyfunction!(py_dispatch_replay_metadata, &m)?)?;
    m.add_function(wrap_pyfunction!(py_nesting_exceeds_named, &m)?)?;
    Ok(())
}
