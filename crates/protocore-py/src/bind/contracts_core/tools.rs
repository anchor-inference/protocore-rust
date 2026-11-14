// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.tools`: `ToolContext`, the metadata-key sets and the
//! three ways the core reads the bag.
//!
//! `ToolContext` is the pin's frozen model over a document of its own: the
//! scope ids, the evidence provenance and the metadata as data. `run_state`
//! is a host field (the run's own `RunScopedState`, held by reference, so
//! `ctx.run_state is state`), and `metadata` is a mirrored `dict[str, Any]`:
//! the caller's objects (a budget permit, a datetime) are held as given while
//! the document keeps what of them is data.

use protocore::contracts::evidence::ToolEvidenceContext;
use protocore::contracts::tools::{
    CORE_STAMPED_TOOL_CONTEXT_METADATA_KEYS, CORE_TOOL_CONTEXT_METADATA_KEYS,
};
use protocore::contracts::types::ContractModel;
use pyo3::exceptions::PyKeyError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet};
use pyo3::wrap_pyfunction;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::bind::contracts_core::support::{chain_lazy, getattr_opt};
use crate::bind::leaves::add_function;
use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.tools";

/// The data of a `ToolContext`: everything but `run_state`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolContextDoc {
    pub tenant_id: String,
    pub run_id: String,
    pub session_id: String,
    #[serde(default)]
    pub work_scope: String,
    #[serde(default)]
    pub evidence: Option<ToolEvidenceContext>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

impl ContractModel for ToolContextDoc {
    /// The evidence provenance is a model of the pin's with checks of its own
    /// (a root origin at depth 0, a producer binding that names itself).
    fn validate(&self) -> Result<(), String> {
        match &self.evidence {
            Some(evidence) => evidence.validate(),
            None => Ok(()),
        }
    }
}

fn checked(value: &ToolContextDoc) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyToolContext,
    "ToolContext",
    "protocore.contracts.tools",
    ToolContextDoc,
    interned = [],
    host = ["run_state"],
    validate = checked,
    hooks = ToolContextHooks,
    mirror = ["metadata"],
);
crate::model_class_meta!(PyToolContext, "ToolContext");
crate::model_pydantic_schema!(PyToolContext);

/// What the pin's field types refuse that the document cannot see: a
/// `run_state` that is not a `RunScopedState` (a host field) and a metadata
/// key that is not text.
struct ToolContextHooks;

impl crate::types::model::ModelHooks<PyToolContext> for ToolContextHooks {
    fn build(py: Python<'_>, kwargs: &Bound<'_, PyDict>) -> Option<PyResult<PyToolContext>> {
        let refuse = |message: &str| {
            Some(Err(crate::types::pydantic::pydantic_validation_error(
                py,
                "ToolContext",
                message,
            )))
        };
        if let Ok(Some(state)) = kwargs.get_item("run_state")
            && !state.is_none()
        {
            let class = crate::bind::leaves::facade_attr(
                py,
                "protocore.contracts.run_state",
                "RunScopedState",
            )
            .ok()?;
            if !state.is_instance(&class).ok()? {
                return refuse("run_state: Input should be an instance of RunScopedState");
            }
        }
        if let Ok(Some(metadata)) = kwargs.get_item("metadata")
            && let Ok(mapping) = metadata.cast::<PyDict>()
            && mapping
                .keys()
                .iter()
                .any(|key| !key.is_instance_of::<pyo3::types::PyString>())
        {
            return refuse("metadata: Input should be a valid string");
        }
        None
    }
}

fn declared(key: &Bound<'_, PyAny>) -> PyResult<()> {
    // `key in frozenset` hashes the key first.
    crate::types::interpreter::hash_as_set_element(key)?;
    let known = CORE_TOOL_CONTEXT_METADATA_KEYS
        .iter()
        .any(|name| key.eq(*name).unwrap_or(false));
    if known {
        return Ok(());
    }
    Err(PyKeyError::new_err(format!(
        "{} is not a metadata key the core declares; add it to CORE_TOOL_CONTEXT_METADATA_KEYS if the core is to read it",
        key.repr()?
    )))
}

/// `(context.metadata or {})`.
fn bag<'py>(context: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let metadata = context.getattr("metadata")?;
    if metadata.is_truthy()? {
        Ok(metadata)
    } else {
        Ok(PyDict::new(context.py()).into_any())
    }
}

/// The value a host put under `key`, or `default`.
#[pyfunction]
#[pyo3(signature = (context, key, default=None))]
fn read_metadata<'py>(
    context: &Bound<'py, PyAny>,
    key: &Bound<'py, PyAny>,
    default: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    declared(key)?;
    let default = default.unwrap_or_else(|| context.py().None().into_bound(context.py()));
    bag(context)?.call_method1("get", (key, default))
}

/// Whether the host stated anything at all under `key`.
#[pyfunction]
fn has_metadata(context: &Bound<'_, PyAny>, key: &Bound<'_, PyAny>) -> PyResult<bool> {
    declared(key)?;
    bag(context)?.contains(key)
}

/// A mutable copy of the whole bag.
#[pyfunction]
fn copy_metadata<'py>(context: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = context.py();
    py.get_type::<PyDict>()
        .call1((context.getattr("metadata")?,))
}

/// Whether `tool` says its output comes from outside the run.
#[pyfunction]
fn is_untrusted_tool(tool: &Bound<'_, PyAny>) -> PyResult<bool> {
    match getattr_opt(tool, "output_trust")? {
        Some(trust) => trust.eq("untrusted"),
        None => Ok(false),
    }
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "CORE_TOOL_CONTEXT_METADATA_KEYS" => Some(
            PyFrozenSet::new(py, CORE_TOOL_CONTEXT_METADATA_KEYS.iter().copied())?
                .into_any()
                .unbind(),
        ),
        "CORE_STAMPED_TOOL_CONTEXT_METADATA_KEYS" => Some(
            PyFrozenSet::new(py, CORE_STAMPED_TOOL_CONTEXT_METADATA_KEYS.iter().copied())?
                .into_any()
                .unbind(),
        ),
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyToolContext>()?;
    add_function(&ns, MODULE, wrap_pyfunction!(read_metadata, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(has_metadata, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(copy_metadata, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(is_untrusted_tool, &ns)?)?;
    chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
