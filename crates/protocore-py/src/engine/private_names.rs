// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The private names of `protocore.runtime.query_engine` a host can reach:
//! the snapshot readers of a resume, the continuity block they build, the
//! prompt anchor, the reader turn's interior event types and the logger.
//!
//! The vocabularies are the crate's (`REQUIRED_CONTINUITY_FIELDS` of the
//! resume, `READER_TURN_INTERIOR_EVENT_TYPES` of the public delivery). The
//! readers work on the host's snapshot as the host handed it: a resume of the
//! native engine reads a JSON document, but a host calling a reader may hand
//! it a row that is already an object (a `CommandGrant` among the grants),
//! which travels as itself, and the records it builds are the facade's
//! classes, as the reference builds them.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFrozenSet, PyInt, PyList, PyString, PyTuple};

use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::native_open_dataclass;

use super::MODULE;

native_open_dataclass!(
    PyPromptAnchor,
    "PromptAnchor",
    "protocore.runtime.query_engine"
);
native_open_dataclass!(
    PyRunContinuity,
    "_RunContinuity",
    "protocore.runtime.query_engine",
    weakref
);

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("logging")?
                .call_method1("getLogger", (MODULE,))?
                .unbind(),
        ),
        "_READER_TURN_INTERIOR_EVENT_TYPES" => {
            let kind = facade_attr(py, "protocore.runtime.events.types", "EventType")?;
            let members = protocore::runtime::query::dispatch::public_delivery::READER_TURN_INTERIOR_EVENT_TYPES
                .iter()
                .map(|member| kind.call1((member.as_str(),)))
                .collect::<PyResult<Vec<_>>>()?;
            Some(PyFrozenSet::new(py, &members)?.into_any().unbind())
        }
        _ => None,
    })
}

fn is_int_not_bool(value: &Bound<'_, PyAny>) -> bool {
    value.is_instance_of::<PyInt>() && !value.is_instance_of::<PyBool>()
}

/// `_as_snapshot_count(value)`: a persisted count, `0` for a bool, a value
/// that is no int, or a negative one.
#[pyfunction]
fn _as_snapshot_count<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = value.py();
    if !is_int_not_bool(value) {
        return Ok(0i64.into_pyobject(py)?.into_any());
    }
    let count = py.get_type::<PyInt>().call1((value,))?;
    if count.lt(0)? {
        return Ok(0i64.into_pyobject(py)?.into_any());
    }
    Ok(count)
}

/// `mapping.get(key)`.
fn get<'py>(mapping: &Bound<'py, PyAny>, key: &str) -> PyResult<Bound<'py, PyAny>> {
    mapping.call_method1("get", (key,))
}

/// `mapping.get(key, default)`.
fn get_or<'py>(
    mapping: &Bound<'py, PyAny>,
    key: &str,
    default: impl IntoPyObject<'py>,
) -> PyResult<Bound<'py, PyAny>> {
    mapping.call_method1("get", (key, default))
}

/// `str(value)`.
fn text<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    Ok(value.str()?.into_any())
}

/// What `for item in value or []` iterates.
fn items<'py>(value: &Bound<'py, PyAny>) -> PyResult<Vec<Bound<'py, PyAny>>> {
    if !value.is_truthy()? {
        return Ok(Vec::new());
    }
    value.try_iter()?.collect()
}

/// `type(value).__name__`.
fn type_name(value: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(value.get_type().name()?.to_string())
}

/// `_parse_prompt_anchor(raw)`: `(model, prompt_tokens, prefix_length)` of a
/// readable anchor, `None` otherwise.
#[pyfunction]
fn _parse_prompt_anchor<'py>(raw: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyTuple>>> {
    if !raw.is_instance_of::<PyDict>() {
        return Ok(None);
    }
    let model = get(raw, "model")?;
    let prompt_tokens = get(raw, "prompt_tokens")?;
    let prefix_length = get(raw, "prefix_length")?;
    if !model.is_instance_of::<PyString>()
        || !is_int_not_bool(&prompt_tokens)
        || !is_int_not_bool(&prefix_length)
        || prompt_tokens.le(0)?
        || prefix_length.lt(0)?
    {
        return Ok(None);
    }
    Ok(Some(PyTuple::new(
        raw.py(),
        [model, prompt_tokens, prefix_length],
    )?))
}

/// `_parse_request_manifest_reference(snapshot)`: a copy of the reference,
/// `None` without one, `ManifestSchemaError` for one this build cannot read.
#[pyfunction]
fn _parse_request_manifest_reference<'py>(
    snapshot: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    let py = snapshot.py();
    const OBSERVABILITY: &str = "protocore.contracts.observability";
    let reference = get(snapshot, "last_request_manifest")?;
    if reference.is_none() {
        return Ok(None);
    }
    let refused = |message: String| -> PyResult<PyErr> {
        Ok(PyErr::from_value(
            facade_attr(py, OBSERVABILITY, "ManifestSchemaError")?.call1((message,))?,
        ))
    };
    if !reference.is_instance_of::<PyDict>() {
        return Err(refused(format!(
            "last_request_manifest must be a mapping or absent, got {}",
            type_name(&reference)?
        ))?);
    }
    facade_attr(py, OBSERVABILITY, "read_manifest_schema_version")?.call1((&reference,))?;
    let manifest_id = get(&reference, "manifest_id")?;
    if !manifest_id.is_instance_of::<PyString>() || !manifest_id.is_truthy()? {
        return Err(refused(
            "last_request_manifest states no manifest_id; a reference without one addresses \
             nothing"
                .to_string(),
        )?);
    }
    Ok(Some(
        py.get_type::<PyDict>()
            .call1((&reference,))?
            .cast_into::<PyDict>()?,
    ))
}

/// `_parse_step_settings(snapshot)`: the last step's settings, `None`
/// without them, `ValueError` for a record that is not one.
#[pyfunction]
fn _parse_step_settings<'py>(snapshot: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = snapshot.py();
    let stored = get(snapshot, "last_step_settings")?;
    if stored.is_none() {
        return Ok(stored);
    }
    if !stored.is_instance_of::<PyDict>() {
        return Err(PyValueError::new_err(format!(
            "last_step_settings must be a mapping or absent, got {}",
            type_name(&stored)?
        )));
    }
    let settings = facade_attr(py, "protocore.contracts.step_settings", "StepSettings")?;
    match settings.call_method1("model_validate", (&stored,)) {
        Ok(read) => Ok(read),
        Err(error) => {
            let invalid = py.import("pydantic")?.getattr("ValidationError")?;
            if !error.value(py).is_instance(&invalid)? {
                return Err(error);
            }
            let refused = PyValueError::new_err(format!(
                "last_step_settings is not a step's settings: {}",
                error.value(py).str()?
            ));
            refused.set_cause(py, Some(error));
            Err(refused)
        }
    }
}

/// `_parse_run_continuity(snapshot)`: the continuity block as the
/// facade's records, or the `ValueError` that refuses the snapshot.
#[pyfunction]
fn _parse_run_continuity<'py>(snapshot: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = snapshot.py();
    for key in protocore::runtime::query_engine::resume::REQUIRED_CONTINUITY_FIELDS {
        if !snapshot.contains(*key)? {
            return Err(PyValueError::new_err(format!(
                "snapshot is missing the run continuity field {}",
                PyString::new(py, key).repr()?
            )));
        }
    }
    let field = |key: &str| snapshot.get_item(key);
    let raw_checkpoint = field("compact_checkpoint")?;
    let checkpoint = if raw_checkpoint.is_instance_of::<PyDict>() {
        let raw = &raw_checkpoint;
        let facts = PyList::empty(py);
        for fact in items(&get(raw, "file_op_facts")?)? {
            facts.append(text(&fact)?)?;
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("entry_id", text(&get_or(raw, "entry_id", "")?)?)?;
        kwargs.set_item("summary", text(&get_or(raw, "summary", "")?)?)?;
        kwargs.set_item(
            "retained_from_index",
            _as_snapshot_count(&get(raw, "retained_from_index")?)?,
        )?;
        kwargs.set_item("file_op_facts", facts)?;
        kwargs.set_item("instructions", text(&get_or(raw, "instructions", "")?)?)?;
        kwargs.set_item("reason", text(&get_or(raw, "reason", "manual")?)?)?;
        facade_attr(
            py,
            "protocore.runtime.compact_checkpoint",
            "CompactCheckpoint",
        )?
        .call((), Some(&kwargs))?
    } else if raw_checkpoint.is_none() {
        raw_checkpoint
    } else {
        return Err(PyValueError::new_err(
            "snapshot compact_checkpoint is neither a mapping nor absent",
        ));
    };
    let raw_rules = field("discovered_rules")?;
    if !raw_rules.is_instance_of::<PyList>() {
        return Err(PyValueError::new_err(
            "snapshot discovered_rules is not a list",
        ));
    }

    let active_rule_paths = PyList::empty(py);
    for path in items(&field("active_rule_paths")?)? {
        if path.is_instance_of::<PyString>() {
            active_rule_paths.append(path)?;
        }
    }
    let rule_file = facade_attr(py, "protocore.runtime.rules_activation", "RuleFile")?;
    let discovered_rules = PyList::empty(py);
    for item in raw_rules.try_iter()? {
        let item = item?;
        if !item.is_instance_of::<PyDict>() {
            continue;
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("path", text(&get_or(&item, "path", "")?)?)?;
        kwargs.set_item("body", text(&get_or(&item, "body", "")?)?)?;
        kwargs.set_item("origin", text(&get_or(&item, "origin", "workspace")?)?)?;
        discovered_rules.append(rule_file.call((), Some(&kwargs))?)?;
    }
    let grant = facade_attr(py, "protocore.runtime.permission_widen", "CommandGrant")?;
    let session_grants = PyList::empty(py);
    for item in items(&field("session_grants")?)? {
        if item.is_instance_of::<PyDict>() {
            session_grants.append(grant.call_method1("from_dict", (item,))?)?;
        } else {
            session_grants.append(item)?;
        }
    }
    let profile_audit = PyList::empty(py);
    for item in items(&field("profile_audit")?)? {
        if item.is_instance_of::<PyDict>() {
            profile_audit.append(py.get_type::<PyDict>().call1((item,))?)?;
        }
    }
    let span = facade_attr(py, "protocore.runtime.telemetry", "Span")?;
    let spans = PyList::empty(py);
    for item in items(&field("spans")?)? {
        if !item.is_instance_of::<PyDict>() {
            continue;
        }
        let attributes = get(&item, "attributes")?;
        let attributes = if attributes.is_truthy()? {
            py.get_type::<PyDict>().call1((attributes,))?
        } else {
            PyDict::new(py).into_any()
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("name", text(&get_or(&item, "name", "")?)?)?;
        kwargs.set_item("attributes", attributes)?;
        spans.append(span.call((), Some(&kwargs))?)?;
    }
    let discovered_tools = PyList::empty(py);
    for row in items(&field("discovered_tools")?)? {
        if row.is_instance_of::<PyDict>() || row.is_instance_of::<PyString>() {
            discovered_tools.append(row)?;
        }
    }
    let strings = |value: Bound<'py, PyAny>| -> PyResult<Bound<'py, PyTuple>> {
        let names: Vec<Bound<'py, PyAny>> = value
            .try_iter()?
            .filter(|name| {
                name.as_ref()
                    .map_or(true, |n| n.is_instance_of::<PyString>())
            })
            .collect::<PyResult<_>>()?;
        PyTuple::new(py, names)
    };
    let groups = field("deferred_tool_groups")?;
    let deferred_tool_groups = if groups.is_instance_of::<PyList>() {
        strings(groups)?.into_any()
    } else {
        py.None().into_bound(py)
    };
    let given = field("tool_group_rules_given")?;
    let tool_group_rules_given = if given.is_truthy()? {
        strings(given)?
    } else {
        PyTuple::empty(py)
    };
    let mark = field("tool_group_rules_mark")?;
    let tool_group_rules_mark = if mark.is_instance_of::<PyString>() {
        mark
    } else {
        PyString::new(py, "").into_any()
    };
    let digest = field("skill_catalog_block_sha256")?;
    let skill_catalog_block_sha256 = if digest.is_instance_of::<PyString>() {
        digest
    } else {
        py.None().into_bound(py)
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("compact_checkpoint", checkpoint)?;
    kwargs.set_item("active_rule_paths", active_rule_paths)?;
    kwargs.set_item("discovered_rules", discovered_rules)?;
    kwargs.set_item("session_grants", session_grants)?;
    kwargs.set_item("profile_audit", profile_audit)?;
    kwargs.set_item("spans", spans)?;
    kwargs.set_item("discovered_tools", discovered_tools)?;
    kwargs.set_item("deferred_tool_groups", deferred_tool_groups)?;
    kwargs.set_item("tool_group_rules_given", tool_group_rules_given)?;
    kwargs.set_item("tool_group_rules_mark", tool_group_rules_mark)?;
    kwargs.set_item("skill_catalog_block_sha256", skill_catalog_block_sha256)?;
    facade_attr(py, MODULE, "_RunContinuity")?.call((), Some(&kwargs))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyPromptAnchor>()?;
    ns.add_class::<PyRunContinuity>()?;
    crate::types::dataclass::open::install(&py.get_type::<PyPromptAnchor>())?;
    crate::types::dataclass::open::install(&py.get_type::<PyRunContinuity>())?;
    ns.add(
        "_REQUIRED_CONTINUITY_FIELDS",
        PyTuple::new(
            py,
            protocore::runtime::query_engine::resume::REQUIRED_CONTINUITY_FIELDS,
        )?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_as_snapshot_count, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_parse_prompt_anchor, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_parse_request_manifest_reference, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_parse_step_settings, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_parse_run_continuity, &ns)?)?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
