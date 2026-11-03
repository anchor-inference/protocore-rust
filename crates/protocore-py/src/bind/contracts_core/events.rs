// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.events`: which events a stream may drop, and which
//! payload members a store may keep once under a digest.
//!
//! Read off the Python objects the pin reads (`Mapping.get`, `json.dumps`
//! with `default=str`), so a host's own mapping or value behaves as it does
//! there; the crate's `contracts::events` states the same decisions over JSON.

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyString};
use pyo3::wrap_pyfunction;

use crate::bind::contracts_core::support::chain_lazy;
use crate::bind::leaves::{add_function, facade_attr};
use crate::native_dataclass;

const MODULE: &str = "protocore.contracts.events";

native_dataclass!(
    PyByReferenceField,
    "ByReferenceField",
    "protocore.contracts.events"
);
native_dataclass!(
    PyPayloadReference,
    "PayloadReference",
    "protocore.contracts.events"
);

const LIVE_ONLY: [&str; 2] = ["content_block_delta", "tool_use_input_delta"];

/// Whether the event called `name` must be kept for replay.
#[pyfunction]
#[pyo3(signature = (name, *, live_only=None))]
fn event_durability<'py>(
    name: &Bound<'py, PyAny>,
    live_only: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = name.py();
    let live_only = match live_only {
        Some(given) => given,
        None => facade_attr(py, MODULE, "LIVE_ONLY_EVENT_NAMES")?,
    };
    let kind = facade_attr(py, MODULE, "EventDurability")?;
    kind.getattr(if live_only.contains(name)? {
        "live_only"
    } else {
        "durable"
    })
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "LIVE_ONLY_EVENT_NAMES" => Some(PyFrozenSet::new(py, LIVE_ONLY)?.into_any().unbind()),
        "BY_REFERENCE_EVENTS" => {
            let kwargs = PyDict::new(py);
            kwargs.set_item("field", "tools")?;
            kwargs.set_item(
                "digest_field",
                facade_attr(py, MODULE, "TOOL_SURFACE_DIGEST_FIELD")?,
            )?;
            kwargs.set_item(
                "complete_field",
                facade_attr(py, MODULE, "TOOL_SURFACE_DESCRIBED_FIELD")?,
            )?;
            let spec = facade_attr(py, MODULE, "ByReferenceField")?.call((), Some(&kwargs))?;
            let table = PyDict::new(py);
            table.set_item("tool_surface_advertised", spec)?;
            Some(
                py.import("types")?
                    .getattr("MappingProxyType")?
                    .call1((table,))?
                    .unbind(),
            )
        }
        _ => None,
    })
}

/// Split the payload of an event called `name` for a store that keeps
/// repeated values once; `None` when there is nothing to reference.
#[pyfunction]
#[pyo3(signature = (name, payload, *, fields=None))]
fn payload_by_reference<'py>(
    name: &Bound<'py, PyAny>,
    payload: &Bound<'py, PyAny>,
    fields: Option<Bound<'py, PyAny>>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = name.py();
    let fields = match fields {
        Some(given) => given,
        None => facade_attr(py, MODULE, "BY_REFERENCE_EVENTS")?,
    };
    let spec = fields.call_method1("get", (name,))?;
    if spec.is_none() {
        return Ok(None);
    }
    let field = spec.getattr("field")?;
    let value = payload.call_method1("get", (&field,))?;
    if value.is_none() {
        return Ok(None);
    }
    let digest_field = spec.getattr("digest_field")?;
    let named = if digest_field.is_truthy()? {
        payload.call_method1("get", (&digest_field,))?
    } else {
        py.None().into_bound(py)
    };
    let digest = if named.is_truthy()? {
        named.str()?.into_any()
    } else {
        let kwargs = PyDict::new(py);
        kwargs.set_item("default", py.get_type::<PyString>())?;
        kwargs.set_item("sort_keys", true)?;
        kwargs.set_item("separators", (",", ":"))?;
        let body = py
            .import("json")?
            .call_method("dumps", (&value,), Some(&kwargs))?;
        py.import("hashlib")?
            .call_method1("sha256", (body.call_method1("encode", ("utf-8",))?,))?
            .call_method0("hexdigest")?
    };
    let complete_field = spec.getattr("complete_field")?;
    let complete = if complete_field.is_truthy()? {
        payload
            .call_method1("get", (&complete_field, true))?
            .is_truthy()?
    } else {
        true
    };
    let count: Bound<'py, PyAny> =
        if value.is_instance_of::<PyList>() || value.is_instance_of::<PyDict>() {
            value.len()?.into_pyobject(py)?.into_any()
        } else {
            1_i64.into_pyobject(py)?.into_any()
        };
    // `{**payload, field: {...}}`
    let spread = PyDict::new(py);
    if payload.hasattr("keys")? {
        spread.call_method1("update", (payload,))?;
    } else {
        return Err(PyTypeError::new_err(format!(
            "'{}' object is not a mapping",
            payload.get_type().name()?
        )));
    }
    let reference = PyDict::new(py);
    reference.set_item("digest", &digest)?;
    reference.set_item("count", count)?;
    spread.set_item(&field, reference)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("payload", spread)?;
    kwargs.set_item("field", &field)?;
    kwargs.set_item("digest", digest)?;
    kwargs.set_item("value", value)?;
    kwargs.set_item("complete", complete)?;
    facade_attr(py, MODULE, "PayloadReference")?
        .call((), Some(&kwargs))
        .map(Some)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyByReferenceField>()?;
    ns.add_class::<PyPayloadReference>()?;
    add_function(&ns, MODULE, wrap_pyfunction!(event_durability, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(payload_by_reference, &ns)?)?;
    chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
