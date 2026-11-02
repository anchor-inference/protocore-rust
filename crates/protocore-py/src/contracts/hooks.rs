// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::hooks::{
    HOOK_ACTION_ALLOW, HOOK_ACTION_DENY, HOOK_ACTION_MODIFY, HookInvocation, HookResult, HookSpec,
};

use crate::compat::register_submodule;
use crate::frozen_py_model;

frozen_py_model!(
    PyHookResult,
    "HookResult",
    "protocore.contracts.hooks",
    HookResult
);
frozen_py_model!(
    PyHookSpec,
    "HookSpec",
    "protocore.contracts.hooks",
    HookSpec,
    // `executor` is deliberately absent: upstream types it as a Literal alias,
    // not an enum, so it reads back as the plain string it was written as.
    interned = [("event", "protocore.contracts.types", "HookEvent")]
);
frozen_py_model!(
    PyHookInvocation,
    "HookInvocation",
    "protocore.contracts.hooks",
    HookInvocation,
    interned = [("hook_event", "protocore.contracts.types", "HookEvent")]
);

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "hooks", "protocore._native.contracts.hooks")?;
    m.add("HOOK_ACTION_ALLOW", HOOK_ACTION_ALLOW)?;
    m.add("HOOK_ACTION_DENY", HOOK_ACTION_DENY)?;
    m.add("HOOK_ACTION_MODIFY", HOOK_ACTION_MODIFY)?;
    m.add_class::<PyHookResult>()?;
    m.add_class::<PyHookSpec>()?;
    m.add_class::<PyHookInvocation>()?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyHookInvocation, "HookInvocation");
crate::model_class_copy!(PyHookInvocation, "HookInvocation", HookInvocation);
crate::model_class_validate_json!(PyHookInvocation, "HookInvocation", HookInvocation);
crate::model_class_meta!(PyHookResult, "HookResult");
crate::model_class_copy!(PyHookResult, "HookResult", HookResult);
crate::model_class_validate_json!(PyHookResult, "HookResult", HookResult);
crate::model_class_meta!(PyHookSpec, "HookSpec");
crate::model_class_copy!(PyHookSpec, "HookSpec", HookSpec);
crate::model_class_validate_json!(PyHookSpec, "HookSpec", HookSpec);
