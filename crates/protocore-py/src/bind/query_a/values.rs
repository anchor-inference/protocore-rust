// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The constants, the two dataclasses and the functions of values (no
//! engine) of `protocore.runtime.query`: each over the crate's constant or
//! function the turn itself uses.

use std::collections::HashMap;

use protocore::contracts::turn_policy::{TurnCoordinate, TurnDirective};
use protocore::contracts::types::{Message, ToolResultBlock};
use protocore::runtime::query::{dispatch, helpers, policies, skills, stream, terminal};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyMapping, PyString, PyTuple};

use crate::compat::convert::{ToHost, facade_class};
use crate::native_dataclass;
use crate::types::contracts::types::shared_message;

use super::common::{MODULE, model, str_arg, turn_err};

native_dataclass!(
    PyBackgroundWakeOutcome,
    "_BackgroundWakeOutcome",
    "protocore.runtime.query"
);
native_dataclass!(
    PyToolSurfaceAdvert,
    "_ToolSurfaceAdvert",
    "protocore.runtime.query"
);

// `_MessageEnd`: a plain, mutable dataclass; the driver reads back what the
// end of a message wrote on it.
crate::bind::contracts_core::dataclass::mutable_dataclass!(
    PyMessageEnd, "_MessageEnd", "protocore.runtime.query", (dict);
    (0, max_messages, set_max_messages),
    (1, current_context, set_current_context),
    (2, leave, set_leave),
    (3, stream_cut, set_stream_cut),
);

/// `re.compile(source, flags)`.
fn pattern(py: Python<'_>, source: &str, ignore_case: bool) -> PyResult<Py<PyAny>> {
    let re = py.import("re")?;
    let flags = if ignore_case {
        re.getattr("IGNORECASE")?
    } else {
        0i64.into_pyobject(py)?.into_any()
    };
    Ok(re.call_method1("compile", (source, flags))?.unbind())
}

/// The module's `_logger` and the two compiled patterns, made when first
/// read (the facade's imports are in place by then).
pub(super) fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (MODULE,))?
                .unbind(),
        ),
        // `re.compile(r"<command-name>…</command-name>", re.IGNORECASE)`.
        "_COMMAND_NAME_PATTERN" => Some(pattern(py, skills::COMMAND_NAME_PATTERN_SOURCE, true)?),
        // `TurnCoordinate` members: made when first read, as the facade's
        // enum is not importable while the extension itself is loading.
        "_FINISH_SEAMS" => {
            let seams = policies::FINISH_SEAMS
                .iter()
                .map(|seam| seam.to_host(py))
                .collect::<PyResult<Vec<_>>>()?;
            Some(PyTuple::new(py, seams)?.into_any().unbind())
        }
        // `re.compile(r"\A…\Z")`.
        // The core's policy set (`core_policies`): made when first read,
        // over the facade's functions.
        "_CORE_TURN_POLICIES" => Some(super::core_policies::core_registry(py)?),
        "_FINALIZATION_REASON_TOKEN_RE" => Some(pattern(
            py,
            &format!(r"\A{}\Z", dispatch::FINALIZATION_REASON_TOKEN),
            false,
        )?),
        _ => None,
    })
}

/// `_answer_names_file(answer, path)`.
#[pyfunction]
fn _answer_names_file(answer: &Bound<'_, PyAny>, path: &Bound<'_, PyAny>) -> PyResult<bool> {
    let answer = str_arg(answer, "replace")?;
    let path = str_arg(path, "strip")?;
    Ok(terminal::answer_names_file(&answer, &path))
}

/// `_is_runtime_internal_metadata_key(key)`.
#[pyfunction]
fn _is_runtime_internal_metadata_key(key: &Bound<'_, PyAny>) -> PyResult<bool> {
    if key.eq(dispatch::TOOL_CALL_ID_METADATA_KEY)? {
        return Ok(true);
    }
    let key = str_arg(key, "startswith")?;
    Ok(dispatch::is_runtime_internal_metadata_key(&key))
}

/// `_circuit_breaker_corrective_text(tool_name)`: the f-string formats any
/// object with `str()`.
#[pyfunction]
fn _circuit_breaker_corrective_text(tool_name: &Bound<'_, PyAny>) -> PyResult<String> {
    let name = tool_name.str()?;
    Ok(dispatch::circuit_breaker_corrective_text(name.to_str()?))
}

/// `_content_block_visibility(kind, *, tool_interleaved, narration_prefix=False)`.
/// `kind is ProviderDeltaKind.thinking` and the two flags' truth decide.
#[pyfunction]
#[pyo3(signature = (kind, *, tool_interleaved, narration_prefix = None))]
fn _content_block_visibility(
    kind: &Bound<'_, PyAny>,
    tool_interleaved: &Bound<'_, PyAny>,
    narration_prefix: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    use protocore::contracts::llm::ProviderDeltaKind;
    let py = kind.py();
    let thinking =
        facade_class(py, "protocore.contracts.llm.ProviderDeltaKind")?.getattr("thinking")?;
    let kind = if kind.is(&thinking) {
        ProviderDeltaKind::Thinking
    } else {
        ProviderDeltaKind::Text
    };
    let visibility = stream::block_visibility(
        kind,
        tool_interleaved.is_truthy()?,
        narration_prefix
            .map(|n| n.is_truthy())
            .transpose()?
            .unwrap_or(false),
    );
    Ok(
        facade_class(py, "protocore.contracts.types.BlockVisibility")?
            .call1((visibility,))?
            .unbind(),
    )
}

/// `_lowered_header_budget(rc, prior_prompts)`.
#[pyfunction]
fn _lowered_header_budget(rc: &Bound<'_, PyAny>, prior_prompts: i64) -> PyResult<i64> {
    use crate::compat::convert::FromHost;
    let rc = protocore::contracts::runtime_constants::SharedLoopConstants::from_host(rc)?;
    Ok(terminal::lowered_header_budget(&rc, prior_prompts))
}

/// `_classified_failure_reason(exc)`: the adapter's verdict, read
/// duck-typed (`exc.classified.reason`, its `value` when it has one), or
/// `""`.
#[pyfunction]
fn _classified_failure_reason<'py>(exc: &Bound<'py, PyAny>) -> PyResult<String> {
    let py = exc.py();
    let builtins = py.import("builtins")?;
    let getattr = builtins.getattr("getattr")?;
    // `getattr(obj, name, None)`, `None` read as absent.
    let attr = |obj: &Bound<'py, PyAny>, name: &str| -> PyResult<Option<Bound<'py, PyAny>>> {
        let value = getattr.call1((obj, name, py.None()))?;
        Ok((!value.is_none()).then_some(value))
    };
    let Some(classified) = attr(exc, "classified")? else {
        return Ok(String::new());
    };
    let Some(reason) = attr(&classified, "reason")? else {
        return Ok(String::new());
    };
    let value = getattr.call1((&reason, "value", &reason))?;
    Ok(value.str()?.to_str()?.to_owned())
}

/// `_insert_tool_result_after_use(history, *, tool_call_id, content,
/// is_error, metadata=None)`: `history.insert` on the caller's list, so
/// every other message stays the object it was.
#[pyfunction]
#[pyo3(signature = (history, *, tool_call_id, content, is_error, metadata = None))]
fn _insert_tool_result_after_use(
    history: &Bound<'_, PyAny>,
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    metadata: Option<&Bound<'_, PyAny>>,
) -> PyResult<bool> {
    use crate::compat::convert::FromHost;
    let py = history.py();
    let messages = history
        .try_iter()?
        .map(|item| {
            let item = item?;
            match shared_message(&item) {
                Some(shared) => Ok(shared),
                None => Message::from_host(&item).map(std::sync::Arc::new),
            }
        })
        .collect::<PyResult<Vec<_>>>()?;
    let Some(index) = helpers::tool_use_position(messages.iter().map(|m| m.as_ref()), tool_call_id)
    else {
        return Ok(false);
    };
    // `dict(metadata or {})`.
    let metadata = match metadata {
        Some(m) if m.is_truthy()? => {
            let copied = PyDict::new(py);
            copied.call_method1("update", (m,))?;
            crate::types::pydantic::json_from_py(copied.as_any())?
                .as_object()
                .cloned()
                .unwrap_or_default()
        }
        _ => serde_json::Map::new(),
    };
    let message = helpers::tool_result_message(tool_call_id, content, is_error, metadata);
    history.call_method1("insert", (index + 1, message.to_host(py)?))?;
    Ok(true)
}

/// `_apply_context_transform(context, payload)`: the bundle rebuilt with
/// `dataclasses.replace` when a field changes, the same bundle otherwise.
#[pyfunction]
fn _apply_context_transform(
    context: &Bound<'_, PyAny>,
    payload: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = context.py();
    let sections = payload.call_method1("get", ("system_prompt_sections",))?;
    let language = payload.call_method1("get", ("active_language",))?;
    let sections = if sections.is_instance_of::<PyList>() || sections.is_instance_of::<PyTuple>() {
        sections
            .try_iter()?
            .map(|item| {
                let item = item?;
                item.cast::<PyString>()
                    .ok()
                    .map(|s| s.to_str().map(str::to_owned))
                    .transpose()
            })
            .collect::<PyResult<Option<Vec<String>>>>()?
    } else {
        None
    };
    let language = match language.cast::<PyString>() {
        Ok(s) => Some(s.to_str()?.to_owned()),
        Err(_) => None,
    };
    let sections_now: Vec<String> = context
        .getattr("system_prompt_sections")?
        .try_iter()?
        .map(|s| s?.extract())
        .collect::<PyResult<_>>()?;
    let language_now: String = context.getattr("active_language")?.extract()?;
    let (sections, language) = protocore::runtime::query::context_transform_updates(
        &sections_now,
        &language_now,
        sections,
        language,
    );
    if sections.is_none() && language.is_none() {
        return Ok(context.clone().unbind());
    }
    let updates = PyDict::new(py);
    if let Some(sections) = sections {
        updates.set_item("system_prompt_sections", PyTuple::new(py, sections)?)?;
    }
    if let Some(language) = language {
        updates.set_item("active_language", language)?;
    }
    Ok(py
        .import("dataclasses")?
        .getattr("replace")?
        .call((context,), Some(&updates))?
        .unbind())
}

/// `_finish_taken_over(turn)`: `end_turn` is a finish a policy took over;
/// `restart_turn` raises `UnsupportedTurnDirectiveError(turn.coordinate,
/// directive)`.
#[pyfunction]
fn _finish_taken_over(turn: &Bound<'_, PyAny>) -> PyResult<bool> {
    finish_taken_over_of(turn)
}

/// [`_finish_taken_over`] for the seams of this area.
pub(super) fn finish_taken_over_of(turn: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = turn.py();
    let directive = turn.getattr("outcome")?.getattr("directive")?;
    let directives = facade_class(py, "protocore.contracts.turn_policy.TurnDirective")?;
    let native = if directive.is(&directives.getattr("restart_turn")?) {
        TurnDirective::RestartTurn
    } else if directive.is(&directives.getattr("end_turn")?) {
        TurnDirective::EndTurn
    } else {
        TurnDirective::Proceed
    };
    match protocore::runtime::query::finish_taken_over(TurnCoordinate::TurnEnd, native) {
        Ok(taken) => Ok(taken),
        Err(_) => {
            let class = facade_class(
                py,
                "protocore.runtime.turn_policies.UnsupportedTurnDirectiveError",
            )?;
            Err(PyErr::from_value(
                class.call1((turn.getattr("coordinate")?, directive))?,
            ))
        }
    }
}

/// `_is_needs_work_refusal(block, terminal_tool, call_names)`.
#[pyfunction]
fn _is_needs_work_refusal(
    block: &Bound<'_, PyAny>,
    terminal_tool: &str,
    call_names: &Bound<'_, PyMapping>,
) -> PyResult<bool> {
    let block: ToolResultBlock = model(block)?;
    let names: HashMap<String, String> = call_names.extract()?;
    let names: HashMap<&str, &str> = names
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    Ok(terminal::is_needs_work_refusal(
        &block,
        terminal_tool,
        &names,
    ))
}

/// `_assert_pause_envelope_matches_intent(intent, buffered)`: raises
/// `IntentPauseMismatch` when a buffered `tool_call_pending` contradicts the
/// record.
#[pyfunction]
fn _assert_pause_envelope_matches_intent(
    intent: &Bound<'_, PyAny>,
    buffered: &Bound<'_, PyAny>,
) -> PyResult<()> {
    use crate::compat::convert::FromHost;
    let py = intent.py();
    let record = crate::bind::dispatch::intent_record_of(intent)?;
    let events = buffered
        .try_iter()?
        .map(|e| protocore::ports::contract::TurnEvent::from_host(&e?))
        .collect::<PyResult<Vec<_>>>()?;
    dispatch::assert_pause_envelope_matches_intent(&record, &events).map_err(|e| turn_err(py, e))
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = ns.py();
    ns.add(
        "_ANSWER_REFUSAL_KINDS",
        PyFrozenSet::new(py, terminal::ANSWER_REFUSAL_KINDS)?,
    )?;
    ns.add(
        "_FINALIZATION_REASON_MAX_LEN",
        dispatch::FINALIZATION_REASON_MAX_LEN,
    )?;
    ns.add(
        "_RUNTIME_INTERNAL_METADATA_PREFIX",
        dispatch::RUNTIME_INTERNAL_METADATA_PREFIX,
    )?;
    ns.add(
        "_TERMINAL_ANSWER_REFS_KEY",
        terminal::TERMINAL_ANSWER_REFS_KEYS[0],
    )?;
    ns.add(
        "_TERMINAL_ANSWER_REFS_LEGACY_ALIAS",
        terminal::TERMINAL_ANSWER_REFS_KEYS[1],
    )?;
    ns.add(
        "_TERMINAL_CANDIDATE_REVETO_FALLBACK",
        terminal::TERMINAL_CANDIDATE_REVETO_FALLBACK,
    )?;
    ns.add(
        "_TOOL_CALL_ID_METADATA_KEY",
        dispatch::TOOL_CALL_ID_METADATA_KEY,
    )?;
    ns.add_class::<PyBackgroundWakeOutcome>()?;
    // `slots=True`: the pin's class names its fields in `__slots__`.
    let slotted = PyBackgroundWakeOutcome::spec();
    if slotted.slots {
        let names: Vec<&str> = slotted.fields.iter().map(|f| f.name).collect();
        py.get_type::<PyBackgroundWakeOutcome>()
            .setattr("__slots__", PyTuple::new(py, names)?)?;
    }
    ns.add_class::<PyToolSurfaceAdvert>()?;
    ns.add_class::<PyMessageEnd>()?;
    for function in [
        wrap_pyfunction!(_answer_names_file, ns)?,
        wrap_pyfunction!(_is_runtime_internal_metadata_key, ns)?,
        wrap_pyfunction!(_circuit_breaker_corrective_text, ns)?,
        wrap_pyfunction!(_content_block_visibility, ns)?,
        wrap_pyfunction!(_lowered_header_budget, ns)?,
        wrap_pyfunction!(_classified_failure_reason, ns)?,
        wrap_pyfunction!(_insert_tool_result_after_use, ns)?,
        wrap_pyfunction!(_apply_context_transform, ns)?,
        wrap_pyfunction!(_finish_taken_over, ns)?,
        wrap_pyfunction!(_is_needs_work_refusal, ns)?,
        wrap_pyfunction!(_assert_pause_envelope_matches_intent, ns)?,
    ] {
        crate::bind::leaves::add_function(ns, MODULE, function)?;
    }
    Ok(())
}
