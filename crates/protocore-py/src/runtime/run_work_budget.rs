// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

use protocore::runtime::run_work_budget::{
    ChildRunGrant, RUN_TREE_TOKEN_BUDGET_EXHAUSTED, RUN_WORK_LEDGER_HELPER_KEY, RunWorkLedger,
    SUBAGENT_RUN_BUDGET_EXHAUSTED,
};

use crate::compat::register_submodule;

fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let message = format!("cannot assign to field '{name}'");
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1((message.clone(),))?))
    };
    built().unwrap_or_else(|_| PyAttributeError::new_err(message))
}

/// The answer to "may this call start `requested` child runs?".
#[pyclass(
    frozen,
    subclass,
    name = "ChildRunGrant",
    module = "protocore.runtime.run_work_budget"
)]
#[derive(Clone)]
pub(crate) struct PyChildRunGrant {
    inner: ChildRunGrant,
}

#[pymethods]
impl PyChildRunGrant {
    #[new]
    #[pyo3(signature = (requested, granted, reason))]
    fn new(requested: i64, granted: i64, reason: String) -> Self {
        Self {
            inner: ChildRunGrant {
                requested,
                granted,
                reason,
            },
        }
    }

    #[getter]
    fn requested(&self) -> i64 {
        self.inner.requested
    }

    #[getter]
    fn granted(&self) -> i64 {
        self.inner.granted
    }

    #[getter]
    fn reason(&self) -> String {
        self.inner.reason.clone()
    }

    /// How many of the requested runs the ledger would not pay for.
    #[getter]
    fn refused(&self) -> i64 {
        self.inner.refused()
    }

    #[getter]
    fn fully_granted(&self) -> bool {
        self.inner.fully_granted()
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.inner.requested.hash(&mut hasher);
        self.inner.granted.hash(&mut hasher);
        self.inner.reason.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "ChildRunGrant(requested={}, granted={}, reason={:?})",
            self.inner.requested, self.inner.granted, self.inner.reason
        )
    }
}

/// The monotonic record of the total work done under one root run.
#[pyclass(
    frozen,
    subclass,
    name = "RunWorkLedger",
    module = "protocore.runtime.run_work_budget"
)]
pub(crate) struct PyRunWorkLedger {
    inner: Mutex<RunWorkLedger>,
}

impl PyRunWorkLedger {
    fn held(&self) -> std::sync::MutexGuard<'_, RunWorkLedger> {
        self.inner.lock().expect("run work ledger")
    }
}

#[pymethods]
impl PyRunWorkLedger {
    #[new]
    #[pyo3(signature = (*, max_child_runs, max_tokens))]
    fn new(max_child_runs: i64, max_tokens: i64) -> Self {
        Self {
            inner: Mutex::new(RunWorkLedger::new(max_child_runs, max_tokens)),
        }
    }

    #[getter]
    fn max_child_runs(&self) -> i64 {
        self.held().max_child_runs()
    }

    #[getter]
    fn max_tokens(&self) -> i64 {
        self.held().max_tokens()
    }

    #[getter]
    fn child_runs_started(&self) -> i64 {
        self.held().child_runs_started()
    }

    #[getter]
    fn tokens_charged(&self) -> i64 {
        self.held().tokens_charged()
    }

    /// True when neither budget can ever refuse a delegation.
    #[getter]
    fn unlimited(&self) -> bool {
        self.held().unlimited()
    }

    /// Add one call's input and output to the tree total.
    #[pyo3(signature = (*, input_tokens, output_tokens))]
    fn charge_tokens(&self, input_tokens: i64, output_tokens: i64) {
        self.held().charge_tokens(input_tokens, output_tokens);
    }

    /// Reserve up to `requested` child-run slots, charging what is granted.
    fn reserve_child_runs(&self, py: Python<'_>, requested: i64) -> PyResult<Py<PyChildRunGrant>> {
        let grant = self.held().reserve_child_runs(requested);
        Py::new(py, PyChildRunGrant { inner: grant })
    }

    /// Which budget, if any, is already spent — without reserving anything.
    fn delegation_refusal_reason(&self) -> String {
        self.held().delegation_refusal_reason()
    }

    /// One line of spent-against-cap, for a log and a model-facing refusal.
    fn spent_summary(&self) -> String {
        self.held().spent_summary()
    }

    fn __repr__(&self) -> String {
        format!("RunWorkLedger({})", self.held().spent_summary())
    }
}

/// Build a ledger from a constants snapshot, unlimited when it has none.
#[pyfunction]
#[pyo3(name = "_mint")]
fn mint(py: Python<'_>, rc: &Bound<'_, PyAny>) -> PyResult<Py<PyRunWorkLedger>> {
    let read = |name: &str| -> i64 {
        rc.getattr(name)
            .ok()
            .and_then(|value| value.extract::<i64>().ok())
            .unwrap_or(0)
    };
    Py::new(
        py,
        PyRunWorkLedger {
            inner: Mutex::new(RunWorkLedger::new(
                read("max_subagent_runs_per_tree"),
                read("max_total_tokens_per_tree"),
            )),
        },
    )
}

/// The tree's ledger from `helpers`, minting it there when it is absent.
///
/// A bag that is not a mutable mapping — a focused fixture, degenerate wiring
/// — gets a fresh ledger that bounds only the caller. That is strictly better
/// than no bound and cannot be mistaken for a tree-wide one, because nothing
/// else can reach it.
#[pyfunction]
#[pyo3(name = "resolve_run_work_ledger")]
fn resolve_run_work_ledger_py(
    py: Python<'_>,
    helpers: Bound<'_, PyAny>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyRunWorkLedger>> {
    let Ok(bag) = helpers.cast::<PyDict>() else {
        return mint(py, &rc);
    };
    if let Some(existing) = bag.get_item(RUN_WORK_LEDGER_HELPER_KEY)?
        && let Ok(ledger) = existing.cast::<PyRunWorkLedger>()
    {
        return Ok(ledger.clone().unbind());
    }
    let ledger = mint(py, &rc)?;
    bag.set_item(RUN_WORK_LEDGER_HELPER_KEY, &ledger)?;
    Ok(ledger)
}

/// Read the ledger out of a helper bag WITHOUT minting one.
///
/// For a reader that must not create budget state as a side effect of looking
/// — diagnostics, and any caller for which "no ledger" is a meaningful answer.
#[pyfunction]
#[pyo3(name = "run_work_ledger_from")]
fn run_work_ledger_from_py(py: Python<'_>, helpers: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let Ok(bag) = helpers.cast::<PyDict>() else {
        return Ok(py.None());
    };
    if let Some(existing) = bag.get_item(RUN_WORK_LEDGER_HELPER_KEY)?
        && let Ok(ledger) = existing.cast::<PyRunWorkLedger>()
    {
        return Ok(ledger.clone().unbind().into_any());
    }
    Ok(py.None())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "run_work_budget",
        "protocore._native.runtime.run_work_budget",
    )?;
    m.add("RUN_WORK_LEDGER_HELPER_KEY", RUN_WORK_LEDGER_HELPER_KEY)?;
    m.add(
        "SUBAGENT_RUN_BUDGET_EXHAUSTED",
        SUBAGENT_RUN_BUDGET_EXHAUSTED,
    )?;
    m.add(
        "RUN_TREE_TOKEN_BUDGET_EXHAUSTED",
        RUN_TREE_TOKEN_BUDGET_EXHAUSTED,
    )?;
    m.add_class::<PyChildRunGrant>()?;
    m.add_class::<PyRunWorkLedger>()?;
    m.add("_UNLIMITED", protocore::runtime::run_work_budget::UNLIMITED)?;
    m.add_function(wrap_pyfunction!(mint, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_run_work_ledger_py, &m)?)?;
    m.add_function(wrap_pyfunction!(run_work_ledger_from_py, &m)?)?;
    Ok(())
}
