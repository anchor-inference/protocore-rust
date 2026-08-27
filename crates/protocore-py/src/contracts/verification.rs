// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyString, PyTuple, PyType};
use serde_json::Value;

use protocore::constants::MAX_DATA_NESTING_DEPTH;
use protocore::contracts::verification::{
    canonical_encoding,
    ArtifactDeclaration, CandidateBundle, CandidateContentBlock, CandidateReleasedProjection,
    CitationSpan, DeliveryMode,
    EvidenceLedger, EvidenceLedgerReference, EvidenceProducerBinding, EvidenceRecord,
    InheritedEvidencePrefix, InvalidVerificationTransitionError, LifecycleError, ReleaseDecision,
    RequirementsManifest, ResolvedVerificationBinding, ResolvedVerificationCheck, RunTreeOrigin,
    VerificationBudget, VerificationCheckResult, VerificationCheckSelector, VerificationCheckStatus,
    VerificationDelivery, VerificationExecutionBindingReference, VerificationExecutionPlan,
    VerificationFinding, VerificationLifecycle, VerificationMode, VerificationProfile,
    VerificationReport, VerificationResourceUse, VerificationSeverity, VerificationState,
    assert_verification_transition, is_terminal_verification_state,
};

use crate::compat::{
    GivenFields, ModelFieldSpec, datetime_to_py, declared_fields, dump_json, dump_value,
    json_to_py, load_json, load_value, py_to_value, pydantic_validation_error,
    register_submodule,
};


/// Report a rejected value the way the models it replaces report one.
///
/// A refused unknown key arrives from the deserializer in its own wording, so
/// it is restated here in the spelling every other model on this surface uses.
fn ve(py: Python<'_>, title: &str, message: &str) -> PyErr {
    let restated = match message.strip_prefix("unknown field `") {
        Some(rest) => match rest.find('`') {
            Some(end) => format!("Extra inputs are not permitted [{}]", &rest[..end]),
            None => message.to_string(),
        },
        None => message.to_string(),
    };
    pydantic_validation_error(py, title, &restated)
}

/// Convert one Python argument into the JSON these models deserialize from.
///
/// The shared conversion has no reading for a ``datetime``, and every model
/// here carries a moment a caller may hand over as one, so a timestamp is
/// passed on in the ISO form the field persists. Containers recurse so a
/// moment nested inside one is treated the same way; everything else defers to
/// the shared conversion, which already knows about nested models and members
/// of a string enum.
fn model_input(py: Python<'_>, title: &str, obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    model_input_at(py, title, obj, "$", 0)
}

fn model_input_at(
    py: Python<'_>,
    title: &str,
    obj: &Bound<'_, PyAny>,
    path: &str,
    depth: usize,
) -> PyResult<Value> {
    // A container that holds itself has no bottom, so the walk is bounded
    // rather than trusted to end. Without this the recursion runs off the
    // stack and takes the interpreter with it.
    if depth >= MAX_DATA_NESTING_DEPTH {
        return Err(ve(
            py,
            title,
            &format!("nested deeper than {MAX_DATA_NESTING_DEPTH} levels — gave up at {path}"),
        ));
    }
    if !obj.is_instance_of::<PyString>() && obj.hasattr("isoformat")? {
        let moment: String = obj.call_method0("isoformat")?.extract()?;
        return Ok(Value::String(moment));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut map = serde_json::Map::new();
        for (key, value) in dict.iter() {
            let Ok(name) = key.extract::<String>() else {
                return Err(ve(
                    py,
                    title,
                    &format!("Input should be a valid string [key at {path}]"),
                ));
            };
            let value = model_input_at(py, title, &value, &format!("{path}.{name}"), depth + 1)?;
            map.insert(name, value);
        }
        return Ok(Value::Object(map));
    }
    if let Ok(list) = obj.cast::<PyList>() {
        let mut items = Vec::with_capacity(list.len());
        for (index, item) in list.iter().enumerate() {
            items.push(model_input_at(
                py,
                title,
                &item,
                &format!("{path}[{index}]"),
                depth + 1,
            )?);
        }
        return Ok(Value::Array(items));
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        let mut items = Vec::with_capacity(tuple.len());
        for (index, item) in tuple.iter().enumerate() {
            items.push(model_input_at(
                py,
                title,
                &item,
                &format!("{path}[{index}]"),
                depth + 1,
            )?);
        }
        return Ok(Value::Array(items));
    }
    py_to_value(obj)
}

fn model_input_kwargs(
    py: Python<'_>,
    title: &str,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Value> {
    match kwargs {
        Some(dict) => model_input(py, title, dict.as_any()),
        None => Ok(Value::Object(serde_json::Map::new())),
    }
}

/// Resolve an interned member of one of the facade's ``StrEnum`` classes.
///
/// The facade is imported at call time rather than at module load: the native
/// module is built first and the facade is what imports it.
fn facade_enum_member(py: Python<'_>, class_name: &str, member: &str) -> PyResult<Py<PyAny>> {
    let facade = py.import("protocore.contracts.verification")?;
    Ok(facade.getattr(class_name)?.getattr(member)?.unbind())
}

fn intern_delivery_mode(py: Python<'_>, value: DeliveryMode) -> PyResult<Py<PyAny>> {
    let member = match value {
        DeliveryMode::Inline => "inline",
        DeliveryMode::Artifact => "artifact",
        DeliveryMode::Both => "both",
    };
    facade_enum_member(py, "DeliveryMode", member)
}

fn intern_verification_mode(py: Python<'_>, value: VerificationMode) -> PyResult<Py<PyAny>> {
    let member = match value {
        VerificationMode::Shadow => "shadow",
        VerificationMode::Warn => "warn",
        VerificationMode::Enforce => "enforce",
    };
    facade_enum_member(py, "VerificationMode", member)
}

fn intern_verification_delivery(
    py: Python<'_>,
    value: VerificationDelivery,
) -> PyResult<Py<PyAny>> {
    let member = match value {
        VerificationDelivery::Optimistic => "optimistic",
        VerificationDelivery::Gated => "gated",
    };
    facade_enum_member(py, "VerificationDelivery", member)
}

fn intern_check_status(py: Python<'_>, value: VerificationCheckStatus) -> PyResult<Py<PyAny>> {
    let member = match value {
        VerificationCheckStatus::Passed => "passed",
        VerificationCheckStatus::Failed => "failed",
        VerificationCheckStatus::Error => "error",
        VerificationCheckStatus::Skipped => "skipped",
    };
    facade_enum_member(py, "VerificationCheckStatus", member)
}

fn intern_severity(py: Python<'_>, value: VerificationSeverity) -> PyResult<Py<PyAny>> {
    let member = match value {
        VerificationSeverity::Info => "info",
        VerificationSeverity::Low => "low",
        VerificationSeverity::Medium => "medium",
        VerificationSeverity::High => "high",
        VerificationSeverity::Critical => "critical",
    };
    facade_enum_member(py, "VerificationSeverity", member)
}

fn intern_release_decision(py: Python<'_>, value: ReleaseDecision) -> PyResult<Py<PyAny>> {
    let member = match value {
        ReleaseDecision::Release => "release",
        ReleaseDecision::Warn => "warn",
        ReleaseDecision::Block => "block",
    };
    facade_enum_member(py, "ReleaseDecision", member)
}

fn state_member(value: VerificationState) -> &'static str {
    // Every member of this one is spelled exactly like its wire value.
    value.as_str()
}

fn intern_state(py: Python<'_>, value: VerificationState) -> PyResult<Py<PyAny>> {
    facade_enum_member(py, "VerificationState", state_member(value))
}

fn extract_state(value: &Bound<'_, PyAny>) -> PyResult<VerificationState> {
    let name: String = value.extract()?;
    VerificationState::parse(&name).map_err(PyValueError::new_err)
}

/// Raise the phase-change refusal the facade declares, carrying both members.
fn transition_error(py: Python<'_>, err: &InvalidVerificationTransitionError) -> PyErr {
    let built = (|| -> PyResult<PyErr> {
        let facade = py.import("protocore.contracts.verification")?;
        let cls = facade.getattr("InvalidVerificationTransitionError")?;
        let from = intern_state(py, err.from_state)?;
        let to = intern_state(py, err.to_state)?;
        Ok(PyErr::from_value(cls.call1((from, to))?))
    })();
    built.unwrap_or_else(|_| PyValueError::new_err(err.to_string()))
}

fn lifecycle_error(py: Python<'_>, err: LifecycleError) -> PyErr {
    match err {
        LifecycleError::Transition(inner) => transition_error(py, &inner),
        LifecycleError::Invalid(message) => ve(py, "VerificationLifecycle", &message),
    }
}

/// Return a recursively immutable representation of JSON-compatible data.
fn freeze_json(py: Python<'_>, value: &Value) -> PyResult<Py<PyAny>> {
    match value {
        Value::Object(map) => {
            let inner = PyDict::new(py);
            for (key, item) in map {
                inner.set_item(key, freeze_json(py, item)?)?;
            }
            let types = py.import("types")?;
            Ok(types
                .getattr("MappingProxyType")?
                .call1((inner,))?
                .unbind())
        }
        Value::Array(items) => {
            let frozen: Vec<Py<PyAny>> = items
                .iter()
                .map(|item| freeze_json(py, item))
                .collect::<PyResult<_>>()?;
            Ok(PyTuple::new(py, frozen)?.unbind().into_any())
        }
        other => json_to_py(py, other),
    }
}

fn freeze_json_object(
    py: Python<'_>,
    map: &indexmap::IndexMap<String, Value>,
) -> PyResult<Py<PyAny>> {
    let value = serde_json::to_value(map).map_err(|e| PyValueError::new_err(e.to_string()))?;
    freeze_json(py, &value)
}

/// Rebuild one sealed reader-facing block as the conversation type it came from.
///
/// A candidate carries only text and image references, so the block is handed
/// back as that model rather than as the JSON the candidate persists. A block
/// the conversation types decline to rebuild falls back to a frozen mapping,
/// which keeps a stored record readable instead of unreachable.
fn content_block_to_py(py: Python<'_>, block: &CandidateContentBlock) -> PyResult<Py<PyAny>> {
    let (class_name, value) = match block {
        CandidateContentBlock::Text(text) => ("TextBlock", dump_value(text)?),
        CandidateContentBlock::ImageRef(image) => ("ImageRefBlock", dump_value(image)?),
    };
    let rebuilt = (|| -> PyResult<Py<PyAny>> {
        let types = py.import("protocore.contracts.types")?;
        let payload = json_to_py(py, &value)?;
        Ok(types
            .getattr(class_name)?
            .call_method1("model_validate", (payload,))?
            .unbind())
    })();
    match rebuilt {
        Ok(block) => Ok(block),
        Err(_) => freeze_json(py, &value),
    }
}

macro_rules! vread {
    ($py:expr, $value:expr, [json]) => {
        json_to_py($py, &dump_value(&$value)?)
    };
    ($py:expr, $value:expr, [via $conv:path]) => {
        $conv($py, $value)
    };
    ($py:expr, $value:expr, [dt]) => {
        datetime_to_py($py, $value)
    };
    ($py:expr, $value:expr, [wrap $w:ident]) => {
        Ok(Py::new($py, $w {
            inner: $value.clone(), given: GivenFields::unrecorded()})?
        .into_any())
    };
    ($py:expr, $value:expr, [optwrap $w:ident]) => {
        match &$value {
            Some(item) => Ok(Py::new($py, $w {
                inner: item.clone(), given: GivenFields::unrecorded()})?
            .into_any()),
            None => Ok($py.None()),
        }
    };
    ($py:expr, $value:expr, [seqwrap $w:ident]) => {{
        let items: Vec<Py<PyAny>> = $value
            .iter()
            .map(|item| {
                Ok(Py::new($py, $w {
                    inner: item.clone(), given: GivenFields::unrecorded()})?
                .into_any())
            })
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new($py, items)?.unbind().into_any())
    }};
    ($py:expr, $value:expr, [blocks]) => {{
        let items: Vec<Py<PyAny>> = $value
            .iter()
            .map(|item| content_block_to_py($py, item))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new($py, items)?.unbind().into_any())
    }};
    ($py:expr, $value:expr, [seqstr]) => {
        Ok(PyTuple::new($py, $value.iter().map(String::as_str))?
            .unbind()
            .into_any())
    };
    ($py:expr, $value:expr, [frozenstr]) => {
        Ok(PyFrozenSet::new($py, $value.iter().map(String::as_str))?
            .unbind()
            .into_any())
    };
    ($py:expr, $value:expr, [frozenjson]) => {
        freeze_json_object($py, &$value)
    };
}

// ---- generated: declared fields ----
//
// Emitted by export/scripts/gen_field_annotations.py from the module that
// declares them. Do not edit by hand.

/// Every field each model in this module declares: the class, the field,
/// what it is annotated as, and whether a caller must supply it.
static DECLARED_FIELDS: [ModelFieldSpec; 119] = [
    ModelFieldSpec { owner: "RequirementsManifest", name: "revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "RequirementsManifest", name: "requirements", annotation: "Mapping[str, Any]", required: false },
    ModelFieldSpec { owner: "ArtifactDeclaration", name: "artifact_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "ArtifactDeclaration", name: "reference", annotation: "str", required: true },
    ModelFieldSpec { owner: "ArtifactDeclaration", name: "media_type", annotation: "str", required: true },
    ModelFieldSpec { owner: "ArtifactDeclaration", name: "size_bytes", annotation: "int", required: true },
    ModelFieldSpec { owner: "ArtifactDeclaration", name: "digest", annotation: "str", required: true },
    ModelFieldSpec { owner: "CitationSpan", name: "claim_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "CitationSpan", name: "evidence_record_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "CitationSpan", name: "start_offset", annotation: "int", required: true },
    ModelFieldSpec { owner: "CitationSpan", name: "end_offset", annotation: "int", required: true },
    ModelFieldSpec { owner: "RunTreeOrigin", name: "run_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "RunTreeOrigin", name: "root_run_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "RunTreeOrigin", name: "depth", annotation: "int", required: true },
    ModelFieldSpec { owner: "RunTreeOrigin", name: "parent_run_id", annotation: "str | None", required: false },
    ModelFieldSpec { owner: "RunTreeOrigin", name: "subagent_id", annotation: "str | None", required: false },
    ModelFieldSpec { owner: "EvidenceRecord", name: "record_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceRecord", name: "origin", annotation: "RunTreeOrigin", required: true },
    ModelFieldSpec { owner: "EvidenceRecord", name: "producer_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceRecord", name: "producer_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceRecord", name: "subject_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceRecord", name: "subject_reference", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceRecord", name: "digest", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceRecord", name: "observed_at", annotation: "datetime", required: false },
    ModelFieldSpec { owner: "EvidenceRecord", name: "metadata", annotation: "Mapping[str, Any]", required: false },
    ModelFieldSpec { owner: "EvidenceProducerBinding", name: "producer_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceProducerBinding", name: "producer_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "InheritedEvidencePrefix", name: "source_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "InheritedEvidencePrefix", name: "record_ids", annotation: "tuple[str, ...]", required: true },
    ModelFieldSpec { owner: "InheritedEvidencePrefix", name: "digest", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceLedger", name: "ledger_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceLedger", name: "attempt_owner", annotation: "RunTreeOrigin", required: true },
    ModelFieldSpec { owner: "EvidenceLedger", name: "records", annotation: "tuple[EvidenceRecord, ...]", required: false },
    ModelFieldSpec { owner: "EvidenceLedger", name: "inherited", annotation: "InheritedEvidencePrefix | None", required: false },
    ModelFieldSpec { owner: "EvidenceLedgerReference", name: "ledger_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "EvidenceLedgerReference", name: "digest", annotation: "str", required: true },
    ModelFieldSpec { owner: "CandidateBundle", name: "candidate_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "CandidateBundle", name: "run_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "CandidateBundle", name: "generation_attempt", annotation: "int", required: true },
    ModelFieldSpec { owner: "CandidateBundle", name: "content_reference", annotation: "str | None", required: false },
    ModelFieldSpec { owner: "CandidateBundle", name: "content_blocks", annotation: "tuple[TextBlock | ImageRefBlock, ...]", required: false },
    ModelFieldSpec { owner: "CandidateBundle", name: "artifacts", annotation: "tuple[ArtifactDeclaration, ...]", required: false },
    ModelFieldSpec { owner: "CandidateBundle", name: "requirements", annotation: "RequirementsManifest", required: true },
    ModelFieldSpec { owner: "CandidateBundle", name: "evidence_ledger", annotation: "EvidenceLedgerReference", required: true },
    ModelFieldSpec { owner: "CandidateBundle", name: "citations", annotation: "tuple[CitationSpan, ...]", required: false },
    ModelFieldSpec { owner: "CandidateBundle", name: "delivery_mode", annotation: "DeliveryMode", required: true },
    ModelFieldSpec { owner: "CandidateBundle", name: "reader_capabilities", annotation: "frozenset[str]", required: false },
    ModelFieldSpec { owner: "VerificationCheckSelector", name: "check_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationCheckSelector", name: "revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationCheckSelector", name: "accepted_artifact_types", annotation: "tuple[str, ...]", required: false },
    ModelFieldSpec { owner: "VerificationExecutionBindingReference", name: "binding_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationExecutionBindingReference", name: "binding_digest", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationExecutionBindingReference", name: "provider_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationExecutionBindingReference", name: "provider_contract_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "check_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "selector_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "accepted_artifact_types", annotation: "tuple[str, ...]", required: false },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "tool_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "tool_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "tool_schema_digest", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "settings_digest", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "capability_contract_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "execution_binding", annotation: "VerificationExecutionBindingReference", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "deterministic", annotation: "StrictBool", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationCheck", name: "idempotent", annotation: "StrictBool", required: true },
    ModelFieldSpec { owner: "VerificationExecutionPlan", name: "checks", annotation: "tuple[ResolvedVerificationCheck, ...]", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationBinding", name: "profile_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationBinding", name: "profile_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationBinding", name: "profile_checks", annotation: "tuple[VerificationCheckSelector, ...]", required: true },
    ModelFieldSpec { owner: "ResolvedVerificationBinding", name: "execution_plan", annotation: "VerificationExecutionPlan", required: true },
    ModelFieldSpec { owner: "VerificationBudget", name: "max_repair_cycles", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationBudget", name: "max_tokens", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationBudget", name: "max_duration_ms", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationBudget", name: "max_cost_microunits", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationBudget", name: "max_concurrency", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationProfile", name: "profile_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationProfile", name: "revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationProfile", name: "enabled", annotation: "StrictBool", required: true },
    ModelFieldSpec { owner: "VerificationProfile", name: "mode", annotation: "VerificationMode", required: true },
    ModelFieldSpec { owner: "VerificationProfile", name: "delivery", annotation: "VerificationDelivery", required: true },
    ModelFieldSpec { owner: "VerificationProfile", name: "checks", annotation: "tuple[VerificationCheckSelector, ...]", required: false },
    ModelFieldSpec { owner: "VerificationProfile", name: "budget", annotation: "VerificationBudget", required: true },
    ModelFieldSpec { owner: "VerificationFinding", name: "code", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationFinding", name: "severity", annotation: "VerificationSeverity", required: true },
    ModelFieldSpec { owner: "VerificationFinding", name: "evidence_record_ids", annotation: "tuple[str, ...]", required: false },
    ModelFieldSpec { owner: "VerificationFinding", name: "citation_spans", annotation: "tuple[CitationSpan, ...]", required: false },
    ModelFieldSpec { owner: "VerificationFinding", name: "repair_hint", annotation: "str | None", required: false },
    ModelFieldSpec { owner: "VerificationResourceUse", name: "tokens", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationResourceUse", name: "duration_ms", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationResourceUse", name: "cost_microunits", annotation: "int", required: true },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "check_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "status", annotation: "VerificationCheckStatus", required: true },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "severity", annotation: "VerificationSeverity", required: true },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "findings", annotation: "tuple[VerificationFinding, ...]", required: false },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "deterministic", annotation: "StrictBool", required: true },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "idempotent", annotation: "StrictBool", required: true },
    ModelFieldSpec { owner: "VerificationCheckResult", name: "resource_use", annotation: "VerificationResourceUse", required: true },
    ModelFieldSpec { owner: "VerificationReport", name: "report_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationReport", name: "candidate_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationReport", name: "profile_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationReport", name: "profile_revision", annotation: "str", required: true },
    ModelFieldSpec { owner: "VerificationReport", name: "results", annotation: "tuple[VerificationCheckResult, ...]", required: true },
    ModelFieldSpec { owner: "VerificationReport", name: "decision", annotation: "ReleaseDecision", required: true },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "candidate_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "report_id", annotation: "str", required: true },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "decision", annotation: "ReleaseDecision", required: true },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "content_reference", annotation: "str | None", required: false },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "content_blocks", annotation: "tuple[TextBlock | ImageRefBlock, ...]", required: false },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "artifacts", annotation: "tuple[ArtifactDeclaration, ...]", required: false },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "citations", annotation: "tuple[CitationSpan, ...]", required: false },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "evidence_ledger", annotation: "EvidenceLedgerReference", required: true },
    ModelFieldSpec { owner: "CandidateReleasedProjection", name: "delivery_mode", annotation: "DeliveryMode", required: true },
    ModelFieldSpec { owner: "VerificationLifecycle", name: "state", annotation: "VerificationState", required: false },
    ModelFieldSpec { owner: "VerificationLifecycle", name: "ledger", annotation: "EvidenceLedger | None", required: false },
    ModelFieldSpec { owner: "VerificationLifecycle", name: "candidate", annotation: "CandidateBundle | None", required: false },
    ModelFieldSpec { owner: "VerificationLifecycle", name: "report", annotation: "VerificationReport | None", required: false },
    ModelFieldSpec { owner: "VerificationLifecycle", name: "repair_cycles", annotation: "int", required: false },
    ModelFieldSpec { owner: "VerificationLifecycle", name: "restore_error", annotation: "str | None", required: false },
];

// ---- end generated ----

macro_rules! vmodel {
    (
        $pystruct:ident, $pyname:literal, $ty:ty,
        { $($field:ident : $spec:tt),* $(,)? }
        $(, extra { $($extra:tt)* })?
    ) => {
        #[pyclass(frozen, name = $pyname, module = "protocore.contracts.verification")]
        #[derive(Clone)]
        struct $pystruct {
            inner: $ty,
            given: GivenFields,
        }

        #[pymethods]
        impl $pystruct {
            #[new]
            #[pyo3(signature = (**kwargs))]
            fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
                let value = model_input_kwargs(py, $pyname, kwargs)?;
                let inner: $ty = load_value(value).map_err(|e| ve(py, $pyname, &e))?;
                inner.validate().map_err(|e| ve(py, $pyname, &e))?;
                Ok(Self {
                    inner,
                    given: GivenFields::from_kwargs(kwargs)?})
            }

            $(
                #[getter]
                fn $field(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                    vread!(py, self.inner.$field, $spec)
                }
            )*

            fn __setattr__(
                &self,
                py: Python<'_>,
                _name: &str,
                _value: Bound<'_, PyAny>,
            ) -> PyResult<()> {
                Err(crate::compat::frozen_error(py, $pyname))
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump(
                &self,
                py: Python<'_>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<Py<PyAny>> {
                crate::compat::model_dump(py, &self.inner, &self.given, args, kwargs)
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump_json(
                &self,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<String> {
                crate::compat::model_dump_json(&self.inner, &self.given, args, kwargs)
            }

            #[classmethod]
            fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
                let py = cls.py();
                if let Ok(own) = obj.cast::<Self>() {
                    return Ok(own.clone().unbind());
                }
                let inner: $ty =
                    load_value(model_input(py, $pyname, &obj)?).map_err(|e| ve(py, $pyname, &e))?;
                inner.validate().map_err(|e| ve(py, $pyname, &e))?;
                let given = GivenFields::from_py(&obj)?;
                Ok(Py::new(py, Self { inner, given })?)
            }

            #[classmethod]
            fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
                let py = cls.py();
                let inner: $ty = load_json(text).map_err(|e| ve(py, $pyname, &e))?;
                inner.validate().map_err(|e| ve(py, $pyname, &e))?;
                let given = GivenFields::from_value(
                    &serde_json::from_str(text).unwrap_or(Value::Null),
                );
                Ok(Py::new(py, Self { inner, given })?)
            }

            /// What this model declares: every field, and what each one is.
            ///
            /// Resolved once when the class is built. An extension type refuses
            /// an assignment after it is registered, so this cannot be hung on
            /// the class afterwards.
            #[classattr]
            fn model_fields(py: Python<'_>) -> PyResult<Py<pyo3::types::PyDict>> {
                declared_fields(py, &DECLARED_FIELDS, $pyname)
            }

            /// Copy the model, replacing named fields without revalidating.
            #[pyo3(signature = (*, update=None, deep=false))]
            fn model_copy(
                &self,
                py: Python<'_>,
                update: Option<&Bound<'_, PyDict>>,
                deep: bool,
            ) -> PyResult<Self> {
                let _ = deep;
                let mut payload = dump_value(&self.inner)?;
                if let Some(update) = update {
                    let map = payload
                        .as_object_mut()
                        .ok_or_else(|| ve(py, $pyname, "model is not an object"))?;
                    for (key, value) in update.iter() {
                        map.insert(key.extract::<String>()?, model_input(py, $pyname, &value)?);
                    }
                }
                let inner: $ty = load_value(payload).map_err(|e| ve(py, $pyname, &e))?;
                Ok(Self { inner, given: self.given.with(update)? })
            }

            fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
                other
                    .cast::<Self>()
                    .map(|o| self.inner == o.get().inner)
                    .unwrap_or(false)
            }

            /// Hash the ordered encoding, so two equal models always agree.
            ///
            /// A free-form map is stored unordered, so hashing the model's own
            /// serialisation would give one value two hashes and quietly lose
            /// it out of a set.
            fn __hash__(&self) -> PyResult<isize> {
                let payload = canonical_encoding(&dump_value(&self.inner)?);
                Ok(payload
                    .as_bytes()
                    .iter()
                    .fold(0isize, |acc, b| acc.wrapping_mul(31).wrapping_add(*b as isize)))
            }

            fn __repr__(&self) -> PyResult<String> {
                Ok(format!(
                    "{}({})",
                    $pyname,
                    canonical_encoding(&dump_value(&self.inner)?)
                ))
            }

            $($($extra)*)?
        }
    };
}

vmodel!(PyRequirementsManifest, "RequirementsManifest", RequirementsManifest, {
    revision: [json],
    requirements: [frozenjson],
});

vmodel!(PyArtifactDeclaration, "ArtifactDeclaration", ArtifactDeclaration, {
    artifact_id: [json],
    reference: [json],
    media_type: [json],
    size_bytes: [json],
    digest: [json],
});

vmodel!(PyCitationSpan, "CitationSpan", CitationSpan, {
    claim_id: [json],
    evidence_record_id: [json],
    start_offset: [json],
    end_offset: [json],
});

vmodel!(PyRunTreeOrigin, "RunTreeOrigin", RunTreeOrigin, {
    run_id: [json],
    root_run_id: [json],
    depth: [json],
    parent_run_id: [json],
    subagent_id: [json],
}, extra {
    /// Return whether this origin belongs to the given durable root run.
    fn belongs_to_root(&self, run_id: &str) -> bool {
        self.inner.belongs_to_root(run_id)
    }
});

vmodel!(PyEvidenceRecord, "EvidenceRecord", EvidenceRecord, {
    record_id: [json],
    origin: [wrap PyRunTreeOrigin],
    producer_id: [json],
    producer_revision: [json],
    subject_id: [json],
    subject_reference: [json],
    digest: [json],
    observed_at: [dt],
    metadata: [frozenjson],
});

vmodel!(PyEvidenceProducerBinding, "EvidenceProducerBinding", EvidenceProducerBinding, {
    producer_id: [json],
    producer_revision: [json],
});

vmodel!(PyInheritedEvidencePrefix, "InheritedEvidencePrefix", InheritedEvidencePrefix, {
    source_id: [json],
    record_ids: [seqstr],
    digest: [json],
});

vmodel!(PyEvidenceLedgerReference, "EvidenceLedgerReference", EvidenceLedgerReference, {
    ledger_id: [json],
    digest: [json],
});

vmodel!(PyEvidenceLedger, "EvidenceLedger", EvidenceLedger, {
    ledger_id: [json],
    attempt_owner: [wrap PyRunTreeOrigin],
    records: [seqwrap PyEvidenceRecord],
    inherited: [optwrap PyInheritedEvidencePrefix],
}, extra {
    /// Return a stable digest over the ordered immutable evidence records.
    #[getter]
    fn digest(&self) -> String {
        self.inner.digest()
    }

    /// Return a new ledger with one record appended exactly once.
    fn append(&self, py: Python<'_>, record: Bound<'_, PyAny>) -> PyResult<Self> {
        let record = match record.cast::<PyEvidenceRecord>() {
            Ok(own) => own.get().inner.clone(),
            Err(_) => load_value(model_input(py, "EvidenceRecord", &record)?)
                .map_err(|e| ve(py, "EvidenceRecord", &e))?,
        };
        // A record built here rather than handed over as one still has to be a
        // record: an origin the constructor would refuse must not enter the
        // ledger and be digested.
        record
            .validate()
            .map_err(|e| ve(py, "EvidenceRecord", &e))?;
        let inner = self.inner.append(record).map_err(PyValueError::new_err)?;
        Ok(Self { inner, given: GivenFields::unrecorded() })
    }
});

vmodel!(PyCandidateBundle, "CandidateBundle", CandidateBundle, {
    candidate_id: [json],
    run_id: [json],
    generation_attempt: [json],
    content_reference: [json],
    content_blocks: [blocks],
    artifacts: [seqwrap PyArtifactDeclaration],
    requirements: [wrap PyRequirementsManifest],
    evidence_ledger: [wrap PyEvidenceLedgerReference],
    citations: [seqwrap PyCitationSpan],
    delivery_mode: [via intern_delivery_mode],
    reader_capabilities: [frozenstr],
});

vmodel!(PyVerificationCheckSelector, "VerificationCheckSelector", VerificationCheckSelector, {
    check_id: [json],
    revision: [json],
    accepted_artifact_types: [seqstr],
});

vmodel!(
    PyVerificationExecutionBindingReference,
    "VerificationExecutionBindingReference",
    VerificationExecutionBindingReference,
    {
        binding_id: [json],
        binding_digest: [json],
        provider_id: [json],
        provider_contract_revision: [json],
    }
);

vmodel!(PyResolvedVerificationCheck, "ResolvedVerificationCheck", ResolvedVerificationCheck, {
    check_id: [json],
    selector_revision: [json],
    accepted_artifact_types: [seqstr],
    tool_id: [json],
    tool_revision: [json],
    tool_schema_digest: [json],
    settings_digest: [json],
    capability_contract_revision: [json],
    execution_binding: [wrap PyVerificationExecutionBindingReference],
    deterministic: [json],
    idempotent: [json],
});

vmodel!(PyVerificationExecutionPlan, "VerificationExecutionPlan", VerificationExecutionPlan, {
    checks: [seqwrap PyResolvedVerificationCheck],
}, extra {
    /// Return a deterministic integrity fingerprint for the resolved plan.
    #[getter]
    fn digest(&self) -> String {
        self.inner.digest()
    }

    /// Return the canonical JSON-compatible form persisted with a run.
    fn snapshot(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.snapshot())
    }
});

vmodel!(PyVerificationBudget, "VerificationBudget", VerificationBudget, {
    max_repair_cycles: [json],
    max_tokens: [json],
    max_duration_ms: [json],
    max_cost_microunits: [json],
    max_concurrency: [json],
});

vmodel!(PyVerificationProfile, "VerificationProfile", VerificationProfile, {
    profile_id: [json],
    revision: [json],
    enabled: [json],
    mode: [via intern_verification_mode],
    delivery: [via intern_verification_delivery],
    checks: [seqwrap PyVerificationCheckSelector],
    budget: [wrap PyVerificationBudget],
});

vmodel!(PyResolvedVerificationBinding, "ResolvedVerificationBinding", ResolvedVerificationBinding, {
    profile_id: [json],
    profile_revision: [json],
    profile_checks: [seqwrap PyVerificationCheckSelector],
    execution_plan: [wrap PyVerificationExecutionPlan],
}, extra {
    /// Bind an exact immutable profile selection to its resolved tools.
    #[classmethod]
    fn from_profile(
        cls: &Bound<'_, PyType>,
        profile: Bound<'_, PyAny>,
        execution_plan: Bound<'_, PyAny>,
    ) -> PyResult<Py<Self>> {
        let py = cls.py();
        let profile: VerificationProfile = match profile.cast::<PyVerificationProfile>() {
            Ok(own) => own.get().inner.clone(),
            Err(_) => load_value(model_input(py, "VerificationProfile", &profile)?)
                .map_err(|e| ve(py, "VerificationProfile", &e))?,
        };
        let plan: VerificationExecutionPlan =
            match execution_plan.cast::<PyVerificationExecutionPlan>() {
                Ok(own) => own.get().inner.clone(),
                Err(_) => load_value(model_input(py, "VerificationExecutionPlan", &execution_plan)?)
                    .map_err(|e| ve(py, "VerificationExecutionPlan", &e))?,
            };
        let inner =
            ResolvedVerificationBinding::from_profile(&profile, plan).map_err(PyValueError::new_err)?;
        Ok(Py::new(py, Self { inner, given: GivenFields::unrecorded() })?)
    }

    /// Return a deterministic integrity fingerprint for the complete binding.
    #[getter]
    fn digest(&self) -> String {
        self.inner.digest()
    }

    /// Return a self-authenticating JSON-compatible persisted envelope.
    fn snapshot(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.snapshot())
    }

    /// Restore a persisted binding only if its admission digest still matches.
    #[classmethod]
    fn from_snapshot(cls: &Bound<'_, PyType>, snapshot: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        let value = model_input(py, "ResolvedVerificationBinding", &snapshot)?;
        let inner =
            ResolvedVerificationBinding::from_snapshot(&value).map_err(PyValueError::new_err)?;
        Ok(Py::new(py, Self { inner, given: GivenFields::unrecorded() })?)
    }
});

vmodel!(PyVerificationFinding, "VerificationFinding", VerificationFinding, {
    code: [json],
    severity: [via intern_severity],
    evidence_record_ids: [seqstr],
    citation_spans: [seqwrap PyCitationSpan],
    repair_hint: [json],
});

vmodel!(PyVerificationResourceUse, "VerificationResourceUse", VerificationResourceUse, {
    tokens: [json],
    duration_ms: [json],
    cost_microunits: [json],
});

vmodel!(PyVerificationCheckResult, "VerificationCheckResult", VerificationCheckResult, {
    check_id: [json],
    revision: [json],
    status: [via intern_check_status],
    severity: [via intern_severity],
    findings: [seqwrap PyVerificationFinding],
    deterministic: [json],
    idempotent: [json],
    resource_use: [wrap PyVerificationResourceUse],
});

vmodel!(PyVerificationReport, "VerificationReport", VerificationReport, {
    report_id: [json],
    candidate_id: [json],
    profile_id: [json],
    profile_revision: [json],
    results: [seqwrap PyVerificationCheckResult],
    decision: [via intern_release_decision],
});

vmodel!(
    PyCandidateReleasedProjection,
    "CandidateReleasedProjection",
    CandidateReleasedProjection,
    {
        candidate_id: [json],
        report_id: [json],
        decision: [via intern_release_decision],
        content_reference: [json],
        content_blocks: [blocks],
        artifacts: [seqwrap PyArtifactDeclaration],
        citations: [seqwrap PyCitationSpan],
        evidence_ledger: [wrap PyEvidenceLedgerReference],
        delivery_mode: [via intern_delivery_mode],
    },
    extra {
        /// Build a projection only from a terminal release/warn lifecycle.
        #[classmethod]
        fn from_lifecycle(
            cls: &Bound<'_, PyType>,
            lifecycle: Bound<'_, PyAny>,
        ) -> PyResult<Py<Self>> {
            let py = cls.py();
            let lifecycle: VerificationLifecycle =
                match lifecycle.cast::<PyVerificationLifecycle>() {
                    Ok(own) => own.get().inner.clone(),
                    Err(_) => load_value(model_input(py, "VerificationLifecycle", &lifecycle)?)
                        .map_err(|e| ve(py, "VerificationLifecycle", &e))?,
                };
            let inner = CandidateReleasedProjection::from_lifecycle(&lifecycle)
                .map_err(PyValueError::new_err)?;
            Ok(Py::new(py, Self { inner, given: GivenFields::unrecorded() })?)
        }

        /// Return the stable JSON payload for a reader-facing projection.
        fn event_payload(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
            json_to_py(py, &self.inner.event_payload())
        }
    }
);

vmodel!(PyVerificationLifecycle, "VerificationLifecycle", VerificationLifecycle, {
    state: [via intern_state],
    ledger: [optwrap PyEvidenceLedger],
    candidate: [optwrap PyCandidateBundle],
    report: [optwrap PyVerificationReport],
    repair_cycles: [json],
    restore_error: [json],
}, extra {
    /// Return the next legal lifecycle state without mutating prior state.
    fn transition_to(&self, py: Python<'_>, state: Bound<'_, PyAny>) -> PyResult<Self> {
        let state = extract_state(&state)?;
        let inner = self
            .inner
            .transition_to(state)
            .map_err(|e| lifecycle_error(py, e))?;
        Ok(Self { inner, given: GivenFields::unrecorded() })
    }

    /// Attach a report and enter its matching terminal decision state.
    fn terminalize(&self, py: Python<'_>, report: Bound<'_, PyAny>) -> PyResult<Self> {
        let report: VerificationReport = match report.cast::<PyVerificationReport>() {
            Ok(own) => own.get().inner.clone(),
            Err(_) => load_value(model_input(py, "VerificationReport", &report)?)
                .map_err(|e| ve(py, "VerificationReport", &e))?,
        };
        let inner = self
            .inner
            .terminalize(report)
            .map_err(|e| lifecycle_error(py, e))?;
        Ok(Self { inner, given: GivenFields::unrecorded() })
    }

    /// Produce deterministic JSON-compatible state for a run snapshot.
    fn snapshot(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.snapshot())
    }

    /// Restore typed lifecycle state; malformed durable data fails closed.
    #[classmethod]
    fn from_snapshot(cls: &Bound<'_, PyType>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        let payload = model_input(py, "VerificationLifecycle", &value).unwrap_or(Value::Null);
        let inner = VerificationLifecycle::from_snapshot(&payload);
        Ok(Py::new(py, Self { inner, given: GivenFields::unrecorded() })?)
    }
});

/// Return whether no further lifecycle phase may be entered.
///
/// This asks whether the value is one of the terminal phases, so a value that
/// names no phase at all simply is not one of them.
#[pyfunction]
#[pyo3(name = "is_terminal_verification_state")]
fn py_is_terminal(state: Bound<'_, PyAny>) -> bool {
    match extract_state(&state) {
        Ok(state) => is_terminal_verification_state(state),
        Err(_) => false,
    }
}

#[pyfunction]
#[pyo3(name = "assert_verification_transition")]
fn py_assert_transition(
    py: Python<'_>,
    from_state: Bound<'_, PyAny>,
    to_state: Bound<'_, PyAny>,
) -> PyResult<()> {
    let from = extract_state(&from_state)?;
    let to = extract_state(&to_state)?;
    assert_verification_transition(from, to).map_err(|e| transition_error(py, &e))
}

// ---------------------------------------------------------------------------
// conversion seams for callers outside this module
// ---------------------------------------------------------------------------

/// Read a delivery binding off whatever a caller passed.
///
/// `None` is the historical public stream; anything else must name one of the
/// two admitted postures.
pub(crate) fn delivery_from_py(
    obj: Option<&Bound<'_, PyAny>>,
) -> PyResult<Option<VerificationDelivery>> {
    let Some(obj) = obj else {
        return Ok(None);
    };
    if obj.is_none() {
        return Ok(None);
    }
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    VerificationDelivery::parse(&text)
        .map(Some)
        .map_err(|e| ve(obj.py(), "VerificationDelivery", &e))
}

/// Hand a delivery binding back as the facade's interned member.
pub(crate) fn wrap_delivery(
    py: Python<'_>,
    value: Option<VerificationDelivery>,
) -> PyResult<Py<PyAny>> {
    match value {
        None => Ok(py.None()),
        Some(delivery) => intern_verification_delivery(py, delivery),
    }
}

/// Read a lifecycle off the native class or off plain data.
pub(crate) fn lifecycle_from_py(obj: &Bound<'_, PyAny>) -> PyResult<VerificationLifecycle> {
    if let Ok(own) = obj.cast::<PyVerificationLifecycle>() {
        return Ok(own.get().inner.clone());
    }
    let value = model_input(obj.py(), "VerificationLifecycle", obj)?;
    load_value(value).map_err(|e| ve(obj.py(), "VerificationLifecycle", &e))
}

/// Hand a lifecycle back as the native class.
pub(crate) fn wrap_lifecycle(
    py: Python<'_>,
    inner: VerificationLifecycle,
) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, PyVerificationLifecycle { inner, given: GivenFields::unrecorded() })?.into_any())
}

/// Hand a terminal candidate projection back as the native class.
pub(crate) fn wrap_candidate_released_projection(
    py: Python<'_>,
    inner: CandidateReleasedProjection,
) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, PyCandidateReleasedProjection { inner, given: GivenFields::unrecorded() })?.into_any())
}

/// Read a sealed candidate off the native class or off plain data.
pub(crate) fn candidate_bundle_from_py(obj: &Bound<'_, PyAny>) -> PyResult<CandidateBundle> {
    if let Ok(own) = obj.cast::<PyCandidateBundle>() {
        return Ok(own.get().inner.clone());
    }
    let value = model_input(obj.py(), "CandidateBundle", obj)?;
    load_value(value).map_err(|e| ve(obj.py(), "CandidateBundle", &e))
}

/// Read one typed observation off the native class or off plain data.
pub(crate) fn evidence_record_from_py(obj: &Bound<'_, PyAny>) -> PyResult<EvidenceRecord> {
    if let Ok(own) = obj.cast::<PyEvidenceRecord>() {
        return Ok(own.get().inner.clone());
    }
    let value = model_input(obj.py(), "EvidenceRecord", obj)?;
    load_value(value).map_err(|e| ve(obj.py(), "EvidenceRecord", &e))
}

/// Read a registered producer binding off the native class or off plain data.
pub(crate) fn producer_binding_from_py(
    obj: &Bound<'_, PyAny>,
) -> PyResult<EvidenceProducerBinding> {
    if let Ok(own) = obj.cast::<PyEvidenceProducerBinding>() {
        return Ok(own.get().inner.clone());
    }
    let value = model_input(obj.py(), "EvidenceProducerBinding", obj)?;
    load_value(value).map_err(|e| ve(obj.py(), "EvidenceProducerBinding", &e))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "verification",
        "protocore._native.contracts.verification",
    )?;
    m.add_class::<PyRunTreeOrigin>()?;
    m.add_class::<PyEvidenceProducerBinding>()?;
    m.add_class::<PyRequirementsManifest>()?;
    m.add_class::<PyArtifactDeclaration>()?;
    m.add_class::<PyCitationSpan>()?;
    m.add_class::<PyEvidenceRecord>()?;
    m.add_class::<PyInheritedEvidencePrefix>()?;
    m.add_class::<PyEvidenceLedger>()?;
    m.add_class::<PyEvidenceLedgerReference>()?;
    m.add_class::<PyCandidateBundle>()?;
    m.add_class::<PyVerificationCheckSelector>()?;
    m.add_class::<PyVerificationExecutionBindingReference>()?;
    m.add_class::<PyResolvedVerificationCheck>()?;
    m.add_class::<PyVerificationExecutionPlan>()?;
    m.add_class::<PyResolvedVerificationBinding>()?;
    m.add_class::<PyVerificationBudget>()?;
    m.add_class::<PyVerificationProfile>()?;
    m.add_class::<PyVerificationFinding>()?;
    m.add_class::<PyVerificationResourceUse>()?;
    m.add_class::<PyVerificationCheckResult>()?;
    m.add_class::<PyVerificationReport>()?;
    m.add_class::<PyCandidateReleasedProjection>()?;
    m.add_class::<PyVerificationLifecycle>()?;
    m.add_function(wrap_pyfunction!(py_is_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(py_assert_transition, &m)?)?;
    Ok(())
}
