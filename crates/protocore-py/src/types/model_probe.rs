// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A probe of the model base, under a private name.
//!
//! `protocore._rs._ModelProbe` is the model base (`frozen_py_model!` with the
//! catalog's declarations) applied to the declaration of
//! `protocore.contracts.types.ToolCallRecord`, so the binding's tests can ask
//! it what they ask the pin's own class and compare the answers. It is not
//! the package's `ToolCallRecord`: the facade keeps that a stand-in until the
//! area that owns the contract builds it, and nothing outside the tests
//! names the probe. The pin's field validator (a cap on `arguments_json`) is
//! the owner's to translate; the probe has none.
//!
//! `_LoopConstantsProbe` (the base on 262 fields), `_InvariantProbe` and
//! `_GroupInvariantProbe` (a callable field, a validator, a subclass) are
//! the same for `protocore.contracts.config` and `runtime_constants`.
//!
//! `_catalog_json_schema(name)` and `_catalog_model_fields(name)` answer
//! from the catalog for any model of the pin, so the tests compare the
//! catalog with the pin's classes model by model.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};
use serde::{Deserialize, Serialize};

use crate::frozen_py_model;

/// The fields of `ToolCallRecord`, as the pin declares them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename = "ToolCallRecord")]
pub struct ToolCallRecord {
    tool_call_id: String,
    name: String,
    arguments_json: String,
    success: bool,
    #[serde(default)]
    duration_ms: i64,
    #[serde(default)]
    error: Option<String>,
}

frozen_py_model!(
    PyModelProbe,
    "ToolCallRecord",
    "protocore._rs",
    ToolCallRecord
);

crate::model_class_meta!(PyModelProbe, "ToolCallRecord");

fn zero(py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(0_i64.into_pyobject(py)?.into_any().unbind())
}

// The same record with two private attributes, frozen and mutable: a
// `PrivateAttr(default_factory=dict)` and one with a plain default.
frozen_py_model!(
    PyPrivateProbe,
    "ToolCallRecord",
    "protocore._rs",
    ToolCallRecord,
    interned = [],
    host = [],
    private = [("_log", crate::types::model::empty_dict), ("_count", zero)],
);

crate::model_class_meta!(PyPrivateProbe, "ToolCallRecord");

// The same record, mutable, with no private attribute.
frozen_py_model!(
    PyMutableProbe,
    "ToolCallRecord",
    "protocore._rs",
    ToolCallRecord,
    interned = [],
    host = [],
    mutable = true,
);

crate::model_class_meta!(PyMutableProbe, "ToolCallRecord");

frozen_py_model!(
    PyPrivateMutableProbe,
    "ToolCallRecord",
    "protocore._rs",
    ToolCallRecord,
    interned = [],
    host = [],
    mutable = true,
    private = [("_log", crate::types::model::empty_dict), ("_count", zero)],
);

crate::model_class_meta!(PyPrivateMutableProbe, "ToolCallRecord");

// `Event` with its `payload` frozen the way a pin's `freeze_json` validator
// freezes a field.
frozen_py_model!(
    PyFrozenJsonProbe,
    "Event",
    "protocore._rs",
    protocore::contracts::types::Event,
    interned = [],
    host = [],
    frozen_json = ["payload"],
);

crate::model_class_meta!(PyFrozenJsonProbe, "Event");

// A model with a field that has a serialiser of its own (`content`), and two
// that hold it, for the dump keyword that measures fields against their
// defaults.
frozen_py_model!(
    PyWorkspaceUnitProbe,
    "WorkspaceUnit",
    "protocore._rs",
    protocore::contracts::workspace::WorkspaceUnit,
    interned = [],
    host = [],
    serialized = ["content"],
);

crate::model_class_meta!(PyWorkspaceUnitProbe, "WorkspaceUnit");

frozen_py_model!(
    PyWorkspaceHitProbe,
    "WorkspaceHit",
    "protocore._rs",
    protocore::contracts::workspace::WorkspaceHit,
    interned = [],
    host = [],
);

crate::model_class_meta!(PyWorkspaceHitProbe, "WorkspaceHit");

frozen_py_model!(
    PyWorkspaceWriteOutcomeProbe,
    "WorkspaceWriteOutcome",
    "protocore._rs",
    protocore::contracts::workspace::WorkspaceWriteOutcome,
    interned = [],
    host = [],
);

crate::model_class_meta!(PyWorkspaceWriteOutcomeProbe, "WorkspaceWriteOutcome");

/// `LoopConstants` held as its document, for timing the model base on a
/// model of 262 fields: every field is read off the document the
/// constructor validated, so the probe measures the base, not a port of the
/// model (which is its area's).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LoopConstantsDocument(serde_json::Map<String, serde_json::Value>);

frozen_py_model!(
    PyLoopConstantsProbe,
    "LoopConstants",
    "protocore._rs",
    LoopConstantsDocument
);

/// `protocore.contracts.config._Invariant` without its methods: a host
/// field (`predicate`, a callable, `exclude=True`) and the model's validator
/// as the `validate` function.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invariant {
    key: String,
    fields: Vec<String>,
    message: String,
}

fn invariant_checks(value: &Invariant) -> Result<(), String> {
    if value.key.is_empty() || value.message.is_empty() {
        return Err("String should have at least 1 character".to_string());
    }
    if value.fields.len() < 2 {
        return Err(format!(
            "{}: a relationship relates at least two constants",
            value.key
        ));
    }
    let mut seen = value.fields.clone();
    seen.sort();
    seen.dedup();
    if seen.len() != value.fields.len() {
        return Err(format!("{}: a constant is related to itself", value.key));
    }
    Ok(())
}

frozen_py_model!(
    PyInvariantProbe,
    "_Invariant",
    "protocore._rs",
    Invariant,
    interned = [],
    host = ["predicate"],
    validate = invariant_checks,
);

crate::model_class_meta!(PyInvariantProbe, "_Invariant");

// `GroupInvariant(_Invariant)`: a subclass that adds no field.
frozen_py_model!(
    PyGroupInvariantProbe,
    "GroupInvariant",
    "protocore._rs",
    Invariant,
    interned = [],
    host = ["predicate"],
    validate = invariant_checks,
    extends = PyInvariantProbe,
);

crate::model_class_meta!(PyGroupInvariantProbe, "GroupInvariant");

/// The schema the catalog gives for the pin's model `name`, `$defs` and all:
/// what `model_json_schema()` answers on a native model of that name.
#[pyfunction]
fn _catalog_json_schema(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    crate::types::model_meta::json_schema(py, name)
}

/// The `model_fields` the catalog gives for the pin's model `name`.
#[pyfunction]
fn _catalog_model_fields(py: Python<'_>, name: &str) -> PyResult<Py<PyDict>> {
    crate::types::model_meta::declared_fields(py, name)
}

/// A dumped value read as `annotation` declares it (`None` where the dump
/// already holds what the annotation asks for).
#[pyfunction]
fn _read_annotated(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    annotation: &str,
) -> PyResult<Option<Py<PyAny>>> {
    crate::types::model_meta::read_annotated(py, value, annotation)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("_ModelProbe", m.py().get_type::<PyModelProbe>())?;
    m.add(
        "_LoopConstantsProbe",
        m.py().get_type::<PyLoopConstantsProbe>(),
    )?;
    m.add("_FrozenJsonProbe", m.py().get_type::<PyFrozenJsonProbe>())?;
    m.add(
        "_WorkspaceUnitProbe",
        m.py().get_type::<PyWorkspaceUnitProbe>(),
    )?;
    m.add(
        "_WorkspaceHitProbe",
        m.py().get_type::<PyWorkspaceHitProbe>(),
    )?;
    m.add(
        "_WorkspaceWriteOutcomeProbe",
        m.py().get_type::<PyWorkspaceWriteOutcomeProbe>(),
    )?;
    m.add("_MutableProbe", m.py().get_type::<PyMutableProbe>())?;
    m.add("_PrivateProbe", m.py().get_type::<PyPrivateProbe>())?;
    m.add(
        "_PrivateMutableProbe",
        m.py().get_type::<PyPrivateMutableProbe>(),
    )?;
    m.add("_InvariantProbe", m.py().get_type::<PyInvariantProbe>())?;
    m.add(
        "_GroupInvariantProbe",
        m.py().get_type::<PyGroupInvariantProbe>(),
    )?;
    m.add_function(wrap_pyfunction!(_catalog_json_schema, m)?)?;
    m.add_function(wrap_pyfunction!(_catalog_model_fields, m)?)?;
    m.add_function(wrap_pyfunction!(_read_annotated, m)?)?;
    Ok(())
}
