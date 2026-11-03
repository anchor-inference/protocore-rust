// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.tool_registry`: the visibility policy and the tool
//! groups as models of the base, over the crate's.

use protocore::contracts::tool_registry::{TOOL_GROUP_LOADS, ToolGroup, ToolVisibilityPolicy};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;
use pyo3::types::PyTuple;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.tool_registry";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyToolVisibilityPolicy,
    "ToolVisibilityPolicy",
    "protocore.contracts.tool_registry",
    ToolVisibilityPolicy,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolVisibilityPolicy, "ToolVisibilityPolicy");
crate::model_pydantic_schema!(PyToolVisibilityPolicy);

frozen_py_model!(
    PyToolGroup,
    "ToolGroup",
    "protocore.contracts.tool_registry",
    ToolGroup,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolGroup, "ToolGroup");
crate::model_pydantic_schema!(PyToolGroup);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyToolVisibilityPolicy>()?;
    ns.add_class::<PyToolGroup>()?;
    ns.add("TOOL_GROUP_LOADS", PyTuple::new(m.py(), TOOL_GROUP_LOADS)?)?;
    Ok(())
}
