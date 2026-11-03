// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.attempt_ledger` under the model base, over the crate's
//! (`protocore::contracts::attempt_ledger`).

use protocore::contracts::attempt_ledger::{
    AttemptRecord, DeliverableDeclaration, VerificationRecord,
};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.attempt_ledger";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyDeliverableDeclaration,
    "DeliverableDeclaration",
    "protocore.contracts.attempt_ledger",
    DeliverableDeclaration,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyDeliverableDeclaration, "DeliverableDeclaration");
crate::model_pydantic_schema!(PyDeliverableDeclaration);

frozen_py_model!(
    PyVerificationRecord,
    "VerificationRecord",
    "protocore.contracts.attempt_ledger",
    VerificationRecord,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyVerificationRecord, "VerificationRecord");
crate::model_pydantic_schema!(PyVerificationRecord);

frozen_py_model!(
    PyAttemptRecord,
    "AttemptRecord",
    "protocore.contracts.attempt_ledger",
    AttemptRecord,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyAttemptRecord, "AttemptRecord");
crate::model_pydantic_schema!(PyAttemptRecord);

/// The current time in UTC, the default of a timestamp field.
#[pyfunction]
fn _utc_now(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let datetime = py.import("datetime")?;
    datetime
        .getattr("datetime")?
        .call_method1("now", (datetime.getattr("UTC")?,))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    crate::bind::leaves::add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_utc_now, &ns)?)?;
    ns.add_class::<PyDeliverableDeclaration>()?;
    ns.add_class::<PyVerificationRecord>()?;
    ns.add_class::<PyAttemptRecord>()?;
    Ok(())
}
