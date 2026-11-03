// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.resilience` under the model base, over the crate's
//! (`protocore::contracts::resilience`).

use protocore::contracts::resilience::{ResilienceDecision, RetryBudgetState, TransportCallSpec};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.resilience";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyResilienceDecision,
    "ResilienceDecision",
    "protocore.contracts.resilience",
    ResilienceDecision,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyResilienceDecision, "ResilienceDecision");
crate::model_pydantic_schema!(PyResilienceDecision);

frozen_py_model!(
    PyRetryBudgetState,
    "RetryBudgetState",
    "protocore.contracts.resilience",
    RetryBudgetState,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyRetryBudgetState, "RetryBudgetState");
crate::model_pydantic_schema!(PyRetryBudgetState);

frozen_py_model!(
    PyTransportCallSpec,
    "TransportCallSpec",
    "protocore.contracts.resilience",
    TransportCallSpec,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyTransportCallSpec, "TransportCallSpec");
crate::model_pydantic_schema!(PyTransportCallSpec);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyResilienceDecision>()?;
    ns.add_class::<PyRetryBudgetState>()?;
    ns.add_class::<PyTransportCallSpec>()?;
    Ok(())
}
