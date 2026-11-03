// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.evidence` under the model base, over the crate's
//! (`protocore::contracts::evidence`).

use protocore::contracts::evidence::{
    ArtifactDeclaration, CandidateBundle, CandidateReleasedProjection, CitationSpan,
    EvidenceLedger, EvidenceLedgerReference, EvidenceProducerBinding, EvidenceRecord,
    InheritedEvidencePrefix, RequirementsManifest, RunTreeOrigin, ToolEvidenceContext,
    VerificationCheckResult, VerificationFinding, VerificationLifecycle, VerificationReport,
    VerificationResourceUse,
};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use pyo3::wrap_pyfunction;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.evidence";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

/// A JSON-object field the pin canonicalises with `canonical_frozen_object`
/// (`requirements`, `metadata`). The Rust document holds JSON, which has no
/// `NaN` and no key but text, so what the pin refuses at the field (`NaN`,
/// `inf`, a value `json.dumps` cannot write, a key that is not a string) is
/// refused here, on the objects given, before the document is read.
trait JsonObjectField {
    const MODEL: &'static str;
    const FIELD: &'static str;
}

struct RequirementsField;
struct MetadataField;

impl JsonObjectField for RequirementsField {
    const MODEL: &'static str = "RequirementsManifest";
    const FIELD: &'static str = "requirements";
}

impl JsonObjectField for MetadataField {
    const MODEL: &'static str = "EvidenceRecord";
    const FIELD: &'static str = "metadata";
}

struct JsonObjectHooks<F>(std::marker::PhantomData<F>);

fn refuse_json_object<F: JsonObjectField>(
    py: Python<'_>,
    kwargs: &Bound<'_, PyDict>,
) -> PyResult<()> {
    let Some(value) = kwargs.get_item(F::FIELD)? else {
        return Ok(());
    };
    let mapping = py.import("collections.abc")?.getattr("Mapping")?;
    if !value.is_instance(&mapping)? {
        return Ok(());
    }
    for key in value.call_method0("keys")?.try_iter()? {
        if !key?.is_instance_of::<pyo3::types::PyString>() {
            return Err(crate::types::pydantic::pydantic_field_error(
                py,
                F::MODEL,
                F::FIELD,
                "Input should be a valid string",
            ));
        }
    }
    let name = pyo3::types::PyString::new(py, F::FIELD);
    match canonical_frozen_object(&value, name.as_any()) {
        Ok(_) => Ok(()),
        Err(error) if error.is_instance_of::<pyo3::exceptions::PyValueError>(py) => {
            Err(crate::types::pydantic::pydantic_field_error(
                py,
                F::MODEL,
                F::FIELD,
                &format!("{} must be JSON-compatible", F::FIELD),
            ))
        }
        Err(error) => Err(error),
    }
}

impl<F: JsonObjectField, T: pyo3::PyClass> crate::types::model::ModelHooks<T>
    for JsonObjectHooks<F>
{
    fn build(py: Python<'_>, kwargs: &Bound<'_, PyDict>) -> Option<PyResult<T>> {
        refuse_json_object::<F>(py, kwargs).err().map(Err)
    }
}

frozen_py_model!(
    PyRequirementsManifest,
    "RequirementsManifest",
    "protocore.contracts.evidence",
    RequirementsManifest,
    interned = [],
    host = [],
    validate = checked,
    hooks = JsonObjectHooks<RequirementsField>,
    frozen_json = ["requirements"],
    serialized = ["requirements"],
);
crate::model_class_meta!(PyRequirementsManifest, "RequirementsManifest");
crate::model_pydantic_schema!(PyRequirementsManifest);

frozen_py_model!(
    PyArtifactDeclaration,
    "ArtifactDeclaration",
    "protocore.contracts.evidence",
    ArtifactDeclaration,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyArtifactDeclaration, "ArtifactDeclaration");
crate::model_pydantic_schema!(PyArtifactDeclaration);

frozen_py_model!(
    PyCitationSpan,
    "CitationSpan",
    "protocore.contracts.evidence",
    CitationSpan,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyCitationSpan, "CitationSpan");
crate::model_pydantic_schema!(PyCitationSpan);

frozen_py_model!(
    PyRunTreeOrigin,
    "RunTreeOrigin",
    "protocore.contracts.evidence",
    RunTreeOrigin,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyRunTreeOrigin, "RunTreeOrigin");
crate::model_pydantic_schema!(PyRunTreeOrigin);

frozen_py_model!(
    PyEvidenceRecord,
    "EvidenceRecord",
    "protocore.contracts.evidence",
    EvidenceRecord,
    interned = [],
    host = [],
    validate = checked,
    hooks = JsonObjectHooks<MetadataField>,
    frozen_json = ["metadata"],
    serialized = ["metadata"],
);
crate::model_class_meta!(PyEvidenceRecord, "EvidenceRecord");
crate::model_pydantic_schema!(PyEvidenceRecord);

frozen_py_model!(
    PyEvidenceProducerBinding,
    "EvidenceProducerBinding",
    "protocore.contracts.evidence",
    EvidenceProducerBinding,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyEvidenceProducerBinding, "EvidenceProducerBinding");
crate::model_pydantic_schema!(PyEvidenceProducerBinding);

frozen_py_model!(
    PyToolEvidenceContext,
    "ToolEvidenceContext",
    "protocore.contracts.evidence",
    ToolEvidenceContext,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolEvidenceContext, "ToolEvidenceContext");
crate::model_pydantic_schema!(PyToolEvidenceContext);

frozen_py_model!(
    PyInheritedEvidencePrefix,
    "InheritedEvidencePrefix",
    "protocore.contracts.evidence",
    InheritedEvidencePrefix,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyInheritedEvidencePrefix, "InheritedEvidencePrefix");
crate::model_pydantic_schema!(PyInheritedEvidencePrefix);

frozen_py_model!(
    PyEvidenceLedger,
    "EvidenceLedger",
    "protocore.contracts.evidence",
    EvidenceLedger,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyEvidenceLedger, "EvidenceLedger");
crate::model_pydantic_schema!(PyEvidenceLedger);

frozen_py_model!(
    PyEvidenceLedgerReference,
    "EvidenceLedgerReference",
    "protocore.contracts.evidence",
    EvidenceLedgerReference,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyEvidenceLedgerReference, "EvidenceLedgerReference");
crate::model_pydantic_schema!(PyEvidenceLedgerReference);

frozen_py_model!(
    PyCandidateBundle,
    "CandidateBundle",
    "protocore.contracts.evidence",
    CandidateBundle,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyCandidateBundle, "CandidateBundle");
crate::model_pydantic_schema!(PyCandidateBundle);

frozen_py_model!(
    PyVerificationFinding,
    "VerificationFinding",
    "protocore.contracts.evidence",
    VerificationFinding,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyVerificationFinding, "VerificationFinding");
crate::model_pydantic_schema!(PyVerificationFinding);

frozen_py_model!(
    PyVerificationResourceUse,
    "VerificationResourceUse",
    "protocore.contracts.evidence",
    VerificationResourceUse,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyVerificationResourceUse, "VerificationResourceUse");
crate::model_pydantic_schema!(PyVerificationResourceUse);

frozen_py_model!(
    PyVerificationCheckResult,
    "VerificationCheckResult",
    "protocore.contracts.evidence",
    VerificationCheckResult,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyVerificationCheckResult, "VerificationCheckResult");
crate::model_pydantic_schema!(PyVerificationCheckResult);

frozen_py_model!(
    PyVerificationReport,
    "VerificationReport",
    "protocore.contracts.evidence",
    VerificationReport,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyVerificationReport, "VerificationReport");
crate::model_pydantic_schema!(PyVerificationReport);

frozen_py_model!(
    PyCandidateReleasedProjection,
    "CandidateReleasedProjection",
    "protocore.contracts.evidence",
    CandidateReleasedProjection,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyCandidateReleasedProjection, "CandidateReleasedProjection");
crate::model_pydantic_schema!(PyCandidateReleasedProjection);

frozen_py_model!(
    PyVerificationLifecycle,
    "VerificationLifecycle",
    "protocore.contracts.evidence",
    VerificationLifecycle,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyVerificationLifecycle, "VerificationLifecycle");
crate::model_pydantic_schema!(PyVerificationLifecycle);

/// The current time in UTC, the default of a timestamp field.
#[pyfunction]
fn _utcnow(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let datetime = py.import("datetime")?;
    datetime
        .getattr("datetime")?
        .call_method1("now", (datetime.getattr("UTC")?,))
}

const RECURSION_BUDGET: i64 = 900;

fn too_deep() -> PyErr {
    pyo3::exceptions::PyRecursionError::new_err("maximum recursion depth exceeded")
}

fn freeze<'py>(value: &Bound<'py, PyAny>, budget: i64) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::types::{PyDict, PyList, PyTuple};
    let py = value.py();
    if value.is_instance_of::<PyDict>() {
        if budget < 1 {
            return Err(too_deep());
        }
        let frozen = PyDict::new(py);
        for (key, item) in value.cast::<PyDict>()?.iter() {
            frozen.set_item(key, freeze(&item, budget - 1)?)?;
        }
        return py
            .import("types")?
            .getattr("MappingProxyType")?
            .call1((frozen,));
    }
    if value.is_instance_of::<PyList>() {
        if budget < 2 {
            return Err(too_deep());
        }
        let mut items = Vec::new();
        for item in value.try_iter()? {
            items.push(freeze(&item?, budget - 2)?);
        }
        return Ok(PyTuple::new(py, items)?.into_any());
    }
    Ok(value.clone())
}

fn thaw<'py>(value: &Bound<'py, PyAny>, budget: i64) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::types::{PyDict, PyList, PyTuple};
    let py = value.py();
    let mapping = py.import("collections.abc")?.getattr("Mapping")?;
    if value.is_instance(&mapping)? {
        if budget < 1 {
            return Err(too_deep());
        }
        let thawed = PyDict::new(py);
        for pair in value.call_method0("items")?.try_iter()? {
            let (key, item): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair?.extract()?;
            thawed.set_item(key, thaw(&item, budget - 1)?)?;
        }
        return Ok(thawed.into_any());
    }
    if value.is_instance_of::<PyTuple>() {
        if budget < 1 {
            return Err(too_deep());
        }
        let items = PyList::empty(py);
        for item in value.try_iter()? {
            items.append(thaw(&item?, budget - 1)?)?;
        }
        return Ok(items.into_any());
    }
    Ok(value.clone())
}

/// A recursively immutable representation of JSON-compatible data.
#[pyfunction]
fn freeze_json<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    freeze(value, RECURSION_BUDGET)
}

/// Ordinary JSON-compatible containers from frozen metadata.
#[pyfunction]
fn thaw_json<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    thaw(value, RECURSION_BUDGET)
}

/// Freeze a JSON *object*, leaving its element types polymorphic.
#[pyfunction]
fn freeze_json_object<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::types::PyDict;
    let py = value.py();
    let frozen = PyDict::new(py);
    for pair in value.call_method0("items")?.try_iter()? {
        let (key, item): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair?.extract()?;
        frozen.set_item(key, freeze(&item, RECURSION_BUDGET - 1)?)?;
    }
    py.import("types")?
        .getattr("MappingProxyType")?
        .call1((frozen,))
}

/// Thaw a JSON *object*, leaving its element types polymorphic.
#[pyfunction]
fn thaw_json_object<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::types::PyDict;
    let py = value.py();
    let thawed = PyDict::new(py);
    for pair in value.call_method0("items")?.try_iter()? {
        let (key, item): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair?.extract()?;
        thawed.set_item(key, thaw(&item, RECURSION_BUDGET - 1)?)?;
    }
    Ok(thawed.into_any())
}

/// Validate, canonicalise, and deep-freeze a trusted JSON object.
#[pyfunction]
#[pyo3(signature = (value, *, field_name))]
fn canonical_frozen_object<'py>(
    value: &Bound<'py, PyAny>,
    field_name: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::exceptions::{PyTypeError, PyValueError};
    use pyo3::types::PyDict;
    let py = value.py();
    let json = py.import("json")?;
    let attempt = || -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("ensure_ascii", false)?;
        kwargs.set_item("separators", (",", ":"))?;
        kwargs.set_item("sort_keys", true)?;
        kwargs.set_item("allow_nan", false)?;
        json.call_method("dumps", (thaw_json(value)?,), Some(&kwargs))
    };
    let canonical = match attempt() {
        Ok(text) => text,
        Err(error)
            if error.is_instance_of::<PyTypeError>(py)
                || error.is_instance_of::<PyValueError>(py) =>
        {
            let raised =
                PyValueError::new_err(format!("{} must be JSON-compatible", field_name.str()?));
            raised.set_cause(py, Some(error));
            return Err(raised);
        }
        Err(error) => return Err(error),
    };
    let restored = json.call_method1("loads", (canonical,))?;
    if !restored.is_instance_of::<PyDict>() {
        return Err(PyValueError::new_err(format!(
            "{} must be a JSON object",
            field_name.str()?
        )));
    }
    freeze_json_object(&restored)
}

/// Reject blank opaque identifiers without assigning them domain meaning.
#[pyfunction]
#[pyo3(signature = (value, *, field_name))]
fn require_nonempty_identifier<'py>(
    value: &Bound<'py, PyAny>,
    field_name: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    if !value.is_truthy()? || value.call_method0("strip")?.ne(value)? {
        return Err(pyo3::exceptions::PyValueError::new_err(format!(
            "{} must not be empty or padded",
            field_name.str()?
        )));
    }
    Ok(value.clone())
}

const TRANSITIONS: [(&str, &[&str]); 12] = [
    ("not_requested", &["executing", "cancelled"]),
    (
        "executing",
        &[
            "candidate_ready",
            "pickup",
            "failed",
            "cancelled",
            "budget_exhausted",
        ],
    ),
    (
        "candidate_ready",
        &[
            "verifying",
            "released",
            "warned",
            "blocked",
            "pickup",
            "failed",
            "cancelled",
        ],
    ),
    (
        "verifying",
        &[
            "repair_requested",
            "released",
            "warned",
            "blocked",
            "pickup",
            "failed",
            "cancelled",
            "budget_exhausted",
        ],
    ),
    (
        "repair_requested",
        &[
            "executing",
            "pickup",
            "failed",
            "cancelled",
            "budget_exhausted",
        ],
    ),
    (
        "pickup",
        &[
            "executing",
            "candidate_ready",
            "verifying",
            "repair_requested",
            "failed",
            "cancelled",
            "budget_exhausted",
        ],
    ),
    ("released", &[]),
    ("warned", &[]),
    ("blocked", &[]),
    ("failed", &[]),
    ("cancelled", &[]),
    ("budget_exhausted", &[]),
];

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_VERIFICATION_TRANSITIONS" => {
            let state = crate::bind::leaves::facade_attr(py, MODULE, "VerificationState")?;
            let table = pyo3::types::PyDict::new(py);
            for (from, to) in TRANSITIONS {
                let members = to
                    .iter()
                    .map(|name| state.getattr(*name))
                    .collect::<PyResult<Vec<_>>>()?;
                table.set_item(
                    state.getattr(from)?,
                    pyo3::types::PyFrozenSet::new(py, &members)?,
                )?;
            }
            Some(table.into_any().unbind())
        }
        _ => None,
    })
}

/// Raise if a durable verification phase change is not legal.
#[pyfunction]
fn assert_verification_transition(
    from_state: &Bound<'_, PyAny>,
    to_state: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = from_state.py();
    if to_state.is(from_state) {
        return Ok(());
    }
    let table = crate::bind::leaves::facade_attr(py, MODULE, "_VERIFICATION_TRANSITIONS")?;
    if !table.get_item(from_state)?.contains(to_state)? {
        let raised =
            crate::bind::leaves::facade_attr(py, MODULE, "InvalidVerificationTransitionError")?
                .call1((from_state, to_state))?;
        return Err(PyErr::from_value(raised));
    }
    Ok(())
}

/// Reject references that do not belong to the attached immutable ledger.
#[pyfunction]
#[pyo3(signature = (referenced_ids, record_ids, *, context))]
fn _require_known_evidence_record_ids(
    referenced_ids: &Bound<'_, PyAny>,
    record_ids: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = referenced_ids.py();
    let referenced = py
        .get_type::<pyo3::types::PySet>()
        .call1((referenced_ids,))?;
    let unknown = referenced.sub(record_ids)?;
    if unknown.is_truthy()? {
        return Err(pyo3::exceptions::PyValueError::new_err(format!(
            "{} references unknown evidence record ids",
            context.str()?
        )));
    }
    Ok(())
}

// --- the methods the models carry --------------------------------------------
//
// Each is the pin's, written over the model's own Python-visible surface
// (`model_dump`, `model_copy`, `model_validate`), so a subclass or a duck
// object given as a record behaves as it does there.

fn keyword<'py>(
    py: Python<'py>,
    name: &str,
    value: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item(name, value)?;
    Ok(kwargs)
}

#[pymethods]
impl PyRunTreeOrigin {
    /// Return whether this origin belongs to the given durable root run.
    fn belongs_to_root(slf: &Bound<'_, Self>, run_id: &Bound<'_, PyAny>) -> PyResult<bool> {
        slf.getattr("root_run_id")?.eq(run_id)
    }
}

#[pymethods]
impl PyToolEvidenceContext {
    /// A copy naming the producer the dispatcher resolved.
    fn with_producer_binding<'py>(
        slf: &Bound<'py, Self>,
        binding: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let update = keyword(py, "producer_binding", binding.clone())?;
        slf.call_method(
            "model_copy",
            (),
            Some(&keyword(py, "update", update.into_any())?),
        )
    }
}

#[pymethods]
impl PyEvidenceLedger {
    /// A stable digest over the ordered immutable evidence records.
    #[getter]
    fn digest(slf: &Bound<'_, Self>) -> PyResult<String> {
        let py = slf.py();
        let kwargs = keyword(py, "mode", "json".into_pyobject(py)?.into_any())?;
        let content = slf.call_method("model_dump", (), Some(&kwargs))?;
        if slf.getattr("inherited")?.is_none() {
            // A ledger that opened on nothing digests over its own records
            // alone: an absent component is not content.
            content.del_item("inherited")?;
        }
        let dumps = PyDict::new(py);
        dumps.set_item("ensure_ascii", false)?;
        dumps.set_item("separators", (",", ":"))?;
        dumps.set_item("sort_keys", true)?;
        let payload = py
            .import("json")?
            .call_method("dumps", (content,), Some(&dumps))?;
        py.import("hashlib")?
            .call_method1("sha256", (payload.call_method1("encode", ("utf-8",))?,))?
            .call_method0("hexdigest")?
            .extract()
    }

    /// A new ledger with one record appended exactly once.
    fn append<'py>(
        slf: &Bound<'py, Self>,
        record: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        use pyo3::exceptions::PyValueError;
        let py = slf.py();
        let records = slf.getattr("records")?;
        for existing in records.try_iter()? {
            // The record's own id is read per existing record, as the pin does:
            // with none, a record that is not one first fails on `origin`.
            let record_id = record.getattr("record_id")?;
            if existing?.getattr("record_id")?.eq(&record_id)? {
                return Err(PyValueError::new_err(format!(
                    "evidence record already exists: {}",
                    record_id.str()?
                )));
            }
        }
        let owner = slf.getattr("attempt_owner")?;
        let origin = record.getattr("origin")?;
        if !origin
            .call_method1("belongs_to_root", (owner.getattr("root_run_id")?,))?
            .is_truthy()?
        {
            return Err(PyValueError::new_err(
                "evidence record origin is outside the attempt owner's run tree",
            ));
        }
        // `append` returns via `model_copy`, which skips the model validator,
        // so the one-position-per-run rule is checked by hand here exactly as
        // the duplicate-id rule above is.
        let mut known = vec![owner];
        for existing in records.try_iter()? {
            known.push(existing?.getattr("origin")?);
        }
        let run_id = origin.getattr("run_id")?;
        for other in known {
            if other.getattr("run_id")?.eq(&run_id)? && other.ne(&origin)? {
                return Err(PyValueError::new_err(
                    "evidence record origin conflicts with a recorded origin for the same run",
                ));
            }
        }
        let inherited = slf.getattr("inherited")?;
        let record_id = record.getattr("record_id")?;
        if !inherited.is_none()
            && py
                .get_type::<pyo3::types::PySet>()
                .call1((inherited.getattr("record_ids")?,))?
                .contains(&record_id)?
        {
            return Err(PyValueError::new_err(format!(
                "evidence record already exists: {}",
                record_id.str()?
            )));
        }
        let mut grown: Vec<Bound<'py, PyAny>> = records.try_iter()?.collect::<PyResult<_>>()?;
        grown.push(record.clone());
        let update = keyword(
            py,
            "records",
            pyo3::types::PyTuple::new(py, grown)?.into_any(),
        )?;
        slf.call_method(
            "model_copy",
            (),
            Some(&keyword(py, "update", update.into_any())?),
        )
    }
}

#[pymethods]
impl PyCandidateReleasedProjection {
    /// A projection only from a terminal release/warn lifecycle.
    #[classmethod]
    fn from_lifecycle<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        lifecycle: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        use pyo3::exceptions::PyValueError;
        let py = cls.py();
        let state_class = crate::bind::leaves::facade_attr(py, MODULE, "VerificationState")?;
        let state = lifecycle.getattr("state")?;
        if !is_member(&state, &state_class, &["released", "warned"])? {
            return Err(PyValueError::new_err(
                "candidate release projection requires a released or warned lifecycle",
            ));
        }
        let candidate = lifecycle.getattr("candidate")?;
        let report = lifecycle.getattr("report")?;
        if candidate.is_none() || report.is_none() {
            return Err(PyValueError::new_err(
                "candidate release projection requires candidate and report",
            ));
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("candidate_id", candidate.getattr("candidate_id")?)?;
        kwargs.set_item("report_id", report.getattr("report_id")?)?;
        kwargs.set_item("decision", report.getattr("decision")?)?;
        for field in [
            "content_reference",
            "content_blocks",
            "artifacts",
            "citations",
            "evidence_ledger",
            "delivery_mode",
        ] {
            kwargs.set_item(field, candidate.getattr(field)?)?;
        }
        cls.call((), Some(&kwargs))
    }

    /// The stable JSON payload for a reader-facing projection.
    fn event_payload<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let kwargs = PyDict::new(py);
        kwargs.set_item("mode", "json")?;
        kwargs.set_item("exclude_none", true)?;
        slf.call_method("model_dump", (), Some(&kwargs))
    }
}

/// Whether `state` is one of the named members of the enum.
fn is_member(state: &Bound<'_, PyAny>, class: &Bound<'_, PyAny>, names: &[&str]) -> PyResult<bool> {
    for name in names {
        if state.is(&class.getattr(*name)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn state_attr<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    crate::bind::leaves::facade_attr(py, MODULE, "VerificationState")?.getattr(name)
}

#[pymethods]
impl PyVerificationLifecycle {
    /// The next legal lifecycle state without mutating prior state.
    fn transition_to<'py>(
        slf: &Bound<'py, Self>,
        state: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let current = slf.getattr("state")?;
        assert_verification_transition(&current, state)?;
        let payload = slf.call_method0("model_dump")?;
        payload.set_item("state", state)?;
        let class = crate::bind::leaves::facade_attr(py, MODULE, "VerificationState")?;
        if state.is(&state_attr(py, "executing")?)
            && (current.is(&state_attr(py, "repair_requested")?)
                || !slf.getattr("candidate")?.is_none())
        {
            // A repair, or a pickup made after a candidate was sealed, starts a
            // new attempt. An open-ledger pickup is intentionally not cleared:
            // it resumes the interrupted attempt.
            payload.set_item("ledger", py.None())?;
            payload.set_item("candidate", py.None())?;
        }
        if is_member(
            state,
            &class,
            &[
                "not_requested",
                "executing",
                "candidate_ready",
                "verifying",
                "pickup",
                "failed",
                "cancelled",
                "budget_exhausted",
            ],
        )? {
            payload.set_item("report", py.None())?;
        }
        slf.call_method1("model_validate", (payload,))
    }

    /// Atomically attach a report and enter its matching terminal decision state.
    fn terminalize<'py>(
        slf: &Bound<'py, Self>,
        report: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let decision = report.getattr("decision")?;
        let release = crate::bind::leaves::facade_attr(py, MODULE, "ReleaseDecision")?;
        let terminal = if decision.is(&release.getattr("release")?) {
            state_attr(py, "released")?
        } else if decision.is(&release.getattr("warn")?) {
            state_attr(py, "warned")?
        } else if decision.is(&release.getattr("block")?) {
            state_attr(py, "blocked")?
        } else {
            return Err(pyo3::exceptions::PyKeyError::new_err(decision.unbind()));
        };
        assert_verification_transition(&slf.getattr("state")?, &terminal)?;
        let payload = slf.call_method0("model_dump")?;
        payload.set_item("state", terminal)?;
        payload.set_item("report", report)?;
        slf.call_method1("model_validate", (payload,))
    }

    /// Deterministic JSON-compatible state for a run snapshot.
    fn snapshot<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let kwargs = PyDict::new(py);
        kwargs.set_item("mode", "json")?;
        kwargs.set_item("exclude_none", true)?;
        slf.call_method("model_dump", (), Some(&kwargs))
    }

    /// Restore typed lifecycle state; malformed durable data fails closed.
    #[classmethod]
    fn from_snapshot<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        value: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let failed = |reason: &str| -> PyResult<Bound<'py, PyAny>> {
            let kwargs = PyDict::new(py);
            kwargs.set_item("state", state_attr(py, "failed")?)?;
            kwargs.set_item("restore_error", reason)?;
            cls.call((), Some(&kwargs))
        };
        let Ok(mapping) = value.cast::<PyDict>() else {
            return failed("verification snapshot is not an object");
        };
        if !mapping.contains("state")? {
            return failed("verification snapshot is missing state");
        }
        match cls.call_method1("model_validate", (value,)) {
            Ok(restored) => Ok(restored),
            Err(error)
                if error.is_instance(py, &py.import("pydantic")?.getattr("ValidationError")?) =>
            {
                failed("verification snapshot failed validation")
            }
            Err(error) => Err(error),
        }
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    crate::bind::leaves::add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_utcnow, &ns)?)?;
    ns.add_class::<PyRequirementsManifest>()?;
    ns.add_class::<PyArtifactDeclaration>()?;
    ns.add_class::<PyCitationSpan>()?;
    ns.add_class::<PyRunTreeOrigin>()?;
    ns.add_class::<PyEvidenceRecord>()?;
    ns.add_class::<PyEvidenceProducerBinding>()?;
    ns.add_class::<PyToolEvidenceContext>()?;
    ns.add_class::<PyInheritedEvidencePrefix>()?;
    ns.add_class::<PyEvidenceLedger>()?;
    ns.add_class::<PyEvidenceLedgerReference>()?;
    ns.add_class::<PyCandidateBundle>()?;
    ns.add_class::<PyVerificationFinding>()?;
    ns.add_class::<PyVerificationResourceUse>()?;
    ns.add_class::<PyVerificationCheckResult>()?;
    ns.add_class::<PyVerificationReport>()?;
    ns.add_class::<PyCandidateReleasedProjection>()?;
    ns.add_class::<PyVerificationLifecycle>()?;
    for function in [
        wrap_pyfunction!(freeze_json, &ns)?,
        wrap_pyfunction!(thaw_json, &ns)?,
        wrap_pyfunction!(freeze_json_object, &ns)?,
        wrap_pyfunction!(thaw_json_object, &ns)?,
        wrap_pyfunction!(canonical_frozen_object, &ns)?,
        wrap_pyfunction!(require_nonempty_identifier, &ns)?,
        wrap_pyfunction!(assert_verification_transition, &ns)?,
        wrap_pyfunction!(_require_known_evidence_record_ids, &ns)?,
    ] {
        crate::bind::leaves::add_function(&ns, MODULE, function)?;
    }
    crate::bind::contracts_core::support::chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
