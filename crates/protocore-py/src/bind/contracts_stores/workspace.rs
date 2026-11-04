// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.workspace`: the scope address, the unit (a manifest
//! row and its bounded body), the outcome of a write and a ranked hit. The
//! enumerations and the error classes stay the facade's Python classes; the
//! `base64:` prefix is published by the types area's `constants` module.

use protocore::contracts::workspace as core;
use pyo3::prelude::*;
use pyo3::types::{PyByteArray, PyBytes, PyDict, PyTuple};

use super::checked;
use super::typed;
use crate::bind::leaves::{facade_attr, publish_lazy};
use crate::frozen_py_model;
use crate::types::model::split_host_mirrored;
use crate::types::pydantic::GivenFields;

const MODULE: &str = "protocore.contracts.workspace";

// A body given as bytes: the shared reading carries bytes as plain base64
// text, which the unit's own reading takes for a UTF-8 body. So a body that is
// bytes (or a bytearray, which Pydantic converts) is handed over under the
// unit's own `base64:` prefix, the text a JSON dump writes it as.

/// `kwargs` with every body given as bytes - the unit's own or the unit named
/// by one of `nested` - as the prefixed text; `None` when there is none.
fn text_content<'py>(
    py: Python<'py>,
    kwargs: &Bound<'py, PyDict>,
    nested: &[&str],
) -> PyResult<Option<Bound<'py, PyDict>>> {
    let mut patched: Option<Bound<'py, PyDict>> = None;
    if nested.is_empty() {
        if let Some(body) = kwargs.get_item("content")?
            && let Some(bytes) = bytes_of(py, &body)?
        {
            let copy = kwargs.copy()?;
            copy.set_item("content", core::encode_content(&bytes))?;
            patched = Some(copy);
        }
        return Ok(patched);
    }
    for name in nested {
        if let Some(unit) = kwargs.get_item(name)?
            && let Ok(unit) = unit.cast::<PyDict>()
            && let Some(inner) = text_content(py, unit, &[])?
        {
            let copy = match &patched {
                Some(copy) => copy.clone(),
                None => kwargs.copy()?,
            };
            copy.set_item(name, inner)?;
            patched = Some(copy);
        }
    }
    Ok(patched)
}

fn bytes_of(_py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<Option<Vec<u8>>> {
    if let Ok(bytes) = value.cast::<PyBytes>() {
        return Ok(Some(bytes.as_bytes().to_vec()));
    }
    if let Ok(array) = value.cast::<PyByteArray>() {
        return Ok(Some(array.to_vec()));
    }
    Ok(None)
}

/// `model_copy(update={"content": <bytes>})`: an update is not validated, and
/// the shared copy would carry the bytes as the bare base64 text a UTF-8 body
/// is read from. The copy is made with the body left out of the update, then
/// the body is put into its value as the bytes it is.
fn copy_with_body(
    this: &PyWorkspaceUnit,
    update: &Bound<'_, PyDict>,
) -> Option<PyResult<PyWorkspaceUnit>> {
    let py = update.py();
    let body = match update.get_item("content") {
        Ok(Some(body)) => body,
        _ => return None,
    };
    // Only bytes: an update is stored as given, and the pin keeps anything
    // else (a bytearray, text) unconverted, which no Rust value can. Text
    // would otherwise be read as the body it spells, where the pin holds the
    // text and fails to dump it as JSON: refused, so that nothing differs
    // quietly.
    if body.is_instance_of::<pyo3::types::PyString>() {
        return Some(Err(pyo3::exceptions::PyTypeError::new_err(
            "WorkspaceUnit.model_copy(update=) cannot hold text as the body of a native \
             unit: pass bytes",
        )));
    }
    let bytes = match body.cast::<PyBytes>() {
        Ok(bytes) => bytes.as_bytes().to_vec(),
        Err(_) => return None,
    };
    Some((|| {
        let rest = update.copy()?;
        rest.set_item("content", py.None())?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", rest)?;
        let twin = Py::new(py, this.clone())?;
        let copied = twin.bind(py).call_method("model_copy", (), Some(&kwargs))?;
        let mut value = copied.cast::<PyWorkspaceUnit>()?.get().clone();
        let mut unit = (*value.inner).clone();
        unit.content = Some(bytes);
        value.inner = std::sync::Arc::new(unit);
        Ok(value)
    })())
}

macro_rules! read_patched {
    ($py:expr, $cls:ty, $title:literal, $kwargs:expr) => {{
        let (document, host) = split_host_mirrored(
            $py,
            $title,
            <$cls>::HOST,
            <$cls>::MIRROR,
            Some($kwargs.as_any()),
        )?;
        let given = GivenFields::from_kwargs(Some($kwargs))?;
        <$cls>::from_parts($py, document, host, given)
    }};
}

typed::store_hooks!(
    WorkspaceScopeRefHooks,
    PyWorkspaceScopeRef,
    core::WorkspaceScopeRef,
    "WorkspaceScopeRef",
    []
);
typed::store_hooks!(
    WorkspaceUnitHooks,
    PyWorkspaceUnit,
    core::WorkspaceUnit,
    "WorkspaceUnit",
    ["metadata"],
    fn build(py: Python<'_>, kwargs: &Bound<'_, PyDict>) -> Option<PyResult<PyWorkspaceUnit>> {
        text_content(py, kwargs, &[]).transpose().map(|patched| {
            let patched = patched?;
            read_patched!(py, PyWorkspaceUnit, "WorkspaceUnit", &patched)
        })
    },
    fn copy_with(
        this: &PyWorkspaceUnit,
        update: &Bound<'_, PyDict>,
    ) -> Option<PyResult<PyWorkspaceUnit>> {
        copy_with_body(this, update)
    },
);
typed::store_hooks!(
    WorkspaceWriteOutcomeHooks,
    PyWorkspaceWriteOutcome,
    core::WorkspaceWriteOutcome,
    "WorkspaceWriteOutcome",
    [],
    fn build(
        py: Python<'_>,
        kwargs: &Bound<'_, PyDict>,
    ) -> Option<PyResult<PyWorkspaceWriteOutcome>> {
        text_content(py, kwargs, &["unit"])
            .transpose()
            .map(|patched| {
                let patched = patched?;
                read_patched!(
                    py,
                    PyWorkspaceWriteOutcome,
                    "WorkspaceWriteOutcome",
                    &patched
                )
            })
    },
);
typed::store_hooks!(
    WorkspaceHitHooks,
    PyWorkspaceHit,
    core::WorkspaceHit,
    "WorkspaceHit",
    [],
    fn build(py: Python<'_>, kwargs: &Bound<'_, PyDict>) -> Option<PyResult<PyWorkspaceHit>> {
        text_content(py, kwargs, &["unit"])
            .transpose()
            .map(|patched| {
                let patched = patched?;
                read_patched!(py, PyWorkspaceHit, "WorkspaceHit", &patched)
            })
    },
);

frozen_py_model!(
    PyWorkspaceScopeRef,
    "WorkspaceScopeRef",
    "protocore.contracts.workspace",
    core::WorkspaceScopeRef,
    interned = [],
    host = [],
    validate = checked,
    hooks = WorkspaceScopeRefHooks,
);
crate::model_class_meta!(PyWorkspaceScopeRef, "WorkspaceScopeRef");
crate::model_pydantic_schema!(PyWorkspaceScopeRef);

frozen_py_model!(
    PyWorkspaceUnit,
    "WorkspaceUnit",
    "protocore.contracts.workspace",
    core::WorkspaceUnit,
    interned = [],
    host = [],
    validate = checked,
    hooks = WorkspaceUnitHooks,
    mirror = ["metadata"],
    // The body is written by the pin's own `field_serializer`: a dump with
    // `exclude_defaults` keeps it, on the unit and on what holds a unit.
    serialized = ["content"],
);
crate::model_class_meta!(PyWorkspaceUnit, "WorkspaceUnit");
crate::model_pydantic_schema!(PyWorkspaceUnit);

frozen_py_model!(
    PyWorkspaceWriteOutcome,
    "WorkspaceWriteOutcome",
    "protocore.contracts.workspace",
    core::WorkspaceWriteOutcome,
    interned = [],
    host = [],
    validate = checked,
    hooks = WorkspaceWriteOutcomeHooks,
);
crate::model_class_meta!(PyWorkspaceWriteOutcome, "WorkspaceWriteOutcome");
crate::model_pydantic_schema!(PyWorkspaceWriteOutcome);

frozen_py_model!(
    PyWorkspaceHit,
    "WorkspaceHit",
    "protocore.contracts.workspace",
    core::WorkspaceHit,
    interned = [],
    host = [],
    validate = checked,
    hooks = WorkspaceHitHooks,
);
crate::model_class_meta!(PyWorkspaceHit, "WorkspaceHit");
crate::model_pydantic_schema!(PyWorkspaceHit);

#[pymethods]
impl PyWorkspaceScopeRef {
    /// `(scope_value, scope_key)` — the canonical storage key fragment.
    fn as_tuple<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let scope = slf.getattr("scope")?.getattr("value")?;
        let key = slf.getattr("scope_key")?;
        PyTuple::new(slf.py(), [scope, key])
    }
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    if name != "DEFAULT_WORKSPACE_LIFECYCLE" {
        return Ok(None);
    }
    let lifecycle = facade_attr(py, MODULE, "WorkspaceLifecycle")?;
    let member = match core::DEFAULT_WORKSPACE_LIFECYCLE {
        core::WorkspaceLifecycle::Scratch => "scratch",
        core::WorkspaceLifecycle::Durable => "durable",
    };
    Ok(Some(lifecycle.getattr(member)?.unbind()))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyWorkspaceScopeRef>()?;
    ns.add_class::<PyWorkspaceUnit>()?;
    ns.add_class::<PyWorkspaceWriteOutcome>()?;
    ns.add_class::<PyWorkspaceHit>()?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
