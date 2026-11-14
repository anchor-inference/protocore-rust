// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `RememberTool`, `RecallTool`, `ForgetTool`, `build_memory_tools` and the
//! helpers they share (`protocore.tools.memory`).
//!
//! The tools hold the host's objects (a store, a scanner, a write policy) and
//! read a `ToolContext`; all of them are Python objects, so the tools are
//! Python classes with native methods (`native_class.rs`), subclassable as
//! the pin's are. The rules are the crate's (`protocore::tools::memory`): the
//! allow-list, the strings of the extra fields that are scanned, the texts
//! the model reads. An `invoke` is a coroutine of steps (`script.rs`) that
//! awaits the store and the policy on the caller's event loop.

use std::collections::BTreeSet;

use protocore::tools::memory::{self as core, AllowlistValue};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PySet, PyString, PyTuple, PyType};

use super::ask_user::definition_from_schema;
use super::native_class::{ClassBody, MethodBody};
use super::script::{Cont, Next, Script};
use crate::bind::adapters::asyncdef::{AsyncMethod, Kind};
use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.tools.memory";
const MEMORY: &str = "protocore.contracts.memory";
const TOOLS: &str = "protocore.contracts.tools";
const TYPES: &str = "protocore.contracts.types";

type Obj = Py<PyAny>;

// ---- reading the context -----------------------------------------------------

fn read_metadata<'py>(context: &Bound<'py, PyAny>, key: &str) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(context.py(), TOOLS, "read_metadata")?.call1((context, key))
}

fn has_metadata(context: &Bound<'_, PyAny>, key: &str) -> PyResult<bool> {
    facade_attr(context.py(), TOOLS, "has_metadata")?
        .call1((context, key))?
        .is_truthy()
}

fn memory_attr<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, MEMORY, name)
}

/// `a or b`: `a` when it is truthy, otherwise `b`.
fn or_else<'py>(
    first: Bound<'py, PyAny>,
    second: impl FnOnce() -> PyResult<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    if first.is_truthy()? {
        Ok(first)
    } else {
        second()
    }
}

fn text_of(value: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(value.str()?.to_string())
}

/// `ToolResult(tool_call_id=…, content=…, [is_error=True], [metadata=…])`.
fn tool_result<'py>(
    py: Python<'py>,
    call_id: &str,
    content: impl IntoPyObject<'py>,
    is_error: bool,
    metadata: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("tool_call_id", call_id)?;
    kwargs.set_item("content", content)?;
    if is_error {
        kwargs.set_item("is_error", true)?;
    }
    if let Some(metadata) = metadata {
        kwargs.set_item("metadata", metadata)?;
    }
    facade_attr(py, TYPES, "ToolResult")?.call((), Some(&kwargs))
}

// ---- the helpers of the module -----------------------------------------------

/// `_memory_disabled(context)`: only an explicit `False` disables.
#[pyfunction]
fn _memory_disabled(context: &Bound<'_, PyAny>) -> PyResult<bool> {
    if !has_metadata(context, core::MEMORY_ENABLED_CONTEXT_KEY)? {
        return Ok(false);
    }
    let value = read_metadata(context, core::MEMORY_ENABLED_CONTEXT_KEY)?;
    Ok(value.is(PyBool::new(context.py(), false)))
}

/// `float(raw)` / `int(raw)`, or `None` for what they refuse.
fn coerce<'py>(
    py: Python<'py>,
    builtin: &str,
    raw: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    match py.import("builtins")?.getattr(builtin)?.call1((raw,)) {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error.is_instance_of::<PyTypeError>(py)
                || error.is_instance_of::<PyValueError>(py) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// `_resolved_similarity_threshold(context)`.
#[pyfunction]
fn _resolved_similarity_threshold<'py>(
    context: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let raw = read_metadata(context, core::MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY)?;
    if raw.is_none() {
        return Ok(None);
    }
    coerce(context.py(), "float", &raw)
}

/// `_resolved_max_records_per_scope(context)`.
#[pyfunction]
fn _resolved_max_records_per_scope<'py>(
    context: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let raw = read_metadata(context, core::MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY)?;
    if raw.is_none() {
        return Ok(None);
    }
    coerce(context.py(), "int", &raw)
}

fn allowed_values(context: &Bound<'_, PyAny>) -> PyResult<Option<BTreeSet<String>>> {
    let raw = read_metadata(context, core::MEMORY_ALLOWED_SCOPES_CONTEXT_KEY)?;
    let value = if raw.is_none() {
        AllowlistValue::Absent
    } else if raw.is_instance_of::<PyString>() {
        AllowlistValue::Text(raw.extract()?)
    } else if raw.is_instance_of::<PyList>()
        || raw.is_instance_of::<PyTuple>()
        || raw.is_instance_of::<PySet>()
    {
        AllowlistValue::Items(
            raw.try_iter()?
                .map(|item| text_of(&item?))
                .collect::<PyResult<_>>()?,
        )
    } else {
        AllowlistValue::Other
    };
    Ok(core::allowed_scope_values(&value))
}

/// `_allowed_scope_values(context)`: a `set` of scope values, or `None` for
/// no restriction.
#[pyfunction]
fn _allowed_scope_values<'py>(context: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PySet>>> {
    allowed_values(context)?
        .map(|values| PySet::new(context.py(), values))
        .transpose()
}

/// `_injected_scope_key(context, scope)`.
#[pyfunction]
fn _injected_scope_key<'py>(
    context: &Bound<'py, PyAny>,
    scope: &Bound<'py, PyAny>,
) -> PyResult<Option<String>> {
    let keys = read_metadata(context, core::MEMORY_SCOPE_KEYS_CONTEXT_KEY)?;
    let Ok(keys) = keys.cast_into::<PyDict>() else {
        return Ok(None);
    };
    let value = match keys.get_item(scope.getattr("value")?)? {
        Some(value) => value,
        None => return Ok(None),
    };
    if value.is_truthy()? {
        Ok(Some(text_of(&value)?))
    } else {
        Ok(None)
    }
}

fn resolve_scope<'py>(
    context: &Bound<'py, PyAny>,
    requested_scope: &Bound<'py, PyAny>,
    requested_scope_key: &Bound<'py, PyAny>,
) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
    let py = context.py();
    let scope_class = memory_attr(py, "MemoryScope")?;
    let scope_str = or_else(requested_scope.clone(), || {
        or_else(
            read_metadata(context, core::MEMORY_SCOPE_CONTEXT_KEY)?,
            || scope_class.getattr("session")?.getattr("value"),
        )
    })?;
    let scope = match scope_class.call1((&scope_str,)) {
        Ok(scope) => scope,
        Err(error) if error.is_instance_of::<PyValueError>(py) => {
            let valid = scope_class
                .try_iter()?
                .map(|member| text_of(&member?.getattr("value")?))
                .collect::<PyResult<Vec<_>>>()?;
            let wrapped = PyValueError::new_err(core::unknown_scope_text(
                &scope_str.repr()?.to_string(),
                &valid,
            ));
            wrapped.set_cause(py, Some(error));
            return Err(wrapped);
        }
        Err(error) => return Err(error),
    };
    let scope_value = text_of(&scope.getattr("value")?)?;
    if let Some(allowed) = allowed_values(context)?
        && !allowed.contains(&scope_value)
    {
        return Err(PyValueError::new_err(core::scope_not_permitted_text(
            &scope_value,
            &allowed,
        )));
    }
    if scope.is(&scope_class.getattr("global_")?) {
        return Ok((scope, PyString::new(py, "").into_any()));
    }
    let default_scope = read_metadata(context, core::MEMORY_SCOPE_CONTEXT_KEY)?;
    let default_scope_key = if default_scope.is_truthy()? && text_of(&default_scope)? == scope_value
    {
        Some(read_metadata(context, core::MEMORY_SCOPE_KEY_CONTEXT_KEY)?)
    } else {
        None
    };
    let injected = || -> PyResult<Bound<'py, PyAny>> {
        Ok(match _injected_scope_key(context, &scope)? {
            Some(key) => PyString::new(py, &key).into_any(),
            None => py.None().into_bound(py),
        })
    };
    let key = or_else(requested_scope_key.clone(), || {
        or_else(injected()?, || {
            or_else(
                default_scope_key.unwrap_or_else(|| py.None().into_bound(py)),
                || {
                    if scope.is(&scope_class.getattr("session")?) {
                        context.getattr("session_id")
                    } else {
                        Ok(PyString::new(py, "").into_any())
                    }
                },
            )
        })
    })?;
    if !key.is_truthy()? {
        return Err(PyValueError::new_err(core::scope_key_required_text(
            &scope_value,
        )));
    }
    Ok((scope, key))
}

/// `_resolve_scope(context, requested_scope, requested_scope_key)`.
#[pyfunction]
fn _resolve_scope<'py>(
    context: &Bound<'py, PyAny>,
    requested_scope: &Bound<'py, PyAny>,
    requested_scope_key: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let (scope, key) = resolve_scope(context, requested_scope, requested_scope_key)?;
    PyTuple::new(context.py(), [scope, key])
}

fn ambient_scope_keys<'py>(context: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyDict>> {
    let py = context.py();
    let scope_class = memory_attr(py, "MemoryScope")?;
    let keys = PyDict::new(py);
    keys.set_item(
        scope_class.getattr("session")?,
        context.getattr("session_id")?,
    )?;
    let raw_map = read_metadata(context, core::MEMORY_SCOPE_KEYS_CONTEXT_KEY)?;
    if let Ok(raw_map) = raw_map.cast_into::<PyDict>() {
        for (scope_value, scope_key) in raw_map.iter() {
            if !scope_key.is_truthy()? {
                continue;
            }
            match scope_class.call1((text_of(&scope_value)?,)) {
                Ok(scope) => keys.set_item(scope, text_of(&scope_key)?)?,
                Err(error) if error.is_instance_of::<PyValueError>(py) => continue,
                Err(error) => return Err(error),
            }
        }
    }
    let scope_str = read_metadata(context, core::MEMORY_SCOPE_CONTEXT_KEY)?;
    let scope_key = read_metadata(context, core::MEMORY_SCOPE_KEY_CONTEXT_KEY)?;
    if scope_str.is_truthy()? && scope_key.is_truthy()? {
        match scope_class.call1((text_of(&scope_str)?,)) {
            Ok(scope) => keys.set_item(scope, text_of(&scope_key)?)?,
            Err(error) if error.is_instance_of::<PyValueError>(py) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(keys)
}

/// `_ambient_scope_keys(context)`.
#[pyfunction]
fn _ambient_scope_keys<'py>(context: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyDict>> {
    ambient_scope_keys(context)
}

fn allowed_recall_scopes<'py>(context: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyList>>> {
    let py = context.py();
    let Some(allowed) = allowed_values(context)? else {
        return Ok(None);
    };
    let resolvable = ambient_scope_keys(context)?;
    let global = memory_attr(py, "MemoryScope")?.getattr("global_")?;
    let clipped = PyList::empty(py);
    for scope in memory_attr(py, "DEFAULT_RECALL_SCOPES")?.try_iter()? {
        let scope = scope?;
        if !allowed.contains(&text_of(&scope.getattr("value")?)?) {
            continue;
        }
        if scope.is(&global) || resolvable.contains(&scope)? {
            clipped.append(scope)?;
        }
    }
    Ok(Some(clipped))
}

/// `_allowed_recall_scopes(context)`.
#[pyfunction]
fn _allowed_recall_scopes<'py>(
    context: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyList>>> {
    allowed_recall_scopes(context)
}

/// `_memory_disabled_error(call_id)`.
#[pyfunction]
fn _memory_disabled_error<'py>(py: Python<'py>, call_id: &str) -> PyResult<Bound<'py, PyAny>> {
    tool_result(py, call_id, core::MEMORY_DISABLED_TEXT, true, None)
}

/// `_blocked_write_error(call_id, threat)`.
#[pyfunction]
fn _blocked_write_error<'py>(
    py: Python<'py>,
    call_id: &str,
    threat: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    tool_result(
        py,
        call_id,
        core::blocked_write_text(&text_of(threat)?),
        true,
        None,
    )
}

/// `memory_provenance(context, *, source_kind="agent")`.
#[pyfunction]
#[pyo3(signature = (context, *, source_kind="agent"))]
fn memory_provenance<'py>(
    context: &Bound<'py, PyAny>,
    source_kind: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let py = context.py();
    let evidence = context.getattr("evidence")?;
    let origin = if evidence.is_none() {
        py.None().into_bound(py)
    } else {
        evidence.getattr("origin")?
    };
    let mut root_run_id = if origin.is_none() {
        py.None().into_bound(py)
    } else {
        origin.getattr("root_run_id")?
    };
    if root_run_id.is_none() {
        let run_state = context.getattr("run_state")?;
        if !run_state.is_none() {
            root_run_id = run_state.getattr("root_run_id")?;
        }
    }
    let raw_call_id = read_metadata(context, core::TOOL_CALL_ID_CONTEXT_KEY)?;
    let session_id = context.getattr("session_id")?;
    let session_id = if session_id.is_truthy()? {
        session_id
    } else {
        py.None().into_bound(py)
    };
    let datetime = py.import("datetime")?;
    let observed_at = datetime
        .getattr("datetime")?
        .call_method1("now", (datetime.getattr("UTC")?,))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("source_kind", source_kind)?;
    kwargs.set_item("run_id", context.getattr("run_id")?)?;
    kwargs.set_item("root_run_id", root_run_id)?;
    kwargs.set_item("session_id", session_id)?;
    kwargs.set_item(
        "subagent_id",
        if origin.is_none() {
            py.None().into_bound(py)
        } else {
            origin.getattr("subagent_id")?
        },
    )?;
    kwargs.set_item(
        "tool_call_id",
        if raw_call_id.is_truthy()? {
            PyString::new(py, &text_of(&raw_call_id)?).into_any()
        } else {
            py.None().into_bound(py)
        },
    )?;
    kwargs.set_item("observed_at", observed_at)?;
    memory_attr(py, "MemoryProvenance")?.call((), Some(&kwargs))
}

/// `_accepts_keyword(func, name)`.
#[pyfunction]
fn _accepts_keyword(func: &Bound<'_, PyAny>, name: &str) -> PyResult<bool> {
    let py = func.py();
    let inspect = py.import("inspect")?;
    let parameters = match inspect.call_method1("signature", (func,)) {
        Ok(signature) => signature.getattr("parameters")?.call_method0("values")?,
        Err(error)
            if error.is_instance_of::<PyTypeError>(py)
                || error.is_instance_of::<PyValueError>(py) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let kinds = inspect.getattr("Parameter")?;
    let var_keyword = kinds.getattr("VAR_KEYWORD")?;
    let positional_only = kinds.getattr("POSITIONAL_ONLY")?;
    for parameter in parameters.try_iter()? {
        let parameter = parameter?;
        let kind = parameter.getattr("kind")?;
        if kind.is(&var_keyword) {
            return Ok(true);
        }
        if text_of(&parameter.getattr("name")?)? == name && !kind.is(&positional_only) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn call_id_of(context: &Bound<'_, PyAny>) -> PyResult<String> {
    let raw = read_metadata(context, core::TOOL_CALL_ID_CONTEXT_KEY)?;
    if raw.is_truthy()? {
        text_of(&raw)
    } else {
        text_of(&context.getattr("run_id")?)
    }
}

/// `_call_id(context)`.
#[pyfunction]
fn _call_id(context: &Bound<'_, PyAny>) -> PyResult<String> {
    call_id_of(context)
}

/// `_non_fatal_error(call_id, message)`.
#[pyfunction]
fn _non_fatal_error<'py>(
    py: Python<'py>,
    call_id: &str,
    message: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    tool_result(py, call_id, message, true, None)
}

/// `_definition_from_model(name, description, model)`.
#[pyfunction]
fn _definition_from_model<'py>(
    name: &Bound<'py, PyAny>,
    description: &Bound<'py, PyAny>,
    model: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let raw = model.call_method0("model_json_schema")?;
    definition_from_schema(name.py(), name, description, &raw)
}

// ---- the tools -----------------------------------------------------------------

/// The arguments of `__init__(self, store, *, ...)`, matched as Python does.
struct InitArgs<'py> {
    store: Bound<'py, PyAny>,
    keywords: Vec<Option<Bound<'py, PyAny>>>,
}

fn parse_init<'py>(
    class: &str,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
    names: &[&str],
) -> PyResult<InitArgs<'py>> {
    // `__init__(self, store, *, <names>)`, each keyword with its default.
    let mut signature = String::from("self, store");
    if !names.is_empty() {
        signature.push_str(", *");
        for name in names {
            signature.push_str(", ");
            signature.push_str(name);
            signature.push_str("=None");
        }
    }
    crate::types::interpreter::check_method_call(
        args.py(),
        &format!("{class}.__init__"),
        &signature,
        args,
        kwargs,
    )?;
    if args.len() > 1 {
        return Err(PyTypeError::new_err(format!(
            "{class}.__init__() takes 2 positional arguments but {} were given",
            args.len() + 1
        )));
    }
    let mut store = args.iter().next();
    let mut keywords: Vec<Option<Bound<'py, PyAny>>> = vec![None; names.len()];
    if let Some(kwargs) = kwargs {
        for (key, value) in kwargs.iter() {
            let key: String = key.extract()?;
            if key == "store" {
                if store.is_some() {
                    return Err(PyTypeError::new_err(format!(
                        "{class}.__init__() got multiple values for argument 'store'"
                    )));
                }
                store = Some(value);
            } else if let Some(position) = names.iter().position(|name| *name == key) {
                keywords[position] = Some(value);
            } else {
                return Err(crate::types::interpreter::unexpected_keyword(
                    args.py(),
                    &format!("{class}.__init__"),
                    ["self", "store"].into_iter().chain(names.iter().copied()),
                    &key,
                ));
            }
        }
    }
    let store = store.ok_or_else(|| {
        PyTypeError::new_err(format!(
            "{class}.__init__() missing 1 required positional argument: 'store'"
        ))
    })?;
    Ok(InitArgs { store, keywords })
}

fn none(py: Python<'_>) -> Obj {
    py.None()
}

fn is_subclass_of(candidate: &Bound<'_, PyAny>, base: &Bound<'_, PyAny>) -> PyResult<bool> {
    match candidate.cast::<PyType>() {
        Ok(class) => class.is_subclass(base),
        Err(_) => Ok(false),
    }
}

fn remember_init<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let parsed = parse_init(
        "RememberTool",
        args,
        kwargs,
        &[
            "scanner",
            "record_provenance",
            "provenance_source",
            "input_model",
            "write_policy",
        ],
    )?;
    let [
        scanner,
        record_provenance,
        provenance_source,
        input_model,
        write_policy,
    ] = <[_; 5]>::try_from(parsed.keywords).map_err(|_| PyTypeError::new_err("arguments"))?;
    let base = facade_attr(py, MODULE, "RememberInput")?;
    let input_model = input_model.unwrap_or_else(|| base.clone());
    if !is_subclass_of(&input_model, &base)? {
        return Err(PyTypeError::new_err(
            "input_model must be RememberInput or a subclass of it",
        ));
    }
    let record_provenance =
        record_provenance.unwrap_or_else(|| PyBool::new(py, false).to_owned().into_any());
    if record_provenance.is_truthy()?
        && !_accepts_keyword(&parsed.store.getattr("write")?, "provenance")?
    {
        return Err(PyTypeError::new_err(format!(
            "{}.write does not accept 'provenance'; record_provenance needs an IProvenanceMemory store",
            parsed.store.get_type().name()?
        )));
    }
    slf.setattr("_store", &parsed.store)?;
    slf.setattr("_scanner", scanner.map_or_else(|| none(py), Bound::unbind))?;
    slf.setattr("_record_provenance", record_provenance)?;
    slf.setattr(
        "_provenance_source",
        provenance_source.unwrap_or_else(|| PyString::new(py, "agent").into_any()),
    )?;
    slf.setattr("_input_model", input_model)?;
    slf.setattr(
        "_write_policy",
        write_policy.map_or_else(|| none(py), Bound::unbind),
    )?;
    Ok(none(py))
}

fn recall_init<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let parsed = parse_init("RecallTool", args, kwargs, &["scanner", "input_model"])?;
    let [scanner, input_model] =
        <[_; 2]>::try_from(parsed.keywords).map_err(|_| PyTypeError::new_err("arguments"))?;
    let base = facade_attr(py, MODULE, "RecallInput")?;
    let input_model = input_model.unwrap_or_else(|| base.clone());
    if !is_subclass_of(&input_model, &base)? {
        return Err(PyTypeError::new_err(
            "input_model must be RecallInput or a subclass of it",
        ));
    }
    slf.setattr("_store", &parsed.store)?;
    slf.setattr("_scanner", scanner.map_or_else(|| none(py), Bound::unbind))?;
    slf.setattr("_input_model", input_model)?;
    Ok(none(py))
}

fn forget_init<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let parsed = parse_init("ForgetTool", args, kwargs, &[])?;
    slf.setattr("_store", &parsed.store)?;
    Ok(none(slf.py()))
}

fn tool_name<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    Ok(slf.getattr("name_")?.unbind())
}

fn definition<'py>(slf: &Bound<'py, PyAny>, model: &Bound<'py, PyAny>) -> PyResult<Obj> {
    Ok(
        _definition_from_model(&slf.getattr("name_")?, &slf.getattr("description_")?, model)?
            .unbind(),
    )
}

fn remember_definition<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    definition(slf, &slf.getattr("_input_model")?)
}

fn recall_definition<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    definition(slf, &slf.getattr("_input_model")?)
}

fn forget_definition<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    definition(slf, &forget_input(slf.py())?)
}

fn forget_input(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    facade_attr(py, MODULE, "ForgetInput")
}

fn records_provenance<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    Ok(slf.getattr("_record_provenance")?.unbind())
}

fn write_policy<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    Ok(slf.getattr("_write_policy")?.unbind())
}

/// The positional arguments of a method, as many as it names.
fn positional<'py, const N: usize>(
    method: &str,
    args: &Bound<'py, PyTuple>,
) -> PyResult<[Bound<'py, PyAny>; N]> {
    if args.len() != N {
        return Err(PyTypeError::new_err(format!(
            "{method}() takes {} positional arguments but {} were given",
            N + 1,
            args.len() + 1
        )));
    }
    let items: Vec<_> = args.iter().collect();
    <[_; N]>::try_from(items).map_err(|_| PyTypeError::new_err("arguments"))
}

/// `RememberTool.describe_write(result, scope)`.
fn describe_write<'py>(
    _slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = args.py();
    let [result, scope] = positional("RememberTool.describe_write", args)?;
    let record = result.getattr("record")?;
    let line = core::describe_write(
        &text_of(&result.getattr("decision")?.getattr("value")?)?,
        &text_of(&record.getattr("id")?)?,
        &text_of(&scope.getattr("value")?)?,
        &text_of(&record.getattr("kind")?)?,
    );
    Ok(PyString::new(py, &line).into_any().unbind())
}

/// `RecallTool.search_filters(payload)`.
fn search_filters<'py>(
    _slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let _ = positional::<1>("RecallTool.search_filters", args)?;
    Ok(PyDict::new(args.py()).into_any().unbind())
}

/// `RecallTool.screen_recalled(value)`.
fn screen_recalled<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let [value] = positional("RecallTool.screen_recalled", args)?;
    let scanner = slf.getattr("_scanner")?;
    if scanner.is_none() {
        return Ok(value.unbind());
    }
    let threat = scanner.call_method1("scan", (&value,))?;
    if threat.is_truthy()? {
        let kwargs = PyDict::new(py);
        kwargs.set_item("reason", threat)?;
        return Ok(memory_attr(py, "blocked_memory_placeholder")?
            .call((value,), Some(&kwargs))?
            .unbind());
    }
    Ok(value.unbind())
}

/// `RecallTool.render_hit(index, hit)`.
fn render_hit<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let [index, hit] = positional("RecallTool.render_hit", args)?;
    let record = hit.getattr("record")?;
    let kind = slf.call_method1("screen_recalled", (record.getattr("kind")?,))?;
    let text = slf.call_method1("screen_recalled", (record.getattr("text")?,))?;
    let line = format!(
        "[{}] id={} ({}/{}) {}",
        text_of(&index)?,
        text_of(&record.getattr("id")?)?,
        text_of(&record.getattr("scope")?.getattr("value")?)?,
        text_of(&kind)?,
        text_of(&text)?,
    );
    Ok(PyString::new(py, &line).into_any().unbind())
}

fn safe_recall<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    method: &str,
) -> PyResult<Obj> {
    let [value] = positional(method, args)?;
    Ok(slf.call_method1("screen_recalled", (value,))?.unbind())
}

fn safe_recall_text<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    safe_recall(slf, args, "RecallTool._safe_recall_text")
}

fn safe_recall_kind<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    safe_recall(slf, args, "RecallTool._safe_recall_kind")
}

// ---- the invocations -------------------------------------------------------------

fn unavailable(py: Python<'_>, error: &PyErr) -> PyResult<bool> {
    Ok(error.matches(py, memory_attr(py, "MemoryStoreUnavailableError")?)?)
}

/// What a step does with a store call that ended: its error to the model
/// when the store was unavailable, any other error as it is.
fn store_outcome(
    py: Python<'_>,
    call_id: &str,
    outcome: PyResult<Obj>,
) -> PyResult<Result<Obj, Obj>> {
    match outcome {
        Ok(value) => Ok(Ok(value)),
        Err(error) if unavailable(py, &error)? => {
            let message = format!("memory unavailable: {}", error.value(py).str()?);
            Ok(Err(tool_result(py, call_id, message, true, None)?.unbind()))
        }
        Err(error) => Err(error),
    }
}

fn argument<'py>(arguments: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    arguments
        .get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("invoke() missing the argument '{name}'")))
}

/// State a `Remember` call carries from one step to the next.
struct Remember {
    tool: Obj,
    context: Obj,
    payload: Obj,
    scope: Obj,
    scope_key: Obj,
    provenance: Obj,
    call_id: String,
}

fn remember_invoke(instance: &Bound<'_, PyAny>, arguments: &Bound<'_, PyDict>) -> PyResult<Obj> {
    let py = instance.py();
    let tool = instance.clone().unbind();
    let context = argument(arguments, "context")?.unbind();
    let given = argument(arguments, "arguments")?.unbind();
    Script::coroutine(py, "RememberTool.invoke", move |py| {
        remember_start(py, tool, context, given)
    })
}

fn remember_start(py: Python<'_>, tool: Obj, context: Obj, given: Obj) -> PyResult<Next> {
    let tool_ref = tool.bind(py);
    let ctx = context.bind(py);
    let payload = tool_ref
        .getattr("_input_model")?
        .call_method1("model_validate", (given.bind(py),))?;
    let call_id = call_id_of(ctx)?;
    if _memory_disabled(ctx)? {
        return Ok(Next::Done(_memory_disabled_error(py, &call_id)?.unbind()));
    }
    let base_fields = facade_attr(py, MODULE, "RememberInput")?.getattr("model_fields")?;
    let extra_names = PySet::empty(py)?;
    for name in payload.get_type().getattr("model_fields")?.try_iter()? {
        let name = name?;
        if !base_fields.contains(&name)? {
            extra_names.add(name)?;
        }
    }
    let extra: Bound<'_, PyAny> = if !extra_names.is_empty() {
        let kwargs = PyDict::new(py);
        kwargs.set_item("include", &extra_names)?;
        payload.call_method("model_dump", (), Some(&kwargs))?
    } else {
        PyDict::new(py).into_any()
    };
    let scanner = tool_ref.getattr("_scanner")?;
    if !scanner.is_none() {
        let mut candidates = vec![payload.getattr("text")?, payload.getattr("kind")?];
        let found = facade_attr(py, MODULE, "_scannable_strings")?.call1((&extra,))?;
        for item in found.try_iter()? {
            candidates.push(item?);
        }
        for value in candidates {
            let threat = scanner.call_method1("scan", (value,))?;
            if threat.is_truthy()? {
                return Ok(Next::Done(
                    _blocked_write_error(py, &call_id, &threat)?.unbind(),
                ));
            }
        }
    }
    let (scope, scope_key) = resolve_scope(
        ctx,
        &payload.getattr("scope")?,
        &payload.getattr("scope_key")?,
    )?;
    let provenance = if tool_ref.getattr("_record_provenance")?.is_truthy()? {
        let kwargs = PyDict::new(py);
        kwargs.set_item("source_kind", tool_ref.getattr("_provenance_source")?)?;
        facade_attr(py, MODULE, "memory_provenance")?.call((ctx,), Some(&kwargs))?
    } else {
        py.None().into_bound(py)
    };
    let state = Remember {
        tool: tool.clone_ref(py),
        context: context.clone_ref(py),
        payload: payload.clone().unbind(),
        scope: scope.unbind(),
        scope_key: scope_key.unbind(),
        provenance: provenance.clone().unbind(),
        call_id,
    };
    let policy = tool_ref.getattr("_write_policy")?;
    if policy.is_none() {
        let verdict = memory_attr(py, "MemoryWriteVerdict")?.call0()?;
        return remember_write(py, state, verdict.unbind());
    }
    let kind_given = payload.getattr("model_fields_set")?.contains("kind")?;
    let request = {
        let kwargs = PyDict::new(py);
        kwargs.set_item("tenant_id", ctx.getattr("tenant_id")?)?;
        kwargs.set_item("scope", state.scope.bind(py))?;
        kwargs.set_item("scope_key", state.scope_key.bind(py))?;
        kwargs.set_item("text", payload.getattr("text")?)?;
        kwargs.set_item("kind", payload.getattr("kind")?)?;
        kwargs.set_item("kind_given", kind_given)?;
        kwargs.set_item("extra", &extra)?;
        kwargs.set_item("provenance", &provenance)?;
        memory_attr(py, "MemoryWriteRequest")?.call((), Some(&kwargs))?
    };
    let review = policy.call_method1("review", (request,)).map(Bound::unbind);
    let cont: Cont = Box::new(move |py, verdict| {
        let verdict = verdict?;
        let bound = verdict.bind(py);
        if bound.getattr("refused")?.is_truthy()? {
            let metadata = py
                .get_type::<PyDict>()
                .call1((bound.getattr("result_metadata")?,))?;
            return Ok(Next::Done(
                tool_result(
                    py,
                    &state.call_id,
                    bound.getattr("message")?,
                    true,
                    Some(metadata),
                )?
                .unbind(),
            ));
        }
        remember_write(py, state, verdict)
    });
    Ok(Next::Await(review, cont))
}

fn remember_write(py: Python<'_>, state: Remember, verdict: Obj) -> PyResult<Next> {
    let ctx = state.context.bind(py);
    let verdict_ref = verdict.bind(py);
    let payload = state.payload.bind(py);
    let tool = state.tool.bind(py);
    let call = || -> PyResult<Obj> {
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "kind",
            or_else(verdict_ref.getattr("kind")?, || payload.getattr("kind"))?,
        )?;
        let or_none = |value: Bound<'_, PyAny>| -> PyResult<Obj> {
            Ok(if value.is_truthy()? {
                value.unbind()
            } else {
                py.None()
            })
        };
        kwargs.set_item("metadata", or_none(verdict_ref.getattr("metadata")?)?)?;
        kwargs.set_item("source_refs", or_none(verdict_ref.getattr("source_refs")?)?)?;
        let salience = verdict_ref.getattr("salience")?;
        kwargs.set_item(
            "salience",
            if salience.is_none() {
                0.0_f64.into_pyobject(py)?.into_any()
            } else {
                salience
            },
        )?;
        kwargs.set_item("similarity_threshold", _resolved_similarity_threshold(ctx)?)?;
        kwargs.set_item(
            "max_records_per_scope",
            _resolved_max_records_per_scope(ctx)?,
        )?;
        if !state.provenance.bind(py).is_none() {
            kwargs.set_item("provenance", state.provenance.bind(py))?;
        }
        Ok(tool
            .getattr("_store")?
            .call_method(
                "write",
                (
                    ctx.getattr("tenant_id")?,
                    state.scope.bind(py),
                    state.scope_key.bind(py),
                    payload.getattr("text")?,
                ),
                Some(&kwargs),
            )?
            .unbind())
    };
    let awaited = call();
    let cont: Cont = Box::new(move |py, outcome| {
        let result = match store_outcome(py, &state.call_id, outcome)? {
            Ok(result) => result,
            Err(error) => return Ok(Next::Done(error)),
        };
        let result = result.bind(py);
        let tool = state.tool.bind(py);
        let record = result.getattr("record")?;
        let scope = state.scope.bind(py);
        let metadata = PyDict::new(py);
        metadata.call_method1("update", (verdict.bind(py).getattr("result_metadata")?,))?;
        metadata.set_item("memory_id", record.getattr("id")?)?;
        metadata.set_item("decision", result.getattr("decision")?.getattr("value")?)?;
        metadata.set_item("scope", scope.getattr("value")?)?;
        metadata.set_item("scope_key", state.scope_key.bind(py))?;
        metadata.set_item("version", record.getattr("version")?)?;
        metadata.set_item("kind", record.getattr("kind")?)?;
        let provenance = record.getattr("provenance")?;
        if !provenance.is_none() {
            let kwargs = PyDict::new(py);
            kwargs.set_item("mode", "json")?;
            metadata.set_item(
                "provenance",
                provenance.call_method("model_dump", (), Some(&kwargs))?,
            )?;
        }
        let content = tool.call_method1("describe_write", (result, scope))?;
        Ok(Next::Done(
            tool_result(
                py,
                &state.call_id,
                content,
                false,
                Some(metadata.into_any()),
            )?
            .unbind(),
        ))
    });
    Ok(Next::Await(awaited, cont))
}

fn recall_invoke(instance: &Bound<'_, PyAny>, arguments: &Bound<'_, PyDict>) -> PyResult<Obj> {
    let py = instance.py();
    let tool = instance.clone().unbind();
    let context = argument(arguments, "context")?.unbind();
    let given = argument(arguments, "arguments")?.unbind();
    Script::coroutine(py, "RecallTool.invoke", move |py| {
        recall_start(py, tool, context, given)
    })
}

fn no_matches(py: Python<'_>, call_id: &str) -> PyResult<Next> {
    let metadata = PyDict::new(py);
    metadata.set_item("count", 0)?;
    Ok(Next::Done(
        tool_result(
            py,
            call_id,
            core::NO_MATCHING_MEMORIES_TEXT,
            false,
            Some(metadata.into_any()),
        )?
        .unbind(),
    ))
}

fn recall_start(py: Python<'_>, tool: Obj, context: Obj, given: Obj) -> PyResult<Next> {
    let tool_ref = tool.bind(py);
    let ctx = context.bind(py);
    let payload = tool_ref
        .getattr("_input_model")?
        .call_method1("model_validate", (given.bind(py),))?;
    let call_id = call_id_of(ctx)?;
    if _memory_disabled(ctx)? {
        return Ok(Next::Done(_memory_disabled_error(py, &call_id)?.unbind()));
    }
    let kind = payload.getattr("kind")?;
    let kinds: Bound<'_, PyAny> = if kind.is_truthy()? {
        PyList::new(py, [kind])?.into_any()
    } else {
        py.None().into_bound(py)
    };
    let filters = tool_ref.call_method1("search_filters", (&payload,))?;
    let kwargs = PyDict::new(py);
    let (scopes, scope_keys): (Bound<'_, PyAny>, Bound<'_, PyAny>) =
        if !payload.getattr("scope")?.is_none() {
            let (scope, key) = resolve_scope(
                ctx,
                &payload.getattr("scope")?,
                &payload.getattr("scope_key")?,
            )?;
            let by_scope = PyDict::new(py);
            by_scope.set_item(&scope, key)?;
            (PyList::new(py, [scope])?.into_any(), by_scope.into_any())
        } else {
            let recall_scopes = allowed_recall_scopes(ctx)?;
            if let Some(scopes) = &recall_scopes
                && scopes.is_empty()
            {
                return no_matches(py, &call_id);
            }
            (
                recall_scopes.map_or_else(|| py.None().into_bound(py), Bound::into_any),
                ambient_scope_keys(ctx)?.into_any(),
            )
        };
    kwargs.set_item("scopes", scopes)?;
    kwargs.set_item("scope_keys", scope_keys)?;
    kwargs.set_item("kinds", kinds)?;
    kwargs.set_item("limit", payload.getattr("limit")?)?;
    let filters = filters
        .cast_into::<PyDict>()
        .map_err(|_| PyTypeError::new_err("search_filters() must return a mapping"))?;
    for (key, value) in filters.iter() {
        if kwargs.contains(&key)? {
            return Err(PyTypeError::new_err(format!(
                "search() got multiple values for keyword argument '{}'",
                text_of(&key)?
            )));
        }
        kwargs.set_item(key, value)?;
    }
    let searched = tool_ref
        .getattr("_store")?
        .call_method(
            "search",
            (ctx.getattr("tenant_id")?, payload.getattr("query")?),
            Some(&kwargs),
        )
        .map(Bound::unbind);
    let tool_again = tool.clone_ref(py);
    let cont: Cont = Box::new(move |py, outcome| {
        let hits = match store_outcome(py, &call_id, outcome)? {
            Ok(hits) => hits,
            Err(error) => return Ok(Next::Done(error)),
        };
        let hits = hits.bind(py);
        if !hits.is_truthy()? {
            return no_matches(py, &call_id);
        }
        let tool = tool_again.bind(py);
        let mut lines = Vec::new();
        let ids = PyList::empty(py);
        let mut count = 0usize;
        for (index, hit) in hits.try_iter()?.enumerate() {
            let hit = hit?;
            lines.push(text_of(
                &tool.call_method1("render_hit", (index + 1, &hit))?,
            )?);
            ids.append(hit.getattr("record")?.getattr("id")?)?;
            count += 1;
        }
        let metadata = PyDict::new(py);
        metadata.set_item("count", count)?;
        metadata.set_item("memory_ids", ids)?;
        Ok(Next::Done(
            tool_result(
                py,
                &call_id,
                lines.join("\n"),
                false,
                Some(metadata.into_any()),
            )?
            .unbind(),
        ))
    });
    Ok(Next::Await(searched, cont))
}

fn forget_invoke(instance: &Bound<'_, PyAny>, arguments: &Bound<'_, PyDict>) -> PyResult<Obj> {
    let py = instance.py();
    let tool = instance.clone().unbind();
    let context = argument(arguments, "context")?.unbind();
    let given = argument(arguments, "arguments")?.unbind();
    Script::coroutine(py, "ForgetTool.invoke", move |py| {
        let ctx = context.bind(py);
        let payload = forget_input(py)?.call_method1("model_validate", (given.bind(py),))?;
        let call_id = call_id_of(ctx)?;
        if _memory_disabled(ctx)? {
            return Ok(Next::Done(_memory_disabled_error(py, &call_id)?.unbind()));
        }
        let memory_id = payload.getattr("memory_id")?;
        let deleting = tool
            .bind(py)
            .getattr("_store")?
            .call_method1("delete", (ctx.getattr("tenant_id")?, &memory_id))
            .map(Bound::unbind);
        let memory_id = memory_id.unbind();
        let cont: Cont = Box::new(move |py, outcome| {
            let removed = match store_outcome(py, &call_id, outcome)? {
                Ok(removed) => removed,
                Err(error) => return Ok(Next::Done(error)),
            };
            let removed = removed.bind(py);
            let memory_id = memory_id.bind(py);
            let id_text = text_of(memory_id)?;
            let content = if removed.is_truthy()? {
                format!("forgot memory {id_text}")
            } else {
                format!("memory {id_text} was already absent")
            };
            let metadata = PyDict::new(py);
            metadata.set_item("removed", removed)?;
            metadata.set_item("memory_id", memory_id)?;
            Ok(Next::Done(
                tool_result(py, &call_id, content, false, Some(metadata.into_any()))?.unbind(),
            ))
        });
        Ok(Next::Await(deleting, cont))
    })
}

// ---- the classes -----------------------------------------------------------------

struct ToolSpec {
    name: &'static str,
    tool_name: &'static str,
    doc: &'static str,
    description: &'static str,
    search_hint: &'static str,
    init: MethodBody,
    definition: MethodBody,
    invoke: crate::bind::adapters::asyncdef::Body,
}

fn tool_class<'py>(
    py: Python<'py>,
    spec: &ToolSpec,
    extra: &[(&'static str, MethodBody)],
    properties: &[(&'static str, MethodBody)],
) -> PyResult<Bound<'py, PyType>> {
    let body = ClassBody::new(py, MODULE, spec.name, spec.doc)?;
    body.attr("name_", spec.tool_name)?
        .attr("description_", spec.description)?
        .attr("search_hint", spec.search_hint)?;
    body.method("__init__", spec.init)?;
    for (name, method) in extra {
        body.method(name, *method)?;
    }
    body.property("name", tool_name as MethodBody)?
        .property("definition", spec.definition)?;
    for (name, getter) in properties {
        body.property(name, *getter)?;
    }
    let base = facade_attr(py, TOOLS, "Tool")?;
    let class = body.build(&[base])?;
    AsyncMethod::install(
        &class,
        "invoke",
        "self, context, arguments",
        Kind::Coroutine,
        spec.invoke,
    )?;
    py.import("abc")?
        .call_method1("update_abstractmethods", (&class,))?;
    Ok(class)
}

fn remember_class(py: Python<'_>) -> PyResult<Obj> {
    let spec = ToolSpec {
        name: "RememberTool",
        tool_name: core::REMEMBER_TOOL_NAME,
        doc: "``remember`` \u{2014} idempotently persist a memory.\n\nBacked by :meth:`IMemory.write` (two-stage idempotent: CREATE/MERGE/SKIP).\nThe result tells the model which branch fired so a re-stated fact is\nvisibly de-duplicated rather than silently double-written.",
        description: core::REMEMBER_DESCRIPTION,
        search_hint: core::REMEMBER_SEARCH_HINT,
        init: remember_init,
        definition: remember_definition,
        invoke: remember_invoke,
    };
    Ok(tool_class(
        py,
        &spec,
        &[("describe_write", describe_write as MethodBody)],
        &[
            ("records_provenance", records_provenance as MethodBody),
            ("write_policy", write_policy as MethodBody),
        ],
    )?
    .into_any()
    .unbind())
}

fn recall_class(py: Python<'_>) -> PyResult<Obj> {
    let spec = ToolSpec {
        name: "RecallTool",
        tool_name: core::RECALL_TOOL_NAME,
        doc: "``recall`` \u{2014} ranked lexical/BM25 search over memory (also the search verb).\n\nBacked by :meth:`IMemory.search` (explicit, larger default page, lexical\nranking \u{2014} the path that finds exact identifiers a vector-only store misses).",
        description: core::RECALL_DESCRIPTION,
        search_hint: core::RECALL_SEARCH_HINT,
        init: recall_init,
        definition: recall_definition,
        invoke: recall_invoke,
    };
    Ok(tool_class(
        py,
        &spec,
        &[
            ("search_filters", search_filters as MethodBody),
            ("render_hit", render_hit as MethodBody),
            ("screen_recalled", screen_recalled as MethodBody),
            ("_safe_recall_text", safe_recall_text as MethodBody),
            ("_safe_recall_kind", safe_recall_kind as MethodBody),
        ],
        &[],
    )?
    .into_any()
    .unbind())
}

fn forget_class(py: Python<'_>) -> PyResult<Obj> {
    let spec = ToolSpec {
        name: "ForgetTool",
        tool_name: core::FORGET_TOOL_NAME,
        doc: "``forget`` \u{2014} delete one memory by id. Backed by :meth:`IMemory.delete`.",
        description: core::FORGET_DESCRIPTION,
        search_hint: core::FORGET_SEARCH_HINT,
        init: forget_init,
        definition: forget_definition,
        invoke: forget_invoke,
    };
    Ok(tool_class(py, &spec, &[], &[])?.into_any().unbind())
}

/// `build_memory_tools(store, *, scanner=None, record_provenance=False,
/// write_policy=None)`: the three tools, in name order.
#[pyfunction]
#[pyo3(signature = (store, *, scanner=None, record_provenance=None, write_policy=None))]
fn build_memory_tools<'py>(
    store: &Bound<'py, PyAny>,
    scanner: Option<Bound<'py, PyAny>>,
    record_provenance: Option<Bound<'py, PyAny>>,
    write_policy: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let py = store.py();
    let scanner = scanner.unwrap_or_else(|| py.None().into_bound(py));
    let forget = facade_attr(py, MODULE, "ForgetTool")?.call1((store,))?;
    let recall_kwargs = PyDict::new(py);
    recall_kwargs.set_item("scanner", &scanner)?;
    let recall = facade_attr(py, MODULE, "RecallTool")?.call((store,), Some(&recall_kwargs))?;
    let remember_kwargs = PyDict::new(py);
    remember_kwargs.set_item("scanner", &scanner)?;
    remember_kwargs.set_item(
        "record_provenance",
        record_provenance.unwrap_or_else(|| PyBool::new(py, false).to_owned().into_any()),
    )?;
    remember_kwargs.set_item(
        "write_policy",
        write_policy.unwrap_or_else(|| py.None().into_bound(py)),
    )?;
    let remember =
        facade_attr(py, MODULE, "RememberTool")?.call((store,), Some(&remember_kwargs))?;
    PyList::new(py, [forget, recall, remember])
}

pub(super) fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Obj>> {
    Ok(match name {
        "RememberTool" => Some(remember_class(py)?),
        "RecallTool" => Some(recall_class(py)?),
        "ForgetTool" => Some(forget_class(py)?),
        _ => None,
    })
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! functions {
        ($($function:ident),+ $(,)?) => {
            $(add_function(ns, MODULE, wrap_pyfunction!($function, ns)?)?;)+
        };
    }
    functions!(
        _memory_disabled,
        _resolved_similarity_threshold,
        _resolved_max_records_per_scope,
        _resolve_scope,
        _allowed_scope_values,
        _injected_scope_key,
        _ambient_scope_keys,
        _allowed_recall_scopes,
        _memory_disabled_error,
        _blocked_write_error,
        memory_provenance,
        _accepts_keyword,
        _call_id,
        _non_fatal_error,
        _definition_from_model,
        build_memory_tools,
    );
    Ok(())
}
