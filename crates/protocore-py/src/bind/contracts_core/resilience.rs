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

#[pymethods]
impl PyRetryBudgetState {
    /// Token level at/below which a retry is suppressed.
    #[getter]
    fn suppress_threshold<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        slf.getattr("max_tokens")?
            .mul(slf.getattr("suppress_below_ratio")?)
    }

    /// Whether the next retry must be suppressed (bucket too low).
    fn should_suppress_retry(slf: &Bound<'_, Self>) -> PyResult<bool> {
        slf.getattr("tokens")?.le(Self::suppress_threshold(slf)?)
    }

    /// Spend one token on an issued retry (floored at 0).
    fn consume_retry(slf: &Bound<'_, Self>) -> PyResult<()> {
        let py = slf.py();
        let spent = slf.getattr("tokens")?.sub(1.0_f64)?;
        let floor = 0.0_f64.into_pyobject(py)?.into_any();
        // `max(0.0, tokens - 1.0)`: the first of equals wins, as in Python.
        let kept = if spent.gt(&floor)? { spent } else { floor };
        slf.setattr("tokens", kept)
    }

    /// Deposit `token_ratio` tokens on a success (capped).
    fn deposit_success(slf: &Bound<'_, Self>) -> PyResult<()> {
        let grown = slf.getattr("tokens")?.add(slf.getattr("token_ratio")?)?;
        let cap = slf.getattr("max_tokens")?;
        // `min(max_tokens, tokens + token_ratio)`.
        let kept = if grown.lt(&cap)? { grown } else { cap };
        slf.setattr("tokens", kept)
    }

    /// Construct a fresh, full bucket.
    #[classmethod]
    #[pyo3(signature = (*, max_tokens, token_ratio, suppress_below_ratio))]
    fn full<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        max_tokens: &Bound<'py, PyAny>,
        token_ratio: &Bound<'py, PyAny>,
        suppress_below_ratio: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kwargs = pyo3::types::PyDict::new(cls.py());
        kwargs.set_item("tokens", max_tokens)?;
        kwargs.set_item("max_tokens", max_tokens)?;
        kwargs.set_item("token_ratio", token_ratio)?;
        kwargs.set_item("suppress_below_ratio", suppress_below_ratio)?;
        cls.call((), Some(&kwargs))
    }
}

fn classes(py: Python<'_>, listed: &[&str]) -> PyResult<Py<PyAny>> {
    let class = crate::bind::leaves::facade_attr(py, MODULE, "ResilienceErrorClass")?;
    let members = listed
        .iter()
        .map(|name| class.getattr(*name))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(pyo3::types::PyFrozenSet::new(py, &members)?
        .into_any()
        .unbind())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "RETRYABLE_ERROR_CLASSES" => Some(classes(
            py,
            &[
                "transient_retryable",
                "rate_limited",
                "timeout_rebuild",
                "unknown",
            ],
        )?),
        "TRANSPORT_DOWN_ERROR_CLASSES" => Some(classes(
            py,
            &["transient_retryable", "rate_limited", "timeout_rebuild"],
        )?),
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyResilienceDecision>()?;
    ns.add_class::<PyRetryBudgetState>()?;
    ns.add_class::<PyTransportCallSpec>()?;
    crate::bind::contracts_core::support::chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
