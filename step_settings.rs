// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.step_settings` under the model base, over the crate's
//! (`protocore::contracts::step_settings`).

use protocore::contracts::step_settings::{StepSettings};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.step_settings";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyStepSettings,
    "StepSettings",
    "protocore.contracts.step_settings",
    StepSettings,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyStepSettings, "StepSettings");
crate::model_pydantic_schema!(PyStepSettings);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyStepSettings>()?;
    Ok(())
}
