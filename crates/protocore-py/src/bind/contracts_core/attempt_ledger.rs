// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.attempt_ledger` under the model base, over the crate's
//! (`protocore::contracts::attempt_ledger`).

use protocore::contracts::attempt_ledger::{
    AttemptLedger, AttemptRecord, DeliverableDeclaration, VerificationRecord,
};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.attempt_ledger";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyDeliverableDeclaration,
    "DeliverableDeclaration",
    "protocore.contracts.attempt_ledger",
    DeliverableDeclaration,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyDeliverableDeclaration, "DeliverableDeclaration");
crate::model_pydantic_schema!(PyDeliverableDeclaration);

frozen_py_model!(
    PyVerificationRecord,
    "VerificationRecord",
    "protocore.contracts.attempt_ledger",
    VerificationRecord,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyVerificationRecord, "VerificationRecord");
crate::model_pydantic_schema!(PyVerificationRecord);

frozen_py_model!(
    PyAttemptRecord,
    "AttemptRecord",
    "protocore.contracts.attempt_ledger",
    AttemptRecord,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyAttemptRecord, "AttemptRecord");
crate::model_pydantic_schema!(PyAttemptRecord);

/// The current time in UTC, the default of a timestamp field.
#[pyfunction]
fn _utc_now(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let datetime = py.import("datetime")?;
    datetime
        .getattr("datetime")?
        .call_method1("now", (datetime.getattr("UTC")?,))
}

frozen_py_model!(
    PyAttemptLedger,
    "AttemptLedger",
    "protocore.contracts.attempt_ledger",
    AttemptLedger,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
    mirror = ["attempts", "verifications"],
    private = [("_declared_order", crate::types::model::empty_dict)],
);
crate::model_class_meta!(PyAttemptLedger, "AttemptLedger");
crate::model_pydantic_schema!(PyAttemptLedger);

fn none_of(py: Python<'_>) -> Bound<'_, PyAny> {
    py.None().into_bound(py)
}

/// The latest verification of `path`, or `None`.
fn latest_for<'py>(
    ledger: &Bound<'py, PyAny>,
    path: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = ledger.py();
    let verifications = ledger.getattr("verifications")?;
    let reversed = py
        .import("builtins")?
        .getattr("reversed")?
        .call1((verifications,))?;
    for record in reversed.try_iter()? {
        let record = record?;
        if record.getattr("deliverable_path")?.eq(path)? {
            return Ok(record);
        }
    }
    Ok(none_of(py))
}

fn declarations<'py>(ledger: &Bound<'py, PyAny>) -> PyResult<Vec<Bound<'py, PyAny>>> {
    ledger
        .getattr("declared_deliverables")?
        .call_method0("values")?
        .try_iter()?
        .collect()
}

fn required_declarations<'py>(ledger: &Bound<'py, PyAny>) -> PyResult<Vec<Bound<'py, PyAny>>> {
    let mut out = Vec::new();
    for declaration in declarations(ledger)? {
        if declaration.getattr("required")?.is_truthy()? {
            out.push(declaration);
        }
    }
    Ok(out)
}

#[pymethods]
impl PyAttemptLedger {
    /// Record a declared deliverable (see the reference for the batch-order rules).
    #[pyo3(signature = (declaration, *, order=None, group=None))]
    fn declare(
        slf: &Bound<'_, Self>,
        declaration: &Bound<'_, PyAny>,
        order: Option<Bound<'_, PyAny>>,
        group: Option<Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let path = declaration.getattr("path")?;
        let declared = slf.getattr("declared_deliverables")?;
        let tracked = slf.getattr("_declared_order")?;
        let Some(order) = order.filter(|order| !order.is_none()) else {
            declared.set_item(&path, declaration)?;
            if tracked.contains(&path)? {
                tracked.del_item(&path)?;
            }
            return Ok(());
        };
        let key = match group {
            Some(group) if group.is_truthy()? => group,
            _ => pyo3::types::PyString::new(slf.py(), "").into_any(),
        };
        let previous = tracked.call_method1("get", (&path,))?;
        let wins = if previous.is_none() {
            true
        } else {
            previous.get_item(0)?.ne(&key)? || order.ge(previous.get_item(1)?)?
        };
        if wins {
            declared.set_item(&path, declaration)?;
            tracked.set_item(&path, (key, order))?;
        }
        Ok(())
    }

    fn record_attempt(slf: &Bound<'_, Self>, record: &Bound<'_, PyAny>) -> PyResult<()> {
        slf.getattr("attempts")?.call_method1("append", (record,))?;
        Ok(())
    }

    fn record_verification(slf: &Bound<'_, Self>, record: &Bound<'_, PyAny>) -> PyResult<()> {
        slf.getattr("verifications")?
            .call_method1("append", (record,))?;
        Ok(())
    }

    fn latest_verification_for<'py>(
        slf: &Bound<'py, Self>,
        path: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        latest_for(slf.as_any(), path)
    }

    fn required_declarations<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<Bound<'py, pyo3::types::PyList>> {
        pyo3::types::PyList::new(slf.py(), required_declarations(slf.as_any())?)
    }

    /// True iff every required declared deliverable has a verification with `exists`.
    fn required_verified_exists(slf: &Bound<'_, Self>) -> PyResult<bool> {
        for declaration in required_declarations(slf.as_any())? {
            let latest = latest_for(slf.as_any(), &declaration.getattr("path")?)?;
            if latest.is_none() || !latest.getattr("exists")?.is_truthy()? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// True iff every required deliverable that has a schema check also passed it.
    fn required_verified_valid(slf: &Bound<'_, Self>) -> PyResult<bool> {
        for declaration in required_declarations(slf.as_any())? {
            let latest = latest_for(slf.as_any(), &declaration.getattr("path")?)?;
            if latest.is_none() {
                return Ok(false);
            }
            if latest
                .getattr("valid_by_schema")?
                .is(&pyo3::types::PyBool::new(slf.py(), false).to_owned())
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn unresolved_required_count(slf: &Bound<'_, Self>) -> PyResult<i64> {
        let mut count = 0;
        for declaration in declarations(slf.as_any())? {
            if !declaration.getattr("required")?.is_truthy()? {
                continue;
            }
            let latest = latest_for(slf.as_any(), &declaration.getattr("path")?)?;
            if latest.is_none() || !latest.getattr("exists")?.is_truthy()? {
                count += 1;
            }
        }
        Ok(count)
    }

    fn declarations_by_agent<'py>(
        slf: &Bound<'py, Self>,
        agent_id: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, pyo3::types::PyList>> {
        let mut out = Vec::new();
        for declaration in declarations(slf.as_any())? {
            if declaration.getattr("declared_by_agent")?.eq(agent_id)? {
                out.push(declaration);
            }
        }
        pyo3::types::PyList::new(slf.py(), out)
    }

    fn any_self_reported_success(slf: &Bound<'_, Self>) -> PyResult<bool> {
        for attempt in slf.getattr("attempts")?.try_iter()? {
            if attempt?.getattr("self_reported_status")?.eq("success")? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn any_partial_deliverable_exists(slf: &Bound<'_, Self>) -> PyResult<bool> {
        for declaration in declarations(slf.as_any())? {
            let latest = latest_for(slf.as_any(), &declaration.getattr("path")?)?;
            if !latest.is_none() && latest.getattr("exists")?.is_truthy()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Decide the run's outcome from declarations and verifications.
    fn compute_outcome(slf: &Bound<'_, Self>) -> PyResult<&'static str> {
        let ledger = slf.as_any();
        if !ledger.getattr("declared_deliverables")?.is_truthy()? {
            return Ok("unknown");
        }
        let has_required = !required_declarations(ledger)?.is_empty();
        if has_required
            && Self::required_verified_exists(slf)?
            && Self::required_verified_valid(slf)?
        {
            return Ok("completed");
        }
        if !has_required {
            let mut all = true;
            for declaration in declarations(ledger)? {
                let latest = latest_for(ledger, &declaration.getattr("path")?)?;
                let found = !latest.is_none()
                    && latest.getattr("exists")?.is_truthy()?
                    && !latest
                        .getattr("valid_by_schema")?
                        .is(&pyo3::types::PyBool::new(slf.py(), false).to_owned());
                if !found {
                    all = false;
                    break;
                }
            }
            if all {
                return Ok("completed");
            }
        }
        if Self::any_self_reported_success(slf)? && Self::any_partial_deliverable_exists(slf)? {
            return Ok("partial");
        }
        Ok("failed")
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyAttemptLedger>()?;
    crate::bind::leaves::add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_utc_now, &ns)?)?;
    ns.add_class::<PyDeliverableDeclaration>()?;
    ns.add_class::<PyVerificationRecord>()?;
    ns.add_class::<PyAttemptRecord>()?;
    Ok(())
}
