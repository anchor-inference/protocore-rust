// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.hooks` under the model base, over the crate's
//! (`protocore::contracts::hooks`).

use protocore::contracts::hooks::{HookInvocation, HookResult, HookSpec};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.hooks";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyHookResult,
    "HookResult",
    "protocore.contracts.hooks",
    HookResult,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyHookResult, "HookResult");
crate::model_pydantic_schema!(PyHookResult);

frozen_py_model!(
    PyHookSpec,
    "HookSpec",
    "protocore.contracts.hooks",
    HookSpec,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyHookSpec, "HookSpec");
crate::model_pydantic_schema!(PyHookSpec);

frozen_py_model!(
    PyHookInvocation,
    "HookInvocation",
    "protocore.contracts.hooks",
    HookInvocation,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyHookInvocation, "HookInvocation");
crate::model_pydantic_schema!(PyHookInvocation);

/// Hook action constants: the return shape of a hook execution.
#[pyclass(name = "HookActionKind", module = "protocore.contracts.hooks")]
struct PyHookActionKind;

#[pymethods]
impl PyHookActionKind {
    #[classattr]
    const ALLOW: &'static str = "allow";
    #[classattr]
    const DENY: &'static str = "deny";
    #[classattr]
    const MODIFY: &'static str = "modify";
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyHookActionKind>()?;
    ns.add_class::<PyHookResult>()?;
    ns.add_class::<PyHookSpec>()?;
    ns.add_class::<PyHookInvocation>()?;
    Ok(())
}
