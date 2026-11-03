// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.middleware` under the model base, over the crate's
//! (`protocore::contracts::middleware`).

use protocore::contracts::middleware::{LifecycleScope, LifecycleContext, LifecycleDecision, LifecycleFailure, LifecycleOutcome};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.middleware";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyLifecycleScope,
    "LifecycleScope",
    "protocore.contracts.middleware",
    LifecycleScope,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleScope, "LifecycleScope");
crate::model_pydantic_schema!(PyLifecycleScope);

frozen_py_model!(
    PyLifecycleContext,
    "LifecycleContext",
    "protocore.contracts.middleware",
    LifecycleContext,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleContext, "LifecycleContext");
crate::model_pydantic_schema!(PyLifecycleContext);

frozen_py_model!(
    PyLifecycleDecision,
    "LifecycleDecision",
    "protocore.contracts.middleware",
    LifecycleDecision,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleDecision, "LifecycleDecision");
crate::model_pydantic_schema!(PyLifecycleDecision);

frozen_py_model!(
    PyLifecycleFailure,
    "LifecycleFailure",
    "protocore.contracts.middleware",
    LifecycleFailure,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleFailure, "LifecycleFailure");
crate::model_pydantic_schema!(PyLifecycleFailure);

frozen_py_model!(
    PyLifecycleOutcome,
    "LifecycleOutcome",
    "protocore.contracts.middleware",
    LifecycleOutcome,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleOutcome, "LifecycleOutcome");
crate::model_pydantic_schema!(PyLifecycleOutcome);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyLifecycleScope>()?;
    ns.add_class::<PyLifecycleContext>()?;
    ns.add_class::<PyLifecycleDecision>()?;
    ns.add_class::<PyLifecycleFailure>()?;
    ns.add_class::<PyLifecycleOutcome>()?;
    Ok(())
}
