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

/// Hook action constants: the return shape of a hook execution. Each is the
/// interned text, as the pin's class constants are, so it is the very object
/// `HookResult.action` holds (`result.action is HookActionKind.DENY`).
#[pyclass(name = "HookActionKind", module = "protocore.contracts.hooks")]
struct PyHookActionKind;

#[pymethods]
impl PyHookActionKind {
    #[classattr]
    #[pyo3(name = "ALLOW")]
    fn allow(py: Python<'_>) -> Py<pyo3::types::PyString> {
        pyo3::types::PyString::intern(py, "allow").unbind()
    }
    #[classattr]
    #[pyo3(name = "DENY")]
    fn deny(py: Python<'_>) -> Py<pyo3::types::PyString> {
        pyo3::types::PyString::intern(py, "deny").unbind()
    }
    #[classattr]
    #[pyo3(name = "MODIFY")]
    fn modify(py: Python<'_>) -> Py<pyo3::types::PyString> {
        pyo3::types::PyString::intern(py, "modify").unbind()
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyHookActionKind>()?;
    ns.add_class::<PyHookResult>()?;
    ns.add_class::<PyHookSpec>()?;
    ns.add_class::<PyHookInvocation>()?;
    Ok(())
}
