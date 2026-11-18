// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.config`: the descriptor models, the relationships
//! the loop ships, and the reflection of a declaring model into a group.
//!
//! The descriptor and relationship models are the model base over the
//! crate's data (`protocore::contracts::config`); what a host hands over as a
//! live object - an annotation, a default of any type, a predicate - is held
//! as that object (a host field). The group and the registry are in
//! `registry.rs`.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyDict, PyFloat, PyFrozenSet, PyInt, PyModule, PyString, PyTuple, PyType,
};
use serde::{Deserialize, Serialize};

use protocore::contracts::config::{
    self as data, Accepted, Checked, DECLARED_FACETS, FALSE_WORDS, LOOP_GROUP_KEY,
    OVERHEAD_RATIO_FIELDS, SpecData, TRUE_WORDS,
};

use crate::frozen_py_model;
use crate::types::pydantic::json_to_py;

pub(super) const MODULE: &str = "protocore.contracts.config";

/// One of the exception classes the module declares (the facade carries
/// them as written), raised with `message`.
pub(super) fn contract_error(py: Python<'_>, class: &str, message: String) -> PyErr {
    let built = py
        .import(MODULE)
        .and_then(|module| module.getattr(class))
        .and_then(|kind| kind.call1((message.clone(),)));
    match built {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}

/// The module's logger, `logging.getLogger("protocore.contracts.config")`.
pub(super) fn logger(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    py.import("logging")?.call_method1("getLogger", (MODULE,))
}

// ---- ConstantSpec -------------------------------------------------------

/// What a `ConstantSpec` holds besides its live annotation and default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpecValue(SpecData);

fn spec_checks(value: &SpecValue) -> Result<(), String> {
    value.0.validate()
}

frozen_py_model!(
    PyConstantSpec,
    "ConstantSpec",
    "protocore.contracts.config",
    SpecValue,
    interned = [],
    host = ["annotation", "default"],
    validate = spec_checks,
);

crate::model_class_meta!(PyConstantSpec, "ConstantSpec");
crate::model_pydantic_schema!(PyConstantSpec);

/// A Python value as the descriptor check sees it.
fn checked<'a>(
    value: &Bound<'_, PyAny>,
    text: &'a mut String,
    shape: &'a mut String,
) -> PyResult<Checked<'a>> {
    if value.is_instance_of::<PyBool>() {
        return Ok(Checked::Bool(value.is_truthy()?));
    }
    if value.is_instance_of::<PyInt>()
        && let Ok(int) = value.extract::<i64>()
    {
        return Ok(Checked::Int(int));
    }
    if value.is_instance_of::<PyFloat>() {
        return Ok(Checked::Float(value.extract::<f64>()?));
    }
    if value.is_instance_of::<PyString>() {
        *text = value.extract::<String>()?;
        return Ok(Checked::Str(text));
    }
    *shape = value.get_type().name()?.to_string();
    Ok(Checked::Other(shape))
}

#[pymethods]
impl PyConstantSpec {
    /// Whether this constant is offered to an operator at all.
    #[getter]
    fn has_catalogue_row(&self) -> bool {
        self.inner.0.has_catalogue_row()
    }

    /// Read a stored string as this constant's declared shape.
    fn coerce(&self, py: Python<'_>, raw: Option<&str>) -> PyResult<Py<PyAny>> {
        let spec = &self.inner.0;
        match data::coerce(spec.kind, &spec.name, raw) {
            Ok(None) => Ok(py.None()),
            Ok(Some(value)) => json_to_py(py, &value),
            Err(message) => Err(contract_error(py, "ConstantValueError", message)),
        }
    }

    /// Return `value` if this constant admits it, else raise.
    fn validate_value(&self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let (mut text, mut shape) = (String::new(), String::new());
        let seen = checked(&value, &mut text, &mut shape)?;
        match data::validate_value(&self.inner.0, &seen) {
            Ok(Accepted::AsGiven) => Ok(value.unbind()),
            Ok(Accepted::Float(number)) => Ok(PyFloat::new(py, number).into_any().unbind()),
            Err(message) => Err(contract_error(py, "ConstantValueError", message)),
        }
    }
}

impl PyConstantSpec {
    pub(super) fn data(&self) -> &SpecData {
        &self.inner.0
    }
}

/// The class `ConstantSpec`.
pub(super) fn spec_class(py: Python<'_>) -> Bound<'_, PyType> {
    py.get_type::<PyConstantSpec>()
}

/// The descriptor data of a `ConstantSpec` object.
pub(super) fn spec_data(spec: &Bound<'_, PyAny>) -> PyResult<SpecData> {
    Ok(spec.cast::<PyConstantSpec>()?.get().data().clone())
}

// ---- InvariantViolation -------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViolationValue {
    key: String,
    fields: Vec<String>,
    message: String,
}

fn violation_checks(value: &ViolationValue) -> Result<(), String> {
    for (field, text) in [("key", &value.key), ("message", &value.message)] {
        if text.is_empty() {
            return Err(format!("{field}: String should have at least 1 character"));
        }
    }
    Ok(())
}

frozen_py_model!(
    PyInvariantViolation,
    "InvariantViolation",
    "protocore.contracts.config",
    ViolationValue,
    interned = [],
    host = [],
    validate = violation_checks,
);

crate::model_class_meta!(PyInvariantViolation, "InvariantViolation");
crate::model_pydantic_schema!(PyInvariantViolation);

/// A violation of the relationship `key` over `fields`.
pub(super) fn violation<'py>(
    py: Python<'py>,
    key: &str,
    fields: &Bound<'py, PyAny>,
    message: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("key", key)?;
    kwargs.set_item("fields", fields)?;
    kwargs.set_item("message", message)?;
    py.get_type::<PyInvariantViolation>()
        .call((), Some(&kwargs))
}

// ---- _Invariant, GroupInvariant, CrossGroupInvariant ---------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvariantValue {
    key: String,
    fields: Vec<String>,
    message: String,
}

fn invariant_checks(value: &InvariantValue) -> Result<(), String> {
    data::validate_invariant(&value.key, &value.message, &value.fields)
}

frozen_py_model!(
    PyInvariant,
    "_Invariant",
    "protocore.contracts.config",
    InvariantValue,
    interned = [],
    host = ["predicate"],
    validate = invariant_checks,
);

crate::model_class_meta!(PyInvariant, "_Invariant");
crate::model_pydantic_schema!(PyInvariant);

#[pymethods]
impl PyInvariant {
    /// The callable that answers this relationship, or raise.
    fn resolved_predicate(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(predicate) = self.host_fields().get(py, "predicate")
            && !predicate.is_none()
        {
            return Ok(predicate.unbind());
        }
        let known = py.import(MODULE)?.getattr("KNOWN_PREDICATES")?;
        match known.call_method1("get", (self.inner.key.as_str(),))? {
            found if !found.is_none() => Ok(found.unbind()),
            _ => Err(contract_error(
                py,
                "UnknownInvariantError",
                format!(
                    "relationship {} arrived without a predicate and this build knows no \
                     predicate by that key; it cannot be evaluated",
                    data::python_str_repr(&self.inner.key)
                ),
            )),
        }
    }

    /// Return a violation when `values` break this relationship.
    fn check(slf: &Bound<'_, Self>, values: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let this = slf.get();
        for field in &this.inner.fields {
            if !values.contains(field.as_str())? {
                return Ok(py.None());
            }
        }
        let predicate = slf.call_method0("resolved_predicate")?;
        if predicate.call1((values,))?.is_truthy()? {
            return Ok(py.None());
        }
        let fields = slf.getattr("fields")?;
        Ok(violation(py, &this.inner.key, &fields, &this.inner.message)?.unbind())
    }
}

frozen_py_model!(
    PyGroupInvariant,
    "GroupInvariant",
    "protocore.contracts.config",
    InvariantValue,
    interned = [],
    host = ["predicate"],
    validate = invariant_checks,
    extends = PyInvariant,
);

crate::model_class_meta!(PyGroupInvariant, "GroupInvariant");
crate::model_pydantic_schema!(PyGroupInvariant);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrossInvariantValue {
    key: String,
    fields: Vec<String>,
    message: String,
    groups: Vec<String>,
}

fn cross_checks(value: &CrossInvariantValue) -> Result<(), String> {
    data::validate_invariant(&value.key, &value.message, &value.fields)?;
    data::validate_span(&value.key, &value.groups)
}

frozen_py_model!(
    PyCrossGroupInvariant,
    "CrossGroupInvariant",
    "protocore.contracts.config",
    CrossInvariantValue,
    interned = [],
    host = ["predicate"],
    validate = cross_checks,
    extends = PyInvariant,
);

crate::model_class_meta!(PyCrossGroupInvariant, "CrossGroupInvariant");
crate::model_pydantic_schema!(PyCrossGroupInvariant);

/// The class `GroupInvariant`.
pub(super) fn group_invariant_class(py: Python<'_>) -> Bound<'_, PyType> {
    py.get_type::<PyGroupInvariant>()
}

/// `(key, fields)` of a relationship object, as the group's rules read it.
pub(super) fn invariant_shape(invariant: &Bound<'_, PyAny>) -> PyResult<(String, Vec<String>)> {
    let base = invariant.cast::<PyInvariant>()?.get();
    Ok((base.inner.key.clone(), base.inner.fields.clone()))
}

// ---- SpecOverlay --------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayValue {
    #[serde(default)]
    not_a_lever: IndexMap<String, String>,
    #[serde(default)]
    read_only: Vec<String>,
    #[serde(default)]
    categories: IndexMap<String, String>,
    #[serde(default)]
    units: IndexMap<String, String>,
    #[serde(default)]
    zero_means_unlimited: Vec<String>,
}

frozen_py_model!(
    PySpecOverlay,
    "SpecOverlay",
    "protocore.contracts.config",
    OverlayValue
);

crate::model_class_meta!(PySpecOverlay, "SpecOverlay");
crate::model_pydantic_schema!(PySpecOverlay);

#[pymethods]
impl PySpecOverlay {
    /// The facets this overlay states for `name`, if any.
    fn facets_for<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyDict>> {
        let overlay = &self.inner;
        let stated = PyDict::new(py);
        if let Some(reason) = overlay.not_a_lever.get(name) {
            stated.set_item("not_a_lever", reason)?;
            stated.set_item("editable", false)?;
        } else if overlay.read_only.iter().any(|n| n == name) {
            stated.set_item("editable", false)?;
        }
        if let Some(category) = overlay.categories.get(name) {
            stated.set_item("category", category)?;
        }
        if let Some(unit) = overlay.units.get(name) {
            stated.set_item("unit", unit)?;
        }
        if overlay.zero_means_unlimited.iter().any(|n| n == name) {
            stated.set_item("zero_means_unlimited", true)?;
        }
        Ok(stated)
    }
}

// ---- The relationships the loop ships -------------------------------------

/// A relationship between two of the loop's constants, as a callable over a
/// mapping of values: the reference's `lambda v: v[a] < v[b]` (or `>=`),
/// compared the way Python compares them.
#[pyclass(frozen, name = "_LoopRelation", module = "protocore.contracts.config")]
struct LoopRelation {
    left: &'static str,
    right: &'static str,
    at_least: bool,
}

#[pymethods]
impl LoopRelation {
    fn __call__(&self, values: &Bound<'_, PyAny>) -> PyResult<bool> {
        let left = values.get_item(self.left)?;
        let right = values.get_item(self.right)?;
        if self.at_least {
            left.ge(right)
        } else {
            left.lt(right)
        }
    }
}

fn float_of(values: &Bound<'_, PyAny>, name: &str) -> PyResult<f64> {
    let value = values.get_item(name)?;
    let py = values.py();
    py.get_type::<PyFloat>().call1((value,))?.extract()
}

/// The five overhead budgets leave room for history.
#[pyfunction]
fn _overhead_leaves_room(values: &Bound<'_, PyAny>) -> PyResult<bool> {
    // `sum(...)` starts from the int 0; adding a float to it is exact.
    let mut total = 0.0;
    for field in OVERHEAD_RATIO_FIELDS {
        total += float_of(values, field)?;
    }
    Ok(total < 1.0)
}

/// The backoff ceiling is not below its base while backoff is on.
#[pyfunction]
fn _backoff_ceiling_above_base(values: &Bound<'_, PyAny>) -> PyResult<bool> {
    let base = float_of(values, "resilience_backoff_base_seconds")?;
    let ceiling = float_of(values, "resilience_backoff_max_seconds")?;
    Ok(!(base > 0.0 && ceiling > 0.0) || ceiling >= base)
}

/// `type(value).__name__`.
#[pyfunction]
fn _shape(value: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(value.get_type().name()?.to_string())
}

/// The loop's relationships: key, fields, message, and the callable.
fn loop_invariants<'py>(
    py: Python<'py>,
    module: &Bound<'py, PyModule>,
) -> PyResult<Bound<'py, PyTuple>> {
    let relation =
        |left: &'static str, right: &'static str, at_least: bool| -> PyResult<Py<PyAny>> {
            Ok(Py::new(
                py,
                LoopRelation {
                    left,
                    right,
                    at_least,
                },
            )?
            .into_any())
        };
    let rows: [(&str, Bound<'py, PyTuple>, &str, Py<PyAny>); 6] = [
        (
            "loop.compaction_trigger_below_emergency",
            PyTuple::new(
                py,
                ["compaction_trigger_ratio", "compaction_emergency_ratio"],
            )?,
            "compaction_trigger_ratio must be < compaction_emergency_ratio",
            relation(
                "compaction_trigger_ratio",
                "compaction_emergency_ratio",
                false,
            )?,
        ),
        (
            "loop.request_context_safety_below_window",
            PyTuple::new(
                py,
                ["request_context_safety_tokens", "model_context_window"],
            )?,
            "request_context_safety_tokens must be < model_context_window",
            relation(
                "request_context_safety_tokens",
                "model_context_window",
                false,
            )?,
        ),
        (
            "loop.overhead_leaves_room_for_history",
            PyTuple::new(py, OVERHEAD_RATIO_FIELDS)?,
            "system + skill + tool + user budgets must sum to < 1.0",
            module.getattr("_overhead_leaves_room")?.unbind(),
        ),
        (
            "loop.stall_below_idle",
            PyTuple::new(
                py,
                [
                    "llm_stream_stall_threshold_seconds",
                    "llm_stream_idle_timeout_seconds",
                ],
            )?,
            "llm_stream_stall_threshold_seconds must be < llm_stream_idle_timeout_seconds",
            relation(
                "llm_stream_stall_threshold_seconds",
                "llm_stream_idle_timeout_seconds",
                false,
            )?,
        ),
        (
            "loop.reasoning_idle_only_widens",
            PyTuple::new(
                py,
                [
                    "llm_stream_reasoning_idle_timeout_seconds",
                    "llm_stream_idle_timeout_seconds",
                ],
            )?,
            "llm_stream_reasoning_idle_timeout_seconds must be >= llm_stream_idle_timeout_seconds",
            relation(
                "llm_stream_reasoning_idle_timeout_seconds",
                "llm_stream_idle_timeout_seconds",
                true,
            )?,
        ),
        (
            "loop.backoff_ceiling_above_base",
            PyTuple::new(
                py,
                [
                    "resilience_backoff_max_seconds",
                    "resilience_backoff_base_seconds",
                ],
            )?,
            "resilience_backoff_max_seconds must be >= resilience_backoff_base_seconds when backoff is enabled",
            module.getattr("_backoff_ceiling_above_base")?.unbind(),
        ),
    ];
    let class = py.get_type::<PyGroupInvariant>();
    let mut built = Vec::with_capacity(rows.len());
    for (key, fields, message, predicate) in rows {
        let kwargs = PyDict::new(py);
        kwargs.set_item("key", key)?;
        kwargs.set_item("fields", fields)?;
        kwargs.set_item("message", message)?;
        kwargs.set_item("predicate", predicate)?;
        built.push(class.call((), Some(&kwargs))?);
    }
    PyTuple::new(py, built)
}

// ---- Reflection -----------------------------------------------------------

fn typing<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import("typing")?.getattr(name)
}

fn is_literal(annotation: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = annotation.py();
    let origin = typing(py, "get_origin")?.call1((annotation,))?;
    Ok(origin.is(&typing(py, "Literal")?))
}

/// The closed set of text values of a `Literal`, if it is one of text.
fn literal_texts<'py>(annotation: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyTuple>>> {
    if !is_literal(annotation)? {
        return Ok(None);
    }
    let args = typing(annotation.py(), "get_args")?
        .call1((annotation,))?
        .cast_into::<PyTuple>()?;
    for value in args.iter() {
        if !value.is_instance_of::<PyString>() {
            return Ok(None);
        }
    }
    Ok(Some(args))
}

/// The wire shape of one declared annotation.
#[pyfunction]
fn _kind_of(annotation: &Bound<'_, PyAny>) -> PyResult<&'static str> {
    let py = annotation.py();
    let builtins = py.import("builtins")?;
    for (name, kind) in [
        ("bool", "bool"),
        ("int", "int"),
        ("float", "float"),
        ("str", "str"),
    ] {
        if annotation.is(&builtins.getattr(name)?) {
            return Ok(kind);
        }
    }
    if is_literal(annotation)? {
        return Ok(if literal_texts(annotation)?.is_some() {
            "str"
        } else {
            "json"
        });
    }
    Ok("json")
}

fn bounds_type(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    py.import("protocore._rs.contracts.config")?
        .getattr("_Bounds")
}

/// The lowest and highest accepted value the annotation carries, if any.
#[pyfunction]
fn _bounds_of<'py>(field: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = field.py();
    let mut minimum: Option<f64> = None;
    let mut maximum: Option<f64> = None;
    let (mut exclusive_minimum, mut exclusive_maximum) = (false, false);
    let attribute = |constraint: &Bound<'py, PyAny>, name: &str| -> PyResult<Option<f64>> {
        match constraint.getattr(name) {
            Ok(value) if !value.is_none() => {
                Ok(Some(py.get_type::<PyFloat>().call1((value,))?.extract()?))
            }
            _ => Ok(None),
        }
    };
    for constraint in field.getattr("metadata")?.try_iter()? {
        let constraint = constraint?;
        if let Some(lower) = attribute(&constraint, "ge")? {
            (minimum, exclusive_minimum) = (Some(lower), false);
        } else if let Some(lower) = attribute(&constraint, "gt")? {
            (minimum, exclusive_minimum) = (Some(lower), true);
        }
        if let Some(upper) = attribute(&constraint, "le")? {
            (maximum, exclusive_maximum) = (Some(upper), false);
        } else if let Some(upper) = attribute(&constraint, "lt")? {
            (maximum, exclusive_maximum) = (Some(upper), true);
        }
    }
    bounds_type(py)?.call1((minimum, maximum, exclusive_minimum, exclusive_maximum))
}

/// How the declaration spells an annotation, for a reader in another process.
#[pyfunction]
fn _annotation_repr(annotation: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if annotation.is_none() {
        return Ok(None);
    }
    if annotation.is_instance_of::<PyType>() {
        return Ok(Some(annotation.getattr("__name__")?.extract()?));
    }
    Ok(Some(annotation.str()?.to_string()))
}

/// The closed value set of an enumeration annotation, if it is one.
#[pyfunction]
fn _allowed_values_of<'py>(
    annotation: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyTuple>>> {
    let Some(values) = literal_texts(annotation)? else {
        return Ok(None);
    };
    let mut texts = Vec::with_capacity(values.len());
    for value in values.iter() {
        texts.push(value.str()?);
    }
    Ok(Some(PyTuple::new(annotation.py(), texts)?))
}

/// The facets a field states about itself in `json_schema_extra`.
#[pyfunction]
fn _declared_facets<'py>(field: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyDict>> {
    let py = field.py();
    let stated = PyDict::new(py);
    let extra = field.getattr("json_schema_extra")?;
    let Ok(extra) = extra.cast::<PyDict>() else {
        return Ok(stated);
    };
    for name in DECLARED_FACETS {
        if let Some(value) = extra.get_item(name)? {
            stated.set_item(name, value)?;
        }
    }
    Ok(stated)
}

/// Build a descriptor from one declared field of a snapshot model.
#[pyfunction]
#[pyo3(signature = (name, field, group, owner, overlay=None))]
fn spec_from_field<'py>(
    name: &str,
    field: &Bound<'py, PyAny>,
    group: &str,
    owner: &str,
    overlay: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = field.py();
    let annotation = field.getattr("annotation")?;
    let bounds = _bounds_of(field)?;
    let facets = _declared_facets(field)?;
    let overlay = match overlay {
        Some(given) if !given.is_none() => given,
        _ => py.get_type::<PySpecOverlay>().call0()?,
    };
    facets.update(
        overlay
            .call_method1("facets_for", (name,))?
            .cast::<PyDict>()?
            .as_mapping(),
    )?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("name", name)?;
    kwargs.set_item("kind", _kind_of(&annotation)?)?;
    kwargs.set_item("annotation", &annotation)?;
    kwargs.set_item("annotation_repr", _annotation_repr(&annotation)?)?;
    let get_default = PyDict::new(py);
    get_default.set_item("call_default_factory", true)?;
    kwargs.set_item(
        "default",
        field.call_method("get_default", (), Some(&get_default))?,
    )?;
    let description = field.getattr("description")?;
    kwargs.set_item(
        "description",
        if description.is_truthy()? {
            description
        } else {
            PyString::new(py, "").into_any()
        },
    )?;
    kwargs.set_item("group", group)?;
    kwargs.set_item("owner", owner)?;
    kwargs.set_item("minimum", bounds.getattr("minimum")?)?;
    kwargs.set_item("maximum", bounds.getattr("maximum")?)?;
    kwargs.set_item("exclusive_minimum", bounds.getattr("exclusive_minimum")?)?;
    kwargs.set_item("exclusive_maximum", bounds.getattr("exclusive_maximum")?)?;
    kwargs.set_item("allowed_values", _allowed_values_of(&annotation)?)?;
    for (key, value) in facets.iter() {
        if kwargs.contains(&key)? {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "ConstantSpec() got multiple values for keyword argument {}",
                key.repr()?
            )));
        }
        kwargs.set_item(key, value)?;
    }
    spec_class(py).call((), Some(&kwargs))
}

/// Reflect a declaring model into a group, with no hand-written list.
#[pyfunction]
#[pyo3(signature = (model, *, key, owner, description="", provisional=false, overlay=None, invariants=None))]
#[allow(clippy::too_many_arguments)]
fn group_from_model<'py>(
    model: &Bound<'py, PyAny>,
    key: &str,
    owner: &str,
    description: &str,
    provisional: bool,
    overlay: Option<Bound<'py, PyAny>>,
    invariants: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = model.py();
    let mut specs = Vec::new();
    let mut held: Vec<String> = Vec::new();
    for item in model
        .getattr("model_fields")?
        .call_method0("items")?
        .try_iter()?
    {
        let (name, field): (String, Bound<'py, PyAny>) = item?.extract()?;
        specs.push(spec_from_field(&name, &field, key, owner, overlay.clone())?);
        held.push(name);
    }
    let invariants = match invariants {
        Some(given) if !given.is_none() => given,
        _ => {
            let mut chosen = Vec::new();
            let shipped = py.import(MODULE)?.getattr("GROUP_INVARIANTS")?;
            for group in shipped.call_method0("values")?.try_iter()? {
                for invariant in group?.try_iter()? {
                    let invariant = invariant?;
                    let (_, fields) = invariant_shape(&invariant)?;
                    if fields.iter().all(|field| held.contains(field)) {
                        chosen.push(invariant);
                    }
                }
            }
            PyTuple::new(py, chosen)?.into_any()
        }
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("key", key)?;
    kwargs.set_item("owner", owner)?;
    kwargs.set_item("description", description)?;
    kwargs.set_item("specs", PyTuple::new(py, specs)?)?;
    kwargs.set_item("invariants", invariants)?;
    kwargs.set_item("provisional", provisional)?;
    super::registry::group_class(py).call((), Some(&kwargs))
}

/// Reflect the loop's own snapshot model into its group.
#[pyfunction]
#[pyo3(signature = (model=None, *, provisional=false, overlay=None))]
fn build_loop_group<'py>(
    py: Python<'py>,
    model: Option<Bound<'py, PyAny>>,
    provisional: bool,
    overlay: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let model = match model {
        Some(given) => given,
        None => crate::types::runtime_constants::loop_constants_class(py).into_any(),
    };
    group_from_model(
        &model,
        LOOP_GROUP_KEY,
        "the loop",
        "Thresholds the loop reads, reflected from the snapshot model.",
        provisional,
        overlay,
        None,
    )
}

pub(super) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = rs.py();
    let module = crate::surface::namespace::module(rs, MODULE)?;
    module.add("logger", logger(py)?)?;
    module.add("_TRUE_WORDS", PyFrozenSet::new(py, TRUE_WORDS)?)?;
    module.add("_FALSE_WORDS", PyFrozenSet::new(py, FALSE_WORDS)?)?;
    module.add_function(wrap_pyfunction!(_shape, &module)?)?;
    module.add("ConstantSpec", py.get_type::<PyConstantSpec>())?;
    module.add("InvariantViolation", py.get_type::<PyInvariantViolation>())?;
    module.add("_Invariant", py.get_type::<PyInvariant>())?;
    module.add("GroupInvariant", py.get_type::<PyGroupInvariant>())?;
    module.add(
        "CrossGroupInvariant",
        py.get_type::<PyCrossGroupInvariant>(),
    )?;
    module.add(
        "_OVERHEAD_RATIO_FIELDS",
        PyTuple::new(py, OVERHEAD_RATIO_FIELDS)?,
    )?;
    module.add_function(wrap_pyfunction!(_overhead_leaves_room, &module)?)?;
    module.add_function(wrap_pyfunction!(_backoff_ceiling_above_base, &module)?)?;
    let shipped = loop_invariants(py, &module)?;
    let known = PyDict::new(py);
    for invariant in shipped.iter() {
        let (key, _) = invariant_shape(&invariant)?;
        known.set_item(
            key,
            invariant
                .cast::<PyInvariant>()?
                .get()
                .host_fields()
                .get(py, "predicate"),
        )?;
    }
    let groups = PyDict::new(py);
    groups.set_item(LOOP_GROUP_KEY, shipped)?;
    module.add("GROUP_INVARIANTS", groups)?;
    module.add("CROSS_GROUP_INVARIANTS", PyTuple::empty(py))?;
    module.add("KNOWN_PREDICATES", known)?;
    module.add("LOOP_GROUP_KEY", LOOP_GROUP_KEY)?;
    module.add_function(wrap_pyfunction!(_kind_of, &module)?)?;
    let bounds = py.import("collections")?.call_method(
        "namedtuple",
        (
            "_Bounds",
            [
                "minimum",
                "maximum",
                "exclusive_minimum",
                "exclusive_maximum",
            ],
        ),
        Some(&{
            let kwargs = PyDict::new(py);
            kwargs.set_item("defaults", (py.None(), py.None(), false, false))?;
            kwargs.set_item("module", MODULE)?;
            kwargs
        }),
    )?;
    module.add("_Bounds", bounds)?;
    module.add_function(wrap_pyfunction!(_bounds_of, &module)?)?;
    module.add_function(wrap_pyfunction!(_annotation_repr, &module)?)?;
    module.add_function(wrap_pyfunction!(_allowed_values_of, &module)?)?;
    module.add("DECLARED_FACETS", PyTuple::new(py, DECLARED_FACETS)?)?;
    module.add("SpecOverlay", py.get_type::<PySpecOverlay>())?;
    module.add_function(wrap_pyfunction!(_declared_facets, &module)?)?;
    module.add_function(wrap_pyfunction!(spec_from_field, &module)?)?;
    module.add_function(wrap_pyfunction!(group_from_model, &module)?)?;
    module.add_function(wrap_pyfunction!(build_loop_group, &module)?)?;
    Ok(())
}
