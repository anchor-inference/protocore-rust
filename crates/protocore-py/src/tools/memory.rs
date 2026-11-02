// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PySet, PyTuple, PyType};

use protocore::contracts::memory::MemoryScope;
use protocore::tools::memory::{
    self as memory, AllowedScopes, DEFAULT_MEMORY_KIND, FORGET_TOOL_NAME,
    MEMORY_ALLOWED_SCOPES_CONTEXT_KEY, MEMORY_ENABLED_CONTEXT_KEY,
    MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY, MEMORY_SCOPE_CONTEXT_KEY,
    MEMORY_SCOPE_KEY_CONTEXT_KEY, MEMORY_SCOPE_KEYS_CONTEXT_KEY, MEMORY_TOOL_NAMES,
    MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY, NO_MATCHING_MEMORIES, RECALL_DEFAULT_LIMIT,
    RECALL_MAX_LIMIT, RECALL_QUERY_MAX_LENGTH, RECALL_TOOL_NAME, REMEMBER_TEXT_MAX_LENGTH,
    REMEMBER_TOOL_NAME, ScopeContext,
};

use crate::compat::{
    GivenFields, dump_json, frozen_error, json_to_py, kwargs_to_value, load_value, py_to_value,
    pydantic_validation_error, register_submodule,
};

fn ve(py: Python<'_>, title: &str, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, title, &msg.to_string())
}

/// One memory input model, in the shape the reference declares it.
///
/// Frozen, refuses an unknown key, and advertises the schema the reference
/// advertises — what a tool publishes is a wire contract, and a model that
/// merely validates the same values while describing them differently is a
/// different tool as far as a provider is concerned.
macro_rules! memory_input {
    ($pystruct:ident, $pyname:literal, $ty:ty, $schema:path, { $($field:ident : $kind:tt),* $(,)? }) => {
        #[pyclass(frozen, subclass, name = $pyname, module = "protocore.tools.memory")]
        #[derive(Clone)]
        pub(crate) struct $pystruct {
            inner: $ty,
            given: GivenFields,
        }

        #[pymethods]
        impl $pystruct {
            #[new]
            #[pyo3(signature = (**kwargs))]
            fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
                let inner: $ty = load_value(kwargs_to_value(kwargs)?)
                    .map_err(|e| ve(py, $pyname, e))?;
                let inner = inner.normalised();
                inner.validate().map_err(|e| ve(py, $pyname, e))?;
                Ok(Self {
                    inner,
                    given: GivenFields::from_kwargs(kwargs)?})
            }

            $(
                #[getter]
                fn $field(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                    memory_read!(py, self.inner.$field, $kind)
                }
            )*

            fn __setattr__(
                &self,
                py: Python<'_>,
                _name: &str,
                _value: Bound<'_, PyAny>,
            ) -> PyResult<()> {
                Err(frozen_error(py, $pyname))
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                let dumped = crate::compat::model_dump(
                    py,
                    &slf.inner,
                    &slf.given,
                    crate::compat::written_in_python(&slf),
                    args,
                    kwargs,
                )?;
                crate::compat::respelled_dump(py, slf, dumped)
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump_json(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<String> {
                let py = slf.py();
                let dumped = crate::compat::model_dump_json(
                    &slf.inner,
                    &slf.given,
                    crate::compat::written_in_python(&slf),
                    args,
                    kwargs,
                )?;
                crate::compat::respelled_document(py, slf, dumped)
            }

            #[classmethod]
            fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
                let py = cls.py();
                if let Ok(own) = obj.cast::<Self>() {
                    return Ok(own.clone().unbind());
                }
                let inner: $ty =
                    load_value(py_to_value(&obj)?).map_err(|e| ve(py, $pyname, e))?;
                let inner = inner.normalised();
                inner.validate().map_err(|e| ve(py, $pyname, e))?;
                let given = GivenFields::from_py(&obj)?;
                Ok(Py::new(py, Self { inner, given })?)
            }

            #[classmethod]
            #[pyo3(signature = (**_kwargs))]
            fn model_json_schema(
                cls: &Bound<'_, PyType>,
                _kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<Py<PyAny>> {
                json_to_py(cls.py(), &$schema())
            }

            fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
                other
                    .cast::<Self>()
                    .map(|o| self.inner == o.get().inner)
                    .unwrap_or(false)
            }
        }
    };
}

macro_rules! memory_read {
    ($py:expr, $value:expr, str) => {
        Ok($value.clone().into_pyobject($py)?.into_any().unbind())
    };
    ($py:expr, $value:expr, int) => {
        Ok($value.into_pyobject($py)?.into_any().unbind())
    };
    ($py:expr, $value:expr, optstr) => {
        Ok(match &$value {
            Some(text) => text.clone().into_pyobject($py)?.into_any().unbind(),
            None => $py.None(),
        })
    };
}

memory_input!(
    PyRememberInput,
    "RememberInput",
    memory::RememberInput,
    memory::remember_input_json_schema,
    { text: str, kind: str, scope: optstr, scope_key: optstr }
);
memory_input!(
    PyRecallInput,
    "RecallInput",
    memory::RecallInput,
    memory::recall_input_json_schema,
    { query: str, scope: optstr, scope_key: optstr, kind: optstr, limit: int }
);
memory_input!(
    PyForgetInput,
    "ForgetInput",
    memory::ForgetInput,
    memory::forget_input_json_schema,
    { memory_id: str }
);

/// The call's helper bag, or an empty one.
fn metadata_of<'py>(context: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let held = context.getattr("metadata")?;
    if held.is_none() {
        return Ok(PyDict::new(context.py()).into_any());
    }
    Ok(held)
}

fn bag_get<'py>(metadata: &Bound<'py, PyAny>, key: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Ok(found) = metadata.call_method1("get", (key, metadata.py().None())) else {
        return Ok(None);
    };
    Ok(if found.is_none() { None } else { Some(found) })
}

fn scope_member(py: Python<'_>, scope: MemoryScope) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("protocore.contracts.memory")?
        .getattr("MemoryScope")?
        .getattr(scope.attr_name())?
        .unbind())
}

/// Read the whole scope picture out of one call's context.
fn scope_context(context: &Bound<'_, PyAny>) -> PyResult<ScopeContext> {
    let metadata = metadata_of(context)?;
    let text = |key: &str| -> PyResult<Option<String>> {
        Ok(match bag_get(&metadata, key)? {
            Some(value) => Some(value.str()?.to_string()),
            None => None,
        })
    };
    let mut injected_keys: IndexMap<String, String> = IndexMap::new();
    if let Some(raw) = bag_get(&metadata, MEMORY_SCOPE_KEYS_CONTEXT_KEY)?
        && let Ok(mapping) = raw.cast::<PyDict>()
    {
        for (key, value) in mapping.iter() {
            if !value.is_truthy()? {
                continue;
            }
            injected_keys.insert(key.str()?.to_string(), value.str()?.to_string());
        }
    }
    Ok(ScopeContext {
        default_scope: text(MEMORY_SCOPE_CONTEXT_KEY)?,
        default_scope_key: text(MEMORY_SCOPE_KEY_CONTEXT_KEY)?,
        injected_keys,
        allowed: allowed_scopes(context)?,
        session_id: context.getattr("session_id")?.extract()?,
    })
}

/// The tenant's allow-list, in whichever shape it arrived.
///
/// Absent is no restriction. Present but empty — and present but of a shape
/// nobody can read — is the tightest restriction there is, because an operator
/// who blanked the list meant to lock memory down, not to open every scope.
fn allowed_scopes(context: &Bound<'_, PyAny>) -> PyResult<Option<AllowedScopes>> {
    let metadata = metadata_of(context)?;
    let Some(raw) = bag_get(&metadata, MEMORY_ALLOWED_SCOPES_CONTEXT_KEY)? else {
        return Ok(None);
    };
    if let Ok(text) = raw.extract::<String>() {
        return Ok(Some(AllowedScopes::from_text(&text)));
    }
    if raw.is_instance_of::<PyList>()
        || raw.is_instance_of::<PyTuple>()
        || raw.is_instance_of::<PySet>()
        || raw.is_instance_of::<pyo3::types::PyFrozenSet>()
    {
        let mut items: Vec<String> = Vec::new();
        for item in raw.try_iter()? {
            items.push(item?.str()?.to_string());
        }
        return Ok(Some(AllowedScopes::from_items(&items)));
    }
    Ok(Some(AllowedScopes::uninterpretable()))
}

/// Strip a kind and read a blank one as the default.
#[pyfunction]
#[pyo3(name = "_normalise_kind")]
fn normalise_kind_py(value: Option<&str>) -> Option<String> {
    memory::normalise_kind(value)
}

/// True only when the dispatcher said memory is off in so many words.
#[pyfunction]
#[pyo3(name = "_memory_disabled")]
fn memory_disabled(context: Bound<'_, PyAny>) -> PyResult<bool> {
    let metadata = metadata_of(&context)?;
    if !metadata.contains(MEMORY_ENABLED_CONTEXT_KEY)? {
        return Ok(false);
    }
    let held = metadata.call_method1("get", (MEMORY_ENABLED_CONTEXT_KEY,))?;
    Ok(held.is_instance_of::<pyo3::types::PyBool>() && !held.is_truthy()?)
}

/// The tenant's write-similarity threshold, when it injected one.
#[pyfunction]
#[pyo3(name = "_resolved_similarity_threshold")]
fn resolved_similarity_threshold(context: Bound<'_, PyAny>) -> PyResult<Option<f64>> {
    let metadata = metadata_of(&context)?;
    let Some(raw) = bag_get(&metadata, MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY)? else {
        return Ok(None);
    };
    let py = raw.py();
    Ok(py
        .import("builtins")?
        .getattr("float")?
        .call1((raw,))
        .ok()
        .and_then(|value| value.extract().ok()))
}

/// The tenant's per-scope record cap, when it injected one.
#[pyfunction]
#[pyo3(name = "_resolved_max_records_per_scope")]
fn resolved_max_records_per_scope(context: Bound<'_, PyAny>) -> PyResult<Option<i64>> {
    let metadata = metadata_of(&context)?;
    let Some(raw) = bag_get(&metadata, MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY)? else {
        return Ok(None);
    };
    let py = raw.py();
    Ok(py
        .import("builtins")?
        .getattr("int")?
        .call1((raw,))
        .ok()
        .and_then(|value| value.extract().ok()))
}

/// The tenant's allow-list as a set of names, or nothing when it has none.
#[pyfunction]
#[pyo3(name = "_allowed_scope_values")]
fn allowed_scope_values(py: Python<'_>, context: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let Some(allowed) = allowed_scopes(&context)? else {
        return Ok(py.None());
    };
    let out = PySet::empty(py)?;
    for name in allowed.sorted() {
        out.add(name)?;
    }
    Ok(out.into_any().unbind())
}

/// The key a host resolved for one scope, when it resolved one.
#[pyfunction]
#[pyo3(name = "_injected_scope_key")]
fn injected_scope_key(
    metadata: Bound<'_, PyAny>,
    scope: Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let Ok(mapping) = metadata.call_method1("get", (MEMORY_SCOPE_KEYS_CONTEXT_KEY,)) else {
        return Ok(None);
    };
    if mapping.cast::<PyDict>().is_err() {
        return Ok(None);
    }
    let value: String = scope.getattr("value")?.extract()?;
    let found = mapping.call_method1("get", (value,))?;
    if !found.is_truthy()? {
        return Ok(None);
    }
    Ok(Some(found.str()?.to_string()))
}

/// Resolve the scope and key one memory operation lands in.
#[pyfunction]
#[pyo3(name = "_resolve_scope")]
fn resolve_scope_py(
    py: Python<'_>,
    context: Bound<'_, PyAny>,
    requested_scope: Option<&str>,
    requested_scope_key: Option<&str>,
) -> PyResult<Py<PyTuple>> {
    let resolved = memory::resolve_scope(
        requested_scope,
        requested_scope_key,
        &scope_context(&context)?,
    )
    .map_err(PyValueError::new_err)?;
    Ok(PyTuple::new(
        py,
        [
            scope_member(py, resolved.0)?,
            resolved.1.into_pyobject(py)?.into_any().unbind(),
        ],
    )?
    .unbind())
}

/// Every scope a default recall could address, with the key to address it by.
#[pyfunction]
#[pyo3(name = "_ambient_scope_keys")]
fn ambient_scope_keys_py(py: Python<'_>, context: Bound<'_, PyAny>) -> PyResult<Py<PyDict>> {
    let out = PyDict::new(py);
    for (scope, key) in memory::ambient_scope_keys(&scope_context(&context)?) {
        out.set_item(scope_member(py, scope)?, key)?;
    }
    Ok(out.unbind())
}

/// The default recall fan-out, clipped to what the tenant may reach.
#[pyfunction]
#[pyo3(name = "_allowed_recall_scopes")]
fn allowed_recall_scopes_py(py: Python<'_>, context: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let Some(scopes) = memory::allowed_recall_scopes(&scope_context(&context)?) else {
        return Ok(py.None());
    };
    let out = PyList::empty(py);
    for scope in scopes {
        out.append(scope_member(py, scope)?)?;
    }
    Ok(out.into_any().unbind())
}

fn tool_result(
    py: Python<'_>,
    call_id: &str,
    content: &str,
    is_error: bool,
    metadata: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("tool_call_id", call_id)?;
    kwargs.set_item("content", content)?;
    if is_error {
        kwargs.set_item("is_error", true)?;
    }
    if let Some(metadata) = metadata {
        kwargs.set_item("metadata", metadata)?;
    }
    Ok(py
        .import("protocore.contracts.types")?
        .getattr("ToolResult")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// The corrective result for a memory call made while memory is off.
#[pyfunction]
#[pyo3(name = "_memory_disabled_error")]
fn memory_disabled_error(py: Python<'_>, call_id: &str) -> PyResult<Py<PyAny>> {
    tool_result(py, call_id, memory::MEMORY_DISABLED_CONTENT, true, None)
}

/// The corrective result for a write whose text tripped the content scan.
#[pyfunction]
#[pyo3(name = "_blocked_write_error")]
fn blocked_write_error(py: Python<'_>, call_id: &str, threat: &str) -> PyResult<Py<PyAny>> {
    tool_result(
        py,
        call_id,
        &memory::blocked_write_content(threat),
        true,
        None,
    )
}

/// A non-fatal failure, written so the model can route around it.
#[pyfunction]
#[pyo3(name = "_non_fatal_error")]
fn non_fatal_error(py: Python<'_>, call_id: &str, message: &str) -> PyResult<Py<PyAny>> {
    tool_result(py, call_id, message, true, None)
}

/// The id this result answers to.
///
/// The dispatcher matches a result to its call by this id and injects the real
/// one; the run id is the fallback, so a result is never unaddressable.
#[pyfunction]
#[pyo3(name = "_call_id")]
fn call_id_py(context: Bound<'_, PyAny>) -> PyResult<String> {
    let metadata = metadata_of(&context)?;
    if let Some(raw) = bag_get(&metadata, "tool_call_id")?
        && raw.is_truthy()?
    {
        return Ok(raw.str()?.to_string());
    }
    context.getattr("run_id")?.extract()
}

/// Build a tool definition from an input model's advertised schema.
#[pyfunction]
#[pyo3(name = "_definition_from_model")]
fn definition_from_model(
    py: Python<'_>,
    name: &str,
    description: &str,
    model: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let raw = model.call_method0("model_json_schema")?;
    let properties = raw.call_method1("get", ("properties", PyDict::new(py)))?;
    let properties = if properties.cast::<PyDict>().is_ok() {
        properties
    } else {
        PyDict::new(py).into_any()
    };
    let required = raw.call_method1("get", ("required", PyList::empty(py)))?;
    let required = if required.is_instance_of::<PyList>() {
        required
    } else {
        PyList::empty(py).into_any()
    };
    let types = py.import("protocore.contracts.types")?;
    let schema_kwargs = PyDict::new(py);
    schema_kwargs.set_item("properties", properties)?;
    schema_kwargs.set_item("required", required)?;
    let schema = types
        .getattr("ToolParameterSchema")?
        .call((), Some(&schema_kwargs))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("name", name)?;
    kwargs.set_item("description", description)?;
    kwargs.set_item("parameters", schema)?;
    Ok(types
        .getattr("ToolDefinition")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// One line of a recall result, with the id the forget verb needs.
#[pyfunction]
#[pyo3(name = "_recall_line")]
fn recall_line_py(
    index: usize,
    id: &str,
    scope: Bound<'_, PyAny>,
    kind: &str,
    text: &str,
) -> PyResult<String> {
    let value: String = scope.getattr("value")?.extract()?;
    let scope = MemoryScope::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == value)
        .ok_or_else(|| PyValueError::new_err(format!("unknown memory scope '{value}'")))?;
    Ok(memory::recall_line(index, id, scope, kind, text))
}

/// What a write says about the branch it took.
#[pyfunction]
#[pyo3(name = "_remember_result_content")]
fn remember_result_content_py(
    decision: &str,
    memory_id: &str,
    scope: Bound<'_, PyAny>,
    kind: &str,
) -> PyResult<String> {
    let value: String = scope.getattr("value")?.extract()?;
    let scope = MemoryScope::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == value)
        .ok_or_else(|| PyValueError::new_err(format!("unknown memory scope '{value}'")))?;
    Ok(memory::remember_result_content(
        decision, memory_id, scope, kind,
    ))
}

/// What a delete says about whether there was anything to delete.
#[pyfunction]
#[pyo3(name = "_forget_result_content")]
fn forget_result_content_py(memory_id: &str, removed: bool) -> String {
    memory::forget_result_content(memory_id, removed)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "memory", "protocore._native.tools.memory")?;
    m.add("REMEMBER_TOOL_NAME", REMEMBER_TOOL_NAME)?;
    m.add("RECALL_TOOL_NAME", RECALL_TOOL_NAME)?;
    m.add("FORGET_TOOL_NAME", FORGET_TOOL_NAME)?;
    m.add(
        "MEMORY_TOOL_NAMES",
        PyTuple::new(m.py(), MEMORY_TOOL_NAMES)?,
    )?;
    m.add("MEMORY_SCOPE_CONTEXT_KEY", MEMORY_SCOPE_CONTEXT_KEY)?;
    m.add("MEMORY_SCOPE_KEY_CONTEXT_KEY", MEMORY_SCOPE_KEY_CONTEXT_KEY)?;
    m.add(
        "MEMORY_ALLOWED_SCOPES_CONTEXT_KEY",
        MEMORY_ALLOWED_SCOPES_CONTEXT_KEY,
    )?;
    m.add(
        "MEMORY_SCOPE_KEYS_CONTEXT_KEY",
        MEMORY_SCOPE_KEYS_CONTEXT_KEY,
    )?;
    m.add("MEMORY_ENABLED_CONTEXT_KEY", MEMORY_ENABLED_CONTEXT_KEY)?;
    m.add(
        "MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY",
        MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY,
    )?;
    m.add(
        "MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY",
        MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY,
    )?;
    m.add("REMEMBER_TEXT_MAX_LENGTH", REMEMBER_TEXT_MAX_LENGTH)?;
    m.add("RECALL_QUERY_MAX_LENGTH", RECALL_QUERY_MAX_LENGTH)?;
    m.add("RECALL_DEFAULT_LIMIT", RECALL_DEFAULT_LIMIT)?;
    m.add("RECALL_MAX_LIMIT", RECALL_MAX_LIMIT)?;
    m.add("DEFAULT_MEMORY_KIND", DEFAULT_MEMORY_KIND)?;
    m.add("NO_MATCHING_MEMORIES", NO_MATCHING_MEMORIES)?;
    m.add(
        "_EMPTY_ALLOWLIST_FALLBACK",
        pyo3::types::PyFrozenSet::new(
            m.py(),
            [protocore::tools::memory::EMPTY_ALLOWLIST_FALLBACK],
        )?,
    )?;
    m.add_class::<PyRememberInput>()?;
    m.add_class::<PyRecallInput>()?;
    m.add_class::<PyForgetInput>()?;
    m.add_function(wrap_pyfunction!(normalise_kind_py, &m)?)?;
    m.add_function(wrap_pyfunction!(memory_disabled, &m)?)?;
    m.add_function(wrap_pyfunction!(resolved_similarity_threshold, &m)?)?;
    m.add_function(wrap_pyfunction!(resolved_max_records_per_scope, &m)?)?;
    m.add_function(wrap_pyfunction!(allowed_scope_values, &m)?)?;
    m.add_function(wrap_pyfunction!(injected_scope_key, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_scope_py, &m)?)?;
    m.add_function(wrap_pyfunction!(ambient_scope_keys_py, &m)?)?;
    m.add_function(wrap_pyfunction!(allowed_recall_scopes_py, &m)?)?;
    m.add_function(wrap_pyfunction!(memory_disabled_error, &m)?)?;
    m.add_function(wrap_pyfunction!(blocked_write_error, &m)?)?;
    m.add_function(wrap_pyfunction!(non_fatal_error, &m)?)?;
    m.add_function(wrap_pyfunction!(call_id_py, &m)?)?;
    m.add_function(wrap_pyfunction!(definition_from_model, &m)?)?;
    m.add_function(wrap_pyfunction!(recall_line_py, &m)?)?;
    m.add_function(wrap_pyfunction!(remember_result_content_py, &m)?)?;
    m.add_function(wrap_pyfunction!(forget_result_content_py, &m)?)?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_fields!(PyForgetInput, "ForgetInput");
crate::model_class_text!(PyForgetInput, "ForgetInput");
crate::model_class_copy!(PyForgetInput, "ForgetInput", memory::ForgetInput);
crate::model_class_validate_json!(PyForgetInput, "ForgetInput", memory::ForgetInput);
crate::model_class_fields!(PyRecallInput, "RecallInput");
crate::model_class_text!(PyRecallInput, "RecallInput");
crate::model_class_copy!(PyRecallInput, "RecallInput", memory::RecallInput);
crate::model_class_validate_json!(PyRecallInput, "RecallInput", memory::RecallInput);
crate::model_class_fields!(PyRememberInput, "RememberInput");
crate::model_class_text!(PyRememberInput, "RememberInput");
crate::model_class_copy!(PyRememberInput, "RememberInput", memory::RememberInput);
crate::model_class_validate_json!(PyRememberInput, "RememberInput", memory::RememberInput);
