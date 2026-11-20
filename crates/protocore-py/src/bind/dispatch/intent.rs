// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.intent`: durable tool intent.
//!
//! `IntentRecord` is the pin's mutable, slotted dataclass as a native class
//! (`mutable_dataclass!`): every field is the Python object it was given.
//! The lifecycle, the fingerprint digest, the replay and repeat policies,
//! the reading of a dict back into a record and the pause check are the
//! crate's (`protocore::runtime::intent`); the binding reads the fields it
//! needs off the object (through the attribute, so a subclass's property is
//! honoured) and writes back only the fields the crate changed. The payload
//! a fingerprint digests is `json.dumps(arguments, ensure_ascii=False,
//! sort_keys=True, default=str)` of the interpreter (with `repr` when that
//! raises), so any Python value fingerprints exactly as in the reference.
//! `IntentPauseMismatch` and the `Literal` aliases stay the facade's.

use std::collections::HashSet;

use protocore::runtime::intent::{self as core, IntentRecord, IntentSource};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySet, PyString, PyType};

use super::common::facade_once;
use crate::bind::contracts_stores::mutable::mutable_dataclass;
use crate::bind::leaves::add_function;
use crate::types::tool_roles::PyToolRoleMap;

const MODULE: &str = "protocore.runtime.intent";
const ROLES_MODULE: &str = "protocore.contracts.tool_roles";

mutable_dataclass!(PyIntentRecord, "IntentRecord", "protocore.runtime.intent");

// --- reading a record --------------------------------------------------------

/// `str(value)` of a field: the text itself for a `str`.
fn text_of(value: &Bound<'_, PyAny>) -> PyResult<String> {
    match value.cast::<PyString>() {
        Ok(text) => Ok(text.to_str()?.to_owned()),
        Err(_) => Ok(value.str()?.to_str()?.to_owned()),
    }
}

fn field_text(intent: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    text_of(&intent.getattr(name)?)
}

/// The field as text when it is a `str`, else `None` (a field that compares
/// unequal to every state and outcome).
fn field_str(intent: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<String>> {
    let value = intent.getattr(name)?;
    Ok(match value.cast::<PyString>() {
        Ok(text) => Some(text.to_str()?.to_owned()),
        Err(_) => None,
    })
}

/// The state of a record for the crate's comparisons (`intent.state !=
/// SETTLED`): a non-`str` state is no state the crate names.
fn state_of(intent: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(field_str(intent, "state")?.unwrap_or_default())
}

/// The record's fields the crate's rules read, as the crate's record.
pub(crate) fn record_of(intent: &Bound<'_, PyAny>) -> PyResult<IntentRecord> {
    let mut record = IntentRecord::new(
        field_text(intent, "operation_id")?,
        field_text(intent, "tool_name")?,
        field_text(intent, "tool_call_id")?,
        Vec::new(),
        field_str(intent, "replay")?.unwrap_or_default(),
    );
    record.repeat_safe = intent.getattr("repeat_safe")?.is_truthy()?;
    record.state = state_of(intent)?;
    record.outcome = field_str(intent, "outcome")?.unwrap_or_default();
    record.arguments_fingerprint = field_text(intent, "arguments_fingerprint")?;
    record.key = field_text(intent, "_key")?;
    Ok(record)
}

// --- the fingerprint ---------------------------------------------------------

/// `json.dumps(arguments, ensure_ascii=False, sort_keys=True, default=str)`,
/// or `repr(arguments)` when that raises `TypeError` / `ValueError`.
fn payload(arguments: &Bound<'_, PyAny>) -> PyResult<String> {
    let py = arguments.py();
    let dumps = {
        static DUMPS: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
        DUMPS
            .get_or_try_init(py, || -> PyResult<Py<PyAny>> {
                Ok(py.import("json")?.getattr("dumps")?.unbind())
            })?
            .bind(py)
            .clone()
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("ensure_ascii", false)?;
    kwargs.set_item("sort_keys", true)?;
    kwargs.set_item("default", py.get_type::<PyString>())?;
    match dumps.call((arguments,), Some(&kwargs)) {
        Ok(text) => text.extract(),
        Err(error)
            if error.is_instance_of::<PyTypeError>(py)
                || error.is_instance_of::<PyValueError>(py) =>
        {
            Ok(arguments.repr()?.to_str()?.to_owned())
        }
        Err(error) => Err(error),
    }
}

fn fingerprint(tool_name: &str, arguments: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::fingerprint_of_payload(
        tool_name,
        &payload(arguments)?,
    ))
}

/// Stable short digest of the call a record stands for.
#[pyfunction]
#[pyo3(name = "_fingerprint")]
fn fingerprint_private(tool_name: &str, arguments: &Bound<'_, PyAny>) -> PyResult<String> {
    fingerprint(tool_name, arguments)
}

/// The digest a record carries for the call it stands for.
#[pyfunction]
fn fingerprint_arguments(tool_name: &str, arguments: &Bound<'_, PyAny>) -> PyResult<String> {
    fingerprint(tool_name, arguments)
}

// --- IntentRecord ------------------------------------------------------------

#[pymethods]
impl PyIntentRecord {
    /// Key under which a repeat of this exact call is the same call.
    #[getter]
    fn idempotency_key(slf: &Bound<'_, Self>) -> PyResult<String> {
        Ok(record_of(slf.as_any())?.idempotency_key())
    }

    /// Whether re-issuing this call would change anything a second time.
    #[getter]
    fn repeat_is_safe(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        // `return self.repeat_safe`: the field as it is.
        Ok(slf.getattr("repeat_safe")?.unbind())
    }

    #[getter]
    fn outcome_is_unknown(slf: &Bound<'_, Self>) -> PyResult<bool> {
        let me = slf.as_any();
        let mut record = IntentRecord::new("", "", "", Vec::new(), "");
        record.state = state_of(me)?;
        record.outcome = field_str(me, "outcome")?.unwrap_or_default();
        Ok(record.outcome_is_unknown())
    }

    fn to_dict<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let py = slf.py();
        let me = slf.as_any();
        let out = PyDict::new(py);
        for name in ["operation_id", "tool_name", "tool_call_id"] {
            out.set_item(name, me.getattr(name)?)?;
        }
        out.set_item(
            "reserved_result_ids",
            PyList::new(
                py,
                me.getattr("reserved_result_ids")?
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?,
        )?;
        for name in [
            "replay",
            "repeat_safe",
            "state",
            "outcome",
            "result",
            "arguments_fingerprint",
            "pause_fingerprint",
            "reported",
            "idempotency_key",
        ] {
            out.set_item(name, me.getattr(name)?)?;
        }
        Ok(out)
    }

    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, PyType>,
        data: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let source = HostDict::read(data)?;
        let record = core::intent_from_dict(&source);
        let kwargs = PyDict::new(py);
        kwargs.set_item("operation_id", &record.operation_id)?;
        kwargs.set_item("tool_name", &record.tool_name)?;
        kwargs.set_item("tool_call_id", &record.tool_call_id)?;
        kwargs.set_item(
            "reserved_result_ids",
            PyList::new(py, &record.reserved_result_ids)?,
        )?;
        kwargs.set_item("replay", &record.replay)?;
        kwargs.set_item("repeat_safe", record.repeat_safe)?;
        kwargs.set_item("state", &record.state)?;
        kwargs.set_item("outcome", &record.outcome)?;
        kwargs.set_item("result", &record.result)?;
        kwargs.set_item("arguments_fingerprint", &record.arguments_fingerprint)?;
        kwargs.set_item("reported", record.reported)?;
        let made = cls.call((), Some(&kwargs))?;
        made.setattr("pause_fingerprint", &record.pause_fingerprint)?;
        if !record.key.is_empty() {
            made.setattr("_key", &record.key)?;
        }
        Ok(made)
    }
}

/// A host's `data` read as `from_dict` reads it, key by key, with Python's
/// own `str()` and truth.
struct HostDict {
    text: Vec<(&'static str, Option<String>)>,
    truth: Vec<(&'static str, bool)>,
    string: Vec<(&'static str, Option<String>)>,
    texts: Vec<String>,
}

impl HostDict {
    fn read(data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let get = |key: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
            let value = data.call_method1("get", (key,))?;
            Ok(if value.is_none() && !data.contains(key)? {
                None
            } else {
                Some(value)
            })
        };
        let mut text = Vec::new();
        for key in [
            "operation_id",
            "tool_name",
            "tool_call_id",
            "arguments_fingerprint",
        ] {
            text.push((key, get(key)?.map(|v| text_of(&v)).transpose()?));
        }
        let mut truth = Vec::new();
        for key in ["repeat_safe", "reported"] {
            truth.push((
                key,
                get(key)?
                    .map(|v| v.is_truthy())
                    .transpose()?
                    .unwrap_or(false),
            ));
        }
        let mut string = Vec::new();
        for key in [
            "state",
            "outcome",
            "replay",
            "result",
            "pause_fingerprint",
            "idempotency_key",
        ] {
            let value = data.call_method1("get", (key,))?;
            string.push((
                key,
                value
                    .cast::<PyString>()
                    .ok()
                    .map(|s| s.to_str().map(str::to_owned))
                    .transpose()?,
            ));
        }
        // `[str(item) for item in data.get("reserved_result_ids") or []]`
        let ids = data.call_method1("get", ("reserved_result_ids",))?;
        let texts = if ids.is_truthy()? {
            ids.try_iter()?
                .map(|item| text_of(&item?))
                .collect::<PyResult<_>>()?
        } else {
            Vec::new()
        };
        Ok(Self {
            text,
            truth,
            string,
            texts,
        })
    }
}

impl IntentSource for HostDict {
    fn text(&self, key: &str, default: &str) -> String {
        self.text
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.clone())
            .unwrap_or_else(|| default.to_owned())
    }

    fn truth(&self, key: &str) -> bool {
        self.truth.iter().any(|(k, v)| *k == key && *v)
    }

    fn string(&self, key: &str) -> Option<String> {
        self.string
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.clone())
    }

    fn texts(&self, _key: &str) -> Vec<String> {
        self.texts.clone()
    }
}

// --- policies ----------------------------------------------------------------

#[pyfunction]
#[pyo3(name = "_named_tools")]
fn named_tools<'py>(py: Python<'py>, names: &str) -> PyResult<Bound<'py, PySet>> {
    PySet::new(py, core::named_tools(names))
}

#[pyfunction]
fn replay_policy_for(tool_name: &str, rc: &Bound<'_, PyAny>) -> PyResult<&'static str> {
    let names: String = rc.getattr("intent_never_replay_tools")?.extract()?;
    Ok(core::replay_policy_from(tool_name, &names))
}

/// `bool(roles.roles_of(tool_name) & REPEAT_SAFE_ROLES)`: the crate's map
/// answers natively, a host's map is asked.
fn roles_repeat_safe(py: Python<'_>, tool_name: &str, roles: &Bound<'_, PyAny>) -> PyResult<bool> {
    if let Ok(native) = roles.cast::<PyToolRoleMap>() {
        return Ok(native.get().inner.has_any_role(
            Some(tool_name),
            &protocore::contracts::tool_roles::REPEAT_SAFE_ROLES,
        ));
    }
    let held = roles.call_method1("roles_of", (tool_name,))?;
    let safe = facade_once!(py, ROLES_MODULE, "REPEAT_SAFE_ROLES")?;
    held.call_method1("__and__", (safe,))?.is_truthy()
}

fn empty_roles(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    facade_once!(py, ROLES_MODULE, "EMPTY_TOOL_ROLE_MAP")
}

/// Whether an interrupted call of this tool may simply be re-issued.
#[pyfunction]
#[pyo3(signature = (tool_name, rc, roles=None))]
fn repeat_is_safe_for(
    py: Python<'_>,
    tool_name: &str,
    rc: &Bound<'_, PyAny>,
    roles: Option<&Bound<'_, PyAny>>,
) -> PyResult<bool> {
    let listed: String = rc.getattr("intent_repeat_safe_tools")?.extract()?;
    if core::listed_repeat_safe(tool_name, &listed) {
        return Ok(true);
    }
    let roles = match roles {
        Some(roles) => roles.clone(),
        None => empty_roles(py)?,
    };
    roles_repeat_safe(py, tool_name, &roles)
}

/// Build the record written before the call is made.
#[pyfunction]
#[pyo3(signature = (*, tool_name, tool_call_id, rc, arguments=None, state=None, roles=None))]
fn commit_intent<'py>(
    py: Python<'py>,
    tool_name: &str,
    tool_call_id: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    arguments: Option<&Bound<'py, PyAny>>,
    state: Option<&Bound<'py, PyAny>>,
    roles: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let replay = replay_policy_for(tool_name, rc)?;
    let repeat_safe = repeat_is_safe_for(py, tool_name, rc, roles)?;
    let none = py.None().into_bound(py);
    let fingerprint = fingerprint(tool_name, arguments.unwrap_or(&none))?;
    let made = core::commit_intent_with(
        tool_name,
        "",
        replay,
        fingerprint,
        core::DISPATCHED,
        repeat_safe,
    );
    let kwargs = PyDict::new(py);
    kwargs.set_item("operation_id", &made.operation_id)?;
    kwargs.set_item("tool_name", tool_name)?;
    kwargs.set_item("tool_call_id", tool_call_id)?;
    kwargs.set_item(
        "reserved_result_ids",
        PyList::new(py, &made.reserved_result_ids)?,
    )?;
    kwargs.set_item("replay", &made.replay)?;
    kwargs.set_item("repeat_safe", made.repeat_safe)?;
    match state {
        Some(state) => kwargs.set_item("state", state)?,
        None => kwargs.set_item("state", core::DISPATCHED)?,
    }
    kwargs.set_item("arguments_fingerprint", &made.arguments_fingerprint)?;
    py.get_type::<PyIntentRecord>().call((), Some(&kwargs))
}

// --- transitions ---------------------------------------------------------------

/// Apply a crate transition to the record's state (and what it settles),
/// writing back the fields it changed.
fn transition<'py>(
    intent: &Bound<'py, PyAny>,
    step: impl FnOnce(&mut IntentRecord),
) -> PyResult<Bound<'py, PyAny>> {
    let before = record_of(intent)?;
    let mut after = before.clone();
    let result_before = after.result.clone();
    step(&mut after);
    if after.state != before.state {
        intent.setattr("state", &after.state)?;
    }
    if after.outcome != before.outcome {
        intent.setattr("outcome", &after.outcome)?;
    }
    if after.result != result_before {
        intent.setattr("result", &after.result)?;
    }
    if after.pause_fingerprint != before.pause_fingerprint {
        intent.setattr("pause_fingerprint", &after.pause_fingerprint)?;
    }
    Ok(intent.clone())
}

/// The call is parked at a gate; dispatch has not begun.
#[pyfunction]
fn mark_pending_approval<'py>(intent: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    transition(intent, core::mark_pending_approval)
}

/// The tool is being invoked right now; the outcome is not yet known.
#[pyfunction]
fn mark_dispatched<'py>(intent: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    transition(intent, core::mark_dispatched)
}

/// The tool ran far enough to ask the user something.
#[pyfunction]
#[pyo3(signature = (intent, *, pause_payload=None))]
fn mark_paused_ask_user<'py>(
    py: Python<'py>,
    intent: &Bound<'py, PyAny>,
    pause_payload: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    if state_of(intent)? == core::SETTLED {
        return Ok(intent.clone());
    }
    let none = py.None().into_bound(py);
    let tool_name = field_text(intent, "tool_name")?;
    let seen = fingerprint(&tool_name, pause_payload.unwrap_or(&none))?;
    transition(intent, |record| {
        core::mark_paused_ask_user(record, |_| seen);
    })
}

/// The executor the call was handed to went away before it answered.
#[pyfunction]
fn mark_paused_external<'py>(intent: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    transition(intent, core::mark_paused_external)
}

#[pyfunction]
#[pyo3(signature = (intent, *, result))]
fn settle_intent<'py>(
    intent: &Bound<'py, PyAny>,
    result: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    // `intent.result = result`: the object as given.
    transition(intent, |record| core::settle_intent(record, String::new()))?;
    intent.setattr("result", result)?;
    Ok(intent.clone())
}

/// Close a record whose call may or may not have happened.
#[pyfunction]
fn settle_unknown<'py>(intent: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    transition(intent, core::settle_unknown)?;
    intent.setattr("result", intent.py().None())?;
    Ok(intent.clone())
}

/// What the model is told about a call whose outcome nobody recorded.
#[pyfunction]
fn unknown_outcome_text<'py>(
    intent: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    if intent.getattr("repeat_is_safe")?.is_truthy()? {
        rc.getattr("tool_result_unknown_outcome_repeatable_placeholder")
    } else {
        rc.getattr("tool_result_unknown_outcome_placeholder")
    }
}

/// Refuse a pause envelope that does not describe the recorded intent.
#[pyfunction]
#[pyo3(signature = (intent, *, tool_call_id, tool_name, arguments=None))]
fn assert_pause_matches(
    py: Python<'_>,
    intent: &Bound<'_, PyAny>,
    tool_call_id: &str,
    tool_name: &str,
    arguments: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let record = record_of(intent)?;
    // The arguments are digested only where the reference reaches the
    // comparison: the id and the name agree, and both sides have arguments.
    let reaches = record.tool_call_id == tool_call_id
        && record.tool_name == tool_name
        && !record.arguments_fingerprint.is_empty();
    let computed = match arguments.filter(|a| !a.is_none()) {
        Some(arguments) if reaches => Some(fingerprint(tool_name, arguments)?),
        _ => None,
    };
    let lazy = computed.map(|fp| move || fp.clone());
    let lazy_ref: Option<&dyn Fn() -> String> = lazy.as_ref().map(|f| f as &dyn Fn() -> String);
    let repr = |text: &str| protocore::prompts::value::str_repr(text);
    match core::assert_pause_matches(&record, tool_call_id, tool_name, lazy_ref, &repr) {
        Ok(()) => Ok(()),
        Err(mismatch) => {
            let class = facade_once!(py, MODULE, "IntentPauseMismatch")?;
            Err(PyErr::from_value(class.call1((mismatch.0,))?))
        }
    }
}

#[pyfunction]
fn find_intent<'py>(
    intents: &Bound<'py, PyAny>,
    tool_call_id: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    for item in intents.try_iter()? {
        let item = item?;
        if item.getattr("tool_call_id")?.eq(tool_call_id)? {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

/// Records left ``DISPATCHED`` with no result anywhere in history.
#[pyfunction]
#[pyo3(signature = (intents, *, resolved_tool_call_ids))]
fn orphaned_intents<'py>(
    py: Python<'py>,
    intents: &Bound<'py, PyAny>,
    resolved_tool_call_ids: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let resolved: HashSet<String> = resolved_tool_call_ids
        .try_iter()?
        .filter_map(|id| id.map(|id| id.extract::<String>().ok()).transpose())
        .collect::<PyResult<_>>()?;
    let out = PyList::empty(py);
    for item in intents.try_iter()? {
        let item = item?;
        let id = field_text(&item, "tool_call_id")?;
        if core::is_orphaned(&state_of(&item)?, &id, &resolved) {
            out.append(item)?;
        }
    }
    Ok(out)
}

/// Whether a call carrying this record may be handed to a tool.
#[pyfunction]
fn should_dispatch(intent: &Bound<'_, PyAny>) -> PyResult<bool> {
    if intent.is_none() {
        return Ok(core::should_dispatch(None));
    }
    let mut record = IntentRecord::new("", "", "", Vec::new(), "");
    record.state = state_of(intent)?;
    Ok(core::should_dispatch(Some(&record)))
}

#[pyfunction]
fn refuse_intent_when_disabled(enabled: &Bound<'_, PyAny>) -> PyResult<()> {
    core::refuse_intent_when_disabled(enabled.is_truthy()?)
        .map_err(|error| PyValueError::new_err(error.to_string()))
}

/// Install the hooks of an owner that keeps `IntentRecord`s elsewhere as
/// well (an engine's `open_intents`, `mutable::Hooks`); the first install
/// is the one kept.
#[allow(
    dead_code,
    reason = "installed by the engine area, which may land after this"
)]
pub(crate) fn install_record_hooks(hooks: crate::bind::contracts_stores::mutable::Hooks) {
    let _ = PyIntentRecord::hooks().set(hooks);
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyIntentRecord>()?;
    for (name, value) in [
        ("RESERVED", core::RESERVED),
        ("PENDING_APPROVAL", core::PENDING_APPROVAL),
        ("DISPATCHED", core::DISPATCHED),
        ("PAUSED_ASK_USER", core::PAUSED_ASK_USER),
        ("PAUSED_EXTERNAL", core::PAUSED_EXTERNAL),
        ("SETTLED", core::SETTLED),
    ] {
        ns.add(name, value)?;
    }
    let py = m.py();
    ns.add("_STATES", pyo3::types::PyFrozenSet::new(py, core::STATES)?)?;
    ns.add(
        "_OUTCOMES",
        pyo3::types::PyFrozenSet::new(py, core::OUTCOMES)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(fingerprint_private, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(fingerprint_arguments, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(named_tools, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(replay_policy_for, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(repeat_is_safe_for, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(commit_intent, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(mark_pending_approval, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(mark_dispatched, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(mark_paused_ask_user, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(mark_paused_external, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(settle_intent, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(settle_unknown, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(unknown_outcome_text, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(assert_pause_matches, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(find_intent, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(orphaned_intents, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(should_dispatch, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(refuse_intent_when_disabled, &ns)?,
    )?;
    Ok(())
}
