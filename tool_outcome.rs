// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.tool_outcome` under the model base, over the crate's
//! (`protocore::contracts::tool_outcome`).

use protocore::contracts::tool_outcome::{ToolInvocationRecord};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.tool_outcome";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyToolInvocationRecord,
    "ToolInvocationRecord",
    "protocore.contracts.tool_outcome",
    ToolInvocationRecord,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolInvocationRecord, "ToolInvocationRecord");
crate::model_pydantic_schema!(PyToolInvocationRecord);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyToolInvocationRecord>()?;
    Ok(())
}
