// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::runtime::subagent_budget::{PermitState, is_unlimited};

use crate::compat::register_submodule;
use crate::coroutine::{NativeCoroutine, Settled, await_py, shared};

/// The shared tree-wide bound on concurrently executing delegated runs.
///
/// The cap is captured when the budget is minted: a tree already in flight
/// does not resize to a mid-flight edit, and only trees minted afterwards pick
/// the new value up. Under the unlimited sentinel there is no semaphore at
/// all, so every transition is bookkeeping and the bound never blocks.
#[pyclass(
    frozen,
    subclass,
    name = "SubagentTreeBudget",
    module = "protocore.runtime.subagent_budget"
)]
pub(crate) struct PySubagentTreeBudget {
    semaphore: Option<Py<PyAny>>,
}

impl PySubagentTreeBudget {
    fn slot(&self) -> Option<&Py<PyAny>> {
        self.semaphore.as_ref()
    }
}

#[pymethods]
impl PySubagentTreeBudget {
    #[new]
    fn new(py: Python<'_>, cap: i64) -> PyResult<Self> {
        let semaphore = if is_unlimited(cap) {
            None
        } else {
            Some(
                py.import("asyncio")?
                    .getattr("Semaphore")?
                    .call1((cap,))?
                    .unbind(),
            )
        };
        Ok(Self { semaphore })
    }

    /// True when this budget imposes no tree-wide bound.
    #[getter]
    fn unlimited(&self) -> bool {
        self.semaphore.is_none()
    }

    /// The slot counter itself, or nothing under the unlimited sentinel.
    ///
    /// A caller that wants to know whether the tree is currently at its cap
    /// asks the counter, so it is readable rather than sealed inside.
    #[getter]
    fn _semaphore(&self, py: Python<'_>) -> Py<PyAny> {
        match self.semaphore.as_ref() {
            Some(semaphore) => semaphore.clone_ref(py),
            None => py.None(),
        }
    }

    /// Take one tree slot, waiting while the tree is at its cap.
    ///
    /// Under the unlimited sentinel there is no counter to wait on and this
    /// returns at once.
    #[pyo3(name = "_acquire_slot")]
    fn acquire_slot(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let Some(semaphore) = slf.get().slot().map(|s| s.clone_ref(py)) else {
            return Ok(Settled::value(py, py.None())?.into_any());
        };
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let awaitable = Python::attach(|py| {
                semaphore
                    .bind(py)
                    .call_method0("acquire")
                    .map(Bound::unbind)
            })?;
            await_py(&driven_shared, awaitable).await?;
            Python::attach(|py| Ok(py.None()))
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Give one tree slot back, so a waiting descendant can take it.
    #[pyo3(name = "_release_slot")]
    fn release_slot(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(semaphore) = self.slot() {
            semaphore.bind(py).call_method0("release")?;
        }
        Ok(())
    }

    /// Take one tree slot and hand back the owning child's permit.
    ///
    /// Blocks until a slot frees while the tree is at the cap; under the
    /// unlimited sentinel it returns at once with a permit owning no slot.
    fn acquire(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let budget: Py<Self> = slf.clone().unbind();
        let semaphore = slf.get().slot().map(|s| s.clone_ref(py));
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            if let Some(semaphore) = semaphore {
                let awaitable = Python::attach(|py| {
                    semaphore
                        .bind(py)
                        .call_method0("acquire")
                        .map(Bound::unbind)
                })?;
                await_py(&driven_shared, awaitable).await?;
            }
            Python::attach(|py| {
                Ok(Py::new(
                    py,
                    PySubagentTreePermit {
                        budget,
                        state: Mutex::new(PermitState::new(true)),
                    },
                )?
                .into_any())
            })
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }
}

/// One tree-budget permit, owned by a single executing child run.
///
/// Every call comes from that one child's coroutine, in order, so a permit is
/// never shared between concurrent callers and needs no lock of its own beyond
/// keeping the flag readable from the driver.
#[pyclass(
    frozen,
    subclass,
    name = "SubagentTreePermit",
    module = "protocore.runtime.subagent_budget"
)]
pub(crate) struct PySubagentTreePermit {
    budget: Py<PySubagentTreeBudget>,
    state: Mutex<PermitState>,
}

impl PySubagentTreePermit {
    /// Give the slot back if this permit holds one, and say whether it did.
    fn hand_back(&self, py: Python<'_>) -> PyResult<()> {
        let moved = self.state.lock().expect("permit").release();
        if !moved {
            return Ok(());
        }
        if let Some(semaphore) = self.budget.bind(py).get().slot() {
            semaphore.bind(py).call_method0("release")?;
        }
        Ok(())
    }

    /// A coroutine that has already finished, for a transition that did not
    /// have to wait for anything.
    fn done(py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(Settled::value(py, py.None())?.into_any())
    }
}

#[pymethods]
impl PySubagentTreePermit {
    #[new]
    #[pyo3(signature = (budget, *, held))]
    fn new(budget: Py<PySubagentTreeBudget>, held: bool) -> Self {
        Self {
            budget,
            state: Mutex::new(PermitState::new(held)),
        }
    }

    /// Release the permit before awaiting this run's own children.
    ///
    /// A no-op when the permit is already released. This is the half of the
    /// scheme that makes it deadlock-free: a run blocked in its nested join
    /// must not pin a tree slot, or a full tree at the cap could never let its
    /// descendants acquire one.
    fn release_while_waiting(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.hand_back(py)?;
        Self::done(py)
    }

    /// Take the permit back once this run's children have joined.
    ///
    /// A no-op when the permit is already held. Waits for a free slot the way
    /// the first acquire did, so a resuming parent is under the same cap as a
    /// freshly dispatched child.
    fn reacquire(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let taken = slf.get().state.lock().expect("permit").acquire();
        if !taken {
            return Self::done(py);
        }
        let Some(semaphore) = slf
            .get()
            .budget
            .bind(py)
            .get()
            .slot()
            .map(|s| s.clone_ref(py))
        else {
            return Self::done(py);
        };
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let awaitable = Python::attach(|py| {
                semaphore
                    .bind(py)
                    .call_method0("acquire")
                    .map(Bound::unbind)
            })?;
            await_py(&driven_shared, awaitable).await?;
            Python::attach(|py| Ok(py.None()))
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Give the slot back when this permit holds one, and not twice.
    ///
    /// Both the release before a join and the final release go through here,
    /// which is what makes each of them idempotent: one permit returns at most
    /// one slot to the budget however many times it is asked to.
    #[pyo3(name = "_release_if_held")]
    fn release_if_held(&self, py: Python<'_>) -> PyResult<()> {
        self.hand_back(py)
    }

    /// Final release once the owning child run has completed.
    ///
    /// A no-op when the permit is already released — the child may have been
    /// cancelled inside its own join, before it reacquired. One permit returns
    /// at most one slot.
    fn release(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.hand_back(py)?;
        Self::done(py)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "subagent_budget",
        "protocore._native.runtime.subagent_budget",
    )?;
    m.add_class::<PySubagentTreeBudget>()?;
    m.add_class::<PySubagentTreePermit>()?;
    m.add(
        "_UNLIMITED_TREE_CAP",
        protocore::runtime::subagent_budget::UNLIMITED_TREE_CAP,
    )?;
    Ok(())
}
