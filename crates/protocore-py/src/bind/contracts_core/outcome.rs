// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.outcome`: `RunCause`, why a run did not simply complete.

use protocore::contracts::outcome::RunCause;
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.outcome";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyRunCause,
    "RunCause",
    "protocore.contracts.outcome",
    RunCause,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyRunCause, "RunCause");
crate::model_pydantic_schema!(PyRunCause);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyRunCause>()?;
    Ok(())
}
