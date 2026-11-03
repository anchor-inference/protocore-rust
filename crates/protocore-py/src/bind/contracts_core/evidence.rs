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

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.evidence";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyRequirementsManifest,
    "RequirementsManifest",
    "protocore.contracts.evidence",
    RequirementsManifest,
    interned = [],
    host = [],
    validate = checked,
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
    Ok(())
}
