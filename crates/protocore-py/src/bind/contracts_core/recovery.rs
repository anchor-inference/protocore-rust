// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.recovery`: the one allowance every recovery layer
//! draws from, and when a host may re-drive a failed run.
//!
//! `RecoveryBudget` is a mutable, slotted dataclass of the pin made native.
//! Its five fields are the Python objects it holds (`by_kind` is the dict
//! the caller reads and writes), and its methods are the pin's, over those
//! objects with Python's own comparison and arithmetic, so a field set to a
//! value of another type behaves as it does there. [`to_crate`] reads the
//! crate's copy of it.

use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyFrozenSet, PyInt, PyTuple};

use crate::bind::contracts_core::dataclass::mutable_dataclass;
use crate::bind::contracts_core::support::getattr_opt;
use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.contracts.recovery";

const MAX_ATTEMPTS: usize = 0;
const MAX_SECONDS: usize = 1;
const ATTEMPTS: usize = 2;
const BY_KIND: usize = 3;
const STARTED_AT: usize = 4;

const OUTAGE_REASONS: [&str; 5] = [
    "rate_limit",
    "overloaded",
    "server_error",
    "timeout",
    "connection",
];
const OUTAGE_KINDS: [&str; 3] = ["llm_rate_limit", "llm_timeout", "llm_stream_idle"];
const OVERFLOW_KIND: &str = "llm_context_window_exceeded";

mutable_dataclass!(
    PyRecoveryBudget, "RecoveryBudget", "protocore.contracts.recovery", (slots);
    (MAX_ATTEMPTS, max_attempts, set_max_attempts),
    (MAX_SECONDS, max_seconds, set_max_seconds),
    (ATTEMPTS, attempts, set_attempts),
    (BY_KIND, by_kind, set_by_kind),
    (STARTED_AT, started_at, set_started_at),
);

impl PyRecoveryBudget {
    /// The crate's copy of this budget (fields of another shape read as unset).
    #[allow(dead_code)]
    pub(crate) fn to_crate(
        &self,
        py: Python<'_>,
    ) -> protocore::contracts::recovery::RecoveryBudget {
        let mut out = protocore::contracts::recovery::RecoveryBudget {
            max_attempts: self.value(py, MAX_ATTEMPTS).extract().ok(),
            max_seconds: self.value(py, MAX_SECONDS).extract().ok(),
            attempts: self.value(py, ATTEMPTS).extract().unwrap_or(0),
            started_at: self.value(py, STARTED_AT).extract().ok(),
            ..Default::default()
        };
        if let Ok(dict) = self.value(py, BY_KIND).cast_into::<PyDict>() {
            for (key, count) in dict.iter() {
                if let (Ok(key), Ok(count)) = (key.str(), count.extract::<i64>()) {
                    out.by_kind.insert(key.to_string(), count);
                }
            }
        }
        out
    }
}

fn now_of<'py>(py: Python<'py>, now: Option<Bound<'py, PyAny>>) -> PyResult<Bound<'py, PyAny>> {
    match now {
        Some(moment) if !moment.is_none() => Ok(moment),
        _ => py.import("time")?.getattr("time")?.call0(),
    }
}

fn kind_name<'py>(kind: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let held = getattr_opt(kind, "value")?.unwrap_or_else(|| kind.clone());
    Ok(held.str()?.into_any())
}

#[pyfunction]
fn _now<'py>(py: Python<'py>, now: Option<Bound<'py, PyAny>>) -> PyResult<Bound<'py, PyAny>> {
    now_of(py, now)
}

/// Whether `value` is a real non-negative integer count.
#[pyfunction]
fn _is_count(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    if value.is_instance_of::<PyBool>() || !value.is_instance_of::<PyInt>() {
        return Ok(false);
    }
    value.ge(0)
}

#[pyfunction]
fn _optional_count<'py>(value: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    if !_is_count(value)? {
        return Ok(None);
    }
    value.py().get_type::<PyInt>().call1((value,)).map(Some)
}

#[pyfunction]
fn _optional_seconds<'py>(value: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    if (value.is_instance_of::<PyInt>() || value.is_instance_of::<PyFloat>())
        && !value.is_instance_of::<PyBool>()
        && value.ge(0)?
    {
        return value.py().get_type::<PyFloat>().call1((value,)).map(Some);
    }
    Ok(None)
}

#[pymethods]
impl PyRecoveryBudget {
    #[classattr]
    fn __slots__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        let names: Vec<&str> = Self::spec().fields.iter().map(|f| f.name).collect();
        Ok(PyTuple::new(py, names)?.unbind())
    }

    /// Draws left in this stretch, or `None` when attempts are unbounded.
    #[getter]
    fn remaining_attempts<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let max = self.value(py, MAX_ATTEMPTS);
        if max.is_none() {
            return Ok(max);
        }
        let left = max.sub(self.value(py, ATTEMPTS))?;
        let zero = 0_i64.into_pyobject(py)?.into_any();
        // max(0, left)
        if left.gt(&zero)? { Ok(left) } else { Ok(zero) }
    }

    /// Seconds since the stretch's first draw; `0.0` before it.
    #[pyo3(signature = (now=None))]
    fn elapsed<'py>(
        &self,
        py: Python<'py>,
        now: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let started = self.value(py, STARTED_AT);
        let zero = PyFloat::new(py, 0.0).into_any();
        if started.is_none() {
            return Ok(zero);
        }
        let gap = now_of(py, now)?.sub(started)?;
        if gap.gt(&zero)? { Ok(gap) } else { Ok(zero) }
    }

    /// Whether one more draw, made `wait_seconds` from `now`, is within the bounds.
    #[pyo3(signature = (now=None, *, wait_seconds=None))]
    fn permits<'py>(
        slf: &Bound<'py, Self>,
        now: Option<Bound<'py, PyAny>>,
        wait_seconds: Option<Bound<'py, PyAny>>,
    ) -> PyResult<bool> {
        let py = slf.py();
        let (max_attempts, max_seconds, attempts, started) = {
            let this = slf.borrow();
            (
                this.value(py, MAX_ATTEMPTS),
                this.value(py, MAX_SECONDS),
                this.value(py, ATTEMPTS),
                this.value(py, STARTED_AT),
            )
        };
        if !max_attempts.is_none() && attempts.ge(&max_attempts)? {
            return Ok(false);
        }
        if !max_seconds.is_none() && !started.is_none() {
            let wait = wait_seconds.unwrap_or_else(|| PyFloat::new(py, 0.0).into_any());
            let elapsed = slf.call_method1("elapsed", (now,))?;
            return elapsed.add(wait)?.le(max_seconds);
        }
        Ok(true)
    }

    /// Spend one attempt on `kind`; `False`, with nothing spent, when the bounds refuse.
    #[pyo3(signature = (kind, now=None))]
    fn draw<'py>(
        slf: &Bound<'py, Self>,
        kind: &Bound<'py, PyAny>,
        now: Option<Bound<'py, PyAny>>,
    ) -> PyResult<bool> {
        let py = slf.py();
        let moment = now_of(py, now)?;
        if !slf.call_method1("permits", (&moment,))?.is_truthy()? {
            return Ok(false);
        }
        let (started, attempts, by_kind) = {
            let this = slf.borrow();
            (
                this.value(py, STARTED_AT),
                this.value(py, ATTEMPTS),
                this.value(py, BY_KIND),
            )
        };
        if started.is_none() {
            slf.borrow_mut().values[STARTED_AT] = moment.unbind();
        }
        slf.borrow_mut().values[ATTEMPTS] = attempts.add(1)?.unbind();
        let name = kind_name(kind)?;
        let count = by_kind.call_method1("get", (&name, 0))?;
        by_kind.set_item(name, count.add(1)?)?;
        Ok(true)
    }

    /// Draws made on `kind` in this stretch.
    fn spent_on<'py>(
        &self,
        py: Python<'py>,
        kind: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.value(py, BY_KIND)
            .call_method1("get", (kind_name(kind)?, 0))
    }

    /// End the stretch: the provider answered, so the allowance starts over.
    fn settle(&mut self, py: Python<'_>) {
        self.values[ATTEMPTS] = 0_i64.into_pyobject(py).expect("an int").into_any().unbind();
        self.values[BY_KIND] = PyDict::new(py).into_any().unbind();
        self.values[STARTED_AT] = py.None();
    }

    /// The JSON form a snapshot carries.
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("max_attempts", self.value(py, MAX_ATTEMPTS))?;
        out.set_item("max_seconds", self.value(py, MAX_SECONDS))?;
        out.set_item("attempts", self.value(py, ATTEMPTS))?;
        out.set_item(
            "by_kind",
            py.get_type::<PyDict>().call1((self.value(py, BY_KIND),))?,
        )?;
        out.set_item("started_at", self.value(py, STARTED_AT))?;
        Ok(out)
    }

    /// Read `to_dict` back; `None` for a payload that is not a mapping.
    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        raw: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let Ok(raw) = raw.cast::<PyDict>() else {
            return Ok(py.None().into_bound(py));
        };
        let get = |name: &str| -> PyResult<Bound<'py, PyAny>> {
            Ok(raw
                .get_item(name)?
                .unwrap_or_else(|| py.None().into_bound(py)))
        };
        let by_kind = PyDict::new(py);
        if let Ok(found) = get("by_kind")?.cast_into::<PyDict>() {
            for (key, value) in found.iter() {
                if _is_count(&value)? {
                    by_kind.set_item(key.str()?, value)?;
                }
            }
        }
        let attempts = _optional_count(&get("attempts")?)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("max_attempts", _optional_count(&get("max_attempts")?)?)?;
        kwargs.set_item("max_seconds", _optional_seconds(&get("max_seconds")?)?)?;
        // `_optional_count(...) or 0`
        let attempts = match attempts {
            Some(count) if count.is_truthy()? => count,
            _ => 0_i64.into_pyobject(py)?.into_any(),
        };
        kwargs.set_item("attempts", attempts)?;
        kwargs.set_item("by_kind", by_kind)?;
        kwargs.set_item("started_at", _optional_seconds(&get("started_at")?)?)?;
        cls.call((), Some(&kwargs))
    }
}

/// A fresh budget with the bounds `rc` states (read defensively).
#[pyfunction]
fn mint_recovery_budget<'py>(
    py: Python<'py>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let bound = |name: &str| -> PyResult<Bound<'py, PyAny>> {
        Ok(getattr_opt(rc, name)?.unwrap_or_else(|| py.None().into_bound(py)))
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "max_attempts",
        _optional_count(&bound("recovery_budget_max_attempts")?)?,
    )?;
    kwargs.set_item(
        "max_seconds",
        _optional_seconds(&bound("recovery_budget_max_seconds")?)?,
    )?;
    facade_attr(py, MODULE, "RecoveryBudget")?.call((), Some(&kwargs))
}

fn number_or_zero(value: Bound<'_, PyAny>) -> PyResult<f64> {
    if value.is_truthy()? {
        value.extract()
    } else {
        Ok(0.0)
    }
}

/// Seconds a host should wait before re-driving a failed run, or `None` not to.
#[pyfunction]
#[pyo3(signature = (outcome, cause, budget, rc, *, now=None))]
fn recoverable_after<'py>(
    outcome: &Bound<'py, PyAny>,
    cause: &Bound<'py, PyAny>,
    budget: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    now: Option<Bound<'py, PyAny>>,
) -> PyResult<Option<f64>> {
    let py = outcome.py();
    let failed = facade_attr(py, "protocore.contracts.outcome", "RunOutcome")?.getattr("failed")?;
    if !outcome.is(&failed) || cause.is_none() {
        return Ok(None);
    }
    let failure = cause.getattr("failure")?;
    let reason_of = |failure: &Bound<'py, PyAny>| -> PyResult<String> {
        let reason = failure.getattr("reason")?;
        Ok(getattr_opt(&reason, "value")?
            .unwrap_or(reason)
            .str()?
            .to_string())
    };
    let reason = if failure.is_none() {
        String::new()
    } else {
        reason_of(&failure)?
    };
    let kind: String = cause.getattr("kind")?.extract()?;
    let attr = |name: &str| -> PyResult<Bound<'py, PyAny>> {
        Ok(getattr_opt(rc, name)?.unwrap_or_else(|| py.None().into_bound(py)))
    };
    let spent =
        |kind: &str| -> PyResult<Bound<'py, PyAny>> { budget.call_method1("spent_on", (kind,)) };
    if kind == OVERFLOW_KIND || reason == "context_overflow" {
        let limit = attr("recovery_overflow_redrive_max_attempts")?;
        let limit = if limit.is_truthy()? {
            py.get_type::<PyInt>().call1((limit,))?
        } else {
            0_i64.into_pyobject(py)?.into_any()
        };
        if spent("overflow_redrive")?.ge(limit)? {
            return Ok(None);
        }
        let permits = budget.call_method1("permits", (now,))?.is_truthy()?;
        return Ok(permits.then_some(0.0));
    }
    let outage = if !failure.is_none() {
        failure.getattr("retryable")?.is_truthy()?
            && OUTAGE_REASONS.contains(&reason.as_str())
            && !permanent_reasons(py)?.contains(&reason)
    } else {
        OUTAGE_KINDS.contains(&kind.as_str())
    };
    if !outage {
        return Ok(None);
    }
    let base = number_or_zero(attr("recovery_redrive_backoff_base_seconds")?)?;
    let ceiling = number_or_zero(attr("recovery_redrive_backoff_max_seconds")?)?;
    let redrives: i64 = spent("redrive")?.extract()?;
    let mut delay = (base * 2f64.powi(redrives.clamp(0, i32::MAX as i64) as i32)).min(ceiling);
    if !failure.is_none() {
        let retry_after = failure.getattr("retry_after_seconds")?;
        if !retry_after.is_none() {
            delay = delay.max(retry_after.extract::<f64>()?);
        }
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("wait_seconds", delay)?;
    let allowed = budget
        .call_method("permits", (now,), Some(&kwargs))?
        .is_truthy()?;
    Ok(allowed.then_some(delay))
}

fn permanent_reasons(py: Python<'_>) -> PyResult<Vec<String>> {
    let set = facade_attr(py, "protocore.contracts.llm", "PERMANENT_FAILURE_REASONS")?;
    set.try_iter()?
        .map(|member| Ok(member?.getattr("value")?.str()?.to_string()))
        .collect()
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "OUTAGE_FAILURE_REASONS" => Some(PyFrozenSet::new(py, OUTAGE_REASONS)?.into_any().unbind()),
        "_OUTAGE_KINDS" => Some(PyFrozenSet::new(py, OUTAGE_KINDS)?.into_any().unbind()),
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyRecoveryBudget>()?;
    ns.add("_OVERFLOW_KIND", OVERFLOW_KIND)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_now, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_is_count, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_optional_count, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_optional_seconds, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        pyo3::wrap_pyfunction!(mint_recovery_budget, &ns)?,
    )?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(recoverable_after, &ns)?)?;
    crate::bind::contracts_core::support::chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
