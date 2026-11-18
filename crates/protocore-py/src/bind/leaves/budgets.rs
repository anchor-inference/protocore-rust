// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.run_work_budget` and `protocore.runtime.subagent_budget`.
//!
//! Both budgets are the crate's objects behind shared handles, so a native
//! turn and the host see one ledger and one semaphore. The ledger sits under
//! a native lock taken for one method at a time; the semaphore's waits are
//! the crate's queue, and `acquire()` is a native coroutine that suspends on
//! a loop future the crate's wake completes (`coro.rs`).
//!
//! `ChildRunGrant` is the reference's frozen, slotted dataclass as a native
//! class (fields as given, equality, hashing, `repr`, `FrozenInstanceError`);
//! what `dataclasses` reads off a dataclass is the types area's emulation.

use std::sync::Arc;

use protocore::runtime::run_work_budget::{
    self as work, ChildRunGrant, RUN_TREE_TOKEN_BUDGET_EXHAUSTED, RunWorkLedger,
    SUBAGENT_RUN_BUDGET_EXHAUSTED, SUBAGENT_RUN_BUDGET_SHORT, SharedRunWorkLedger,
};
use protocore::runtime::subagent_budget::{
    Attempt, SharedSubagentTreePermit, SubagentTreeBudget, UNLIMITED_TREE_CAP,
};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PySet, PyString, PyTuple, PyType};

use super::add_function;
use super::chain_parser::slotted_frozen_error;
use super::coro::{Body, FutureWaker, Input, NativeCoroutine, Ready, Step, loop_future};

const WORK: &str = "protocore.runtime.run_work_budget";
const TREE: &str = "protocore.runtime.subagent_budget";

/// `int(value)` as an `i64`.
fn as_int(value: &Bound<'_, PyAny>) -> PyResult<i64> {
    let py = value.py();
    py.get_type::<PyInt>().call1((value,))?.extract()
}

// ---- ChildRunGrant ---------------------------------------------------------

/// The dataclass fields of `ChildRunGrant`, in order.
const GRANT_FIELDS: &[&str] = &["requested", "granted", "reason", "remaining"];

/// The answer to "may this call start `requested` child runs?".
#[pyclass(
    frozen,
    name = "ChildRunGrant",
    module = "protocore.runtime.run_work_budget"
)]
pub(crate) struct PyChildRunGrant {
    requested: Py<PyAny>,
    granted: Py<PyAny>,
    reason: Py<PyAny>,
    remaining: Py<PyAny>,
}

crate::gc::gc_class!(PyChildRunGrant {
    traverse: [requested, granted, reason, remaining]
});

impl PyChildRunGrant {
    pub(crate) fn from_core(py: Python<'_>, grant: ChildRunGrant) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                requested: grant.requested.into_pyobject(py)?.into_any().unbind(),
                granted: grant.granted.into_pyobject(py)?.into_any().unbind(),
                reason: PyString::new(py, &grant.reason).into_any().unbind(),
                remaining: grant.remaining.into_pyobject(py)?.into_any().unbind(),
            },
        )
    }

    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                self.requested.bind(py),
                self.granted.bind(py),
                self.reason.bind(py),
                self.remaining.bind(py),
            ],
        )
    }
}

#[pymethods]
impl PyChildRunGrant {
    #[new]
    #[pyo3(signature = (requested, granted, reason, remaining=None))]
    fn new(
        py: Python<'_>,
        requested: Py<PyAny>,
        granted: Py<PyAny>,
        reason: Py<PyAny>,
        remaining: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            requested,
            granted,
            reason,
            remaining: match remaining {
                Some(value) => value,
                None => 0i64.into_pyobject(py)?.into_any().unbind(),
            },
        })
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, GRANT_FIELDS)?.unbind())
    }

    #[getter]
    fn requested(&self, py: Python<'_>) -> Py<PyAny> {
        self.requested.clone_ref(py)
    }

    #[getter]
    fn granted(&self, py: Python<'_>) -> Py<PyAny> {
        self.granted.clone_ref(py)
    }

    #[getter]
    fn reason(&self, py: Python<'_>) -> Py<PyAny> {
        self.reason.clone_ref(py)
    }

    #[getter]
    fn remaining(&self, py: Python<'_>) -> Py<PyAny> {
        self.remaining.clone_ref(py)
    }

    /// How many of the requested runs the ledger would not pay for.
    #[getter]
    fn refused<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.requested.bind(py).sub(self.granted.bind(py))
    }

    #[getter]
    fn fully_granted(&self, py: Python<'_>) -> PyResult<bool> {
        self.granted.bind(py).eq(self.requested.bind(py))
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "ChildRunGrant",
            name,
            GRANT_FIELDS,
            false,
        ))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "ChildRunGrant",
            name,
            GRANT_FIELDS,
            true,
        ))
    }

    /// Rebuilt from its fields, as `pickle` and `copy` rebuild the slotted
    /// dataclass.
    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        Ok((slf.get_type().into_any(), slf.get().fields(slf.py())?))
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !matches!(op, CompareOp::Eq | CompareOp::Ne) || !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let Ok(other) = other.cast::<Self>() else {
            return Ok(py.NotImplemented());
        };
        let equal = slf.get().fields(py)?.eq(other.get().fields(py)?)?;
        let answer = if matches!(op, CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "ChildRunGrant(requested={}, granted={}, reason={}, remaining={})",
            self.requested.bind(py).repr()?,
            self.granted.bind(py).repr()?,
            self.reason.bind(py).repr()?,
            self.remaining.bind(py).repr()?
        ))
    }
}

// ---- RunWorkLedger ---------------------------------------------------------

/// Monotonic record of the total work done under one root run.
#[pyclass(
    frozen,
    name = "RunWorkLedger",
    module = "protocore.runtime.run_work_budget"
)]
pub(crate) struct PyRunWorkLedger {
    /// The crate's shared ledger: the one the run state's handle holds, so
    /// a charge the native turn makes is what this object reads.
    ledger: Arc<SharedRunWorkLedger>,
}

impl PyRunWorkLedger {
    fn of(ledger: RunWorkLedger) -> Self {
        Self {
            ledger: Arc::new(SharedRunWorkLedger::new(ledger)),
        }
    }

    /// The object over a ledger the crate holds.
    pub(crate) fn from_shared(ledger: Arc<SharedRunWorkLedger>) -> Self {
        Self { ledger }
    }

    /// The crate's ledger behind the object.
    pub(crate) fn shared(&self) -> Arc<SharedRunWorkLedger> {
        Arc::clone(&self.ledger)
    }

    fn read<R>(&self, f: impl FnOnce(&RunWorkLedger) -> R) -> R {
        self.ledger.with(|ledger| f(ledger))
    }
}

/// `_as_count`: a persisted counter as a non-negative `int`, or `0`.
fn count_of(value: Option<&Bound<'_, PyAny>>) -> PyResult<i64> {
    let Some(value) = value else {
        return Ok(0);
    };
    if value.is_instance_of::<PyBool>() || !value.is_instance_of::<PyInt>() {
        return Ok(0);
    }
    Ok(match as_int(value) {
        Ok(count) => count.max(0),
        // Past what the crate counts in: a count all the same.
        Err(_) => {
            if value.gt(0)? {
                i64::MAX
            } else {
                0
            }
        }
    })
}

#[pymethods]
impl PyRunWorkLedger {
    #[new]
    #[pyo3(signature = (*, max_child_runs, max_tokens))]
    fn new(max_child_runs: &Bound<'_, PyAny>, max_tokens: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::of(RunWorkLedger::new(
            as_int(max_child_runs)?,
            as_int(max_tokens)?,
        )))
    }

    #[getter]
    fn max_child_runs(&self) -> i64 {
        self.read(RunWorkLedger::max_child_runs)
    }

    #[getter]
    fn max_tokens(&self) -> i64 {
        self.read(RunWorkLedger::max_tokens)
    }

    #[getter]
    fn child_runs_started(&self) -> i64 {
        self.read(RunWorkLedger::child_runs_started)
    }

    #[getter]
    fn tokens_charged(&self) -> i64 {
        self.read(RunWorkLedger::tokens_charged)
    }

    #[getter]
    fn remaining_child_runs(&self) -> i64 {
        self.read(RunWorkLedger::remaining_child_runs)
    }

    fn has_charged(&self, call_id: &Bound<'_, PyAny>) -> PyResult<bool> {
        // `call_id in set` hashes it first.
        crate::types::interpreter::hash_as_set_element(call_id)?;
        let Ok(text) = call_id.cast::<PyString>() else {
            return Ok(false);
        };
        let id = text.to_cow()?.into_owned();
        Ok(self.read(|ledger| ledger.has_charged(&id)))
    }

    #[getter]
    fn unlimited(&self) -> bool {
        self.read(RunWorkLedger::unlimited)
    }

    #[pyo3(signature = (*, input_tokens, output_tokens))]
    fn charge_tokens(
        &self,
        input_tokens: &Bound<'_, PyAny>,
        output_tokens: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (input, output) = (as_int(input_tokens)?, as_int(output_tokens)?);
        self.ledger
            .with(|ledger| ledger.charge_tokens(input, output));
        Ok(())
    }

    #[pyo3(signature = (requested, *, call_id=None))]
    fn reserve_child_runs(
        &self,
        py: Python<'_>,
        requested: &Bound<'_, PyAny>,
        call_id: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyChildRunGrant>> {
        let wanted = as_int(requested)?;
        let id = match call_id {
            None => None,
            Some(id) if id.is_none() => None,
            Some(id) => match id.cast::<PyString>() {
                Ok(text) => Some(text.to_cow()?.into_owned()),
                Err(_) => {
                    return Err(PyTypeError::new_err(format!(
                        "call_id is a str, not {}",
                        id.get_type().name()?
                    )));
                }
            },
        };
        let grant = self
            .ledger
            .with(|ledger| ledger.reserve_child_runs(wanted, id.as_deref()));
        PyChildRunGrant::from_core(py, grant)
    }

    #[pyo3(signature = (requested=None))]
    fn delegation_refusal_reason(
        &self,
        requested: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<&'static str> {
        let wanted = match requested {
            Some(value) => as_int(value)?,
            None => 1,
        };
        Ok(self.read(|ledger| ledger.delegation_refusal_reason(wanted)))
    }

    fn to_snapshot<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let (caps, totals, ids) = self.read(|ledger| {
            (
                (ledger.max_child_runs(), ledger.max_tokens()),
                (ledger.child_runs_started(), ledger.tokens_charged()),
                ledger
                    .charged_call_ids()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
        });
        let out = PyDict::new(py);
        out.set_item("max_child_runs", caps.0)?;
        out.set_item("max_tokens", caps.1)?;
        out.set_item("child_runs_started", totals.0)?;
        out.set_item("tokens_charged", totals.1)?;
        out.set_item("charged_call_ids", PyList::new(py, ids)?)?;
        Ok(out)
    }

    #[classmethod]
    fn from_snapshot(_cls: &Bound<'_, PyType>, data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let get = |key: &str| -> PyResult<Bound<'_, PyAny>> { data.call_method1("get", (key,)) };
        let charged = get("charged_call_ids")?;
        let ids = match charged.cast::<PyList>() {
            Ok(items) => {
                let mut ids = Vec::new();
                for item in items.iter() {
                    if let Ok(text) = item.cast::<PyString>() {
                        ids.push(text.to_cow()?.into_owned());
                    }
                }
                Some(ids)
            }
            Err(_) => None,
        };
        Ok(Self::of(RunWorkLedger::restore(
            count_of(Some(&get("max_child_runs")?))?,
            count_of(Some(&get("max_tokens")?))?,
            count_of(Some(&get("child_runs_started")?))?,
            count_of(Some(&get("tokens_charged")?))?,
            ids,
        )))
    }

    fn spent_summary(&self) -> String {
        self.read(RunWorkLedger::spent_summary)
    }

    /// The charged call ids, as the reference's private set.
    #[getter]
    fn _charged_call_ids<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PySet>> {
        let ids: Vec<String> =
            self.read(|ledger| ledger.charged_call_ids().map(str::to_owned).collect());
        PySet::new(py, ids)
    }
}

#[pyfunction]
fn _as_count(value: &Bound<'_, PyAny>) -> PyResult<i64> {
    count_of(Some(value))
}

#[pyfunction]
fn mint_run_work_ledger(rc: &Bound<'_, PyAny>) -> PyResult<PyRunWorkLedger> {
    let cap = |name: &str| -> PyResult<Option<i64>> {
        match rc.getattr(name) {
            Ok(value) => Ok(Some(as_int(&value)?)),
            Err(error) if error.is_instance_of::<pyo3::exceptions::PyAttributeError>(rc.py()) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    };
    let runs = cap("max_subagent_runs_per_tree")?;
    let tokens = cap("max_total_tokens_per_tree")?;
    Ok(PyRunWorkLedger::of(work::mint_run_work_ledger(
        runs, tokens,
    )))
}

// ---- SubagentTreeBudget ----------------------------------------------------

/// Shared tree-wide semaphore bounding the sum of concurrently executing
/// parallel-dispatched subagent runs.
#[pyclass(
    frozen,
    name = "SubagentTreeBudget",
    module = "protocore.runtime.subagent_budget"
)]
pub(crate) struct PySubagentTreeBudget {
    budget: Arc<SubagentTreeBudget>,
    cap: Py<PyAny>,
}

crate::gc::gc_class!(PySubagentTreeBudget { traverse: [cap] });

/// The reference's `_semaphore`, read-only: `locked()` and `_value`.
#[pyclass(
    frozen,
    name = "Semaphore",
    module = "protocore.runtime.subagent_budget"
)]
pub(crate) struct PyBudgetSemaphore {
    budget: Arc<SubagentTreeBudget>,
}

#[pymethods]
impl PyBudgetSemaphore {
    fn locked(&self) -> bool {
        self.budget.semaphore_locked().unwrap_or(false)
    }

    #[getter]
    fn _value(&self) -> i64 {
        self.budget.semaphore_value().unwrap_or(0)
    }
}

impl PySubagentTreeBudget {
    /// The crate's budget behind the object.
    pub(crate) fn shared(&self) -> Arc<SubagentTreeBudget> {
        Arc::clone(&self.budget)
    }

    /// The object over a budget the crate holds (a resume rebuilt it):
    /// `capacity` is the crate's.
    pub(crate) fn from_shared(py: Python<'_>, budget: Arc<SubagentTreeBudget>) -> PyResult<Self> {
        let cap = budget.capacity().into_pyobject(py)?.into_any().unbind();
        Ok(Self { budget, cap })
    }
}

#[pymethods]
impl PySubagentTreeBudget {
    #[new]
    #[pyo3(signature = (cap, *, in_use=None))]
    fn new(cap: &Bound<'_, PyAny>, in_use: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let held = match in_use {
            Some(value) => value.extract::<i64>()?,
            None => 0,
        };
        Ok(Self {
            budget: SubagentTreeBudget::shared(cap.extract::<i64>()?, held),
            cap: cap.clone().unbind(),
        })
    }

    #[getter]
    fn unlimited(&self) -> bool {
        self.budget.unlimited()
    }

    #[getter]
    fn capacity(&self, py: Python<'_>) -> Py<PyAny> {
        self.cap.clone_ref(py)
    }

    #[getter]
    fn in_use(&self) -> i64 {
        self.budget.in_use()
    }

    #[getter(_in_use)]
    fn get_in_use(&self) -> i64 {
        self.budget.in_use()
    }

    #[setter(_in_use)]
    fn set_in_use(&self, value: i64) {
        self.budget.set_in_use(value);
    }

    #[getter]
    fn _cap(&self, py: Python<'_>) -> Py<PyAny> {
        self.cap.clone_ref(py)
    }

    #[getter]
    fn _semaphore(&self, py: Python<'_>) -> PyResult<Option<Py<PyBudgetSemaphore>>> {
        if self.budget.unlimited() {
            return Ok(None);
        }
        Ok(Some(Py::new(
            py,
            PyBudgetSemaphore {
                budget: Arc::clone(&self.budget),
            },
        )?))
    }

    /// Acquire one tree slot and return the owning child's permit handle.
    fn acquire(slf: &Bound<'_, Self>) -> PyResult<Py<NativeCoroutine>> {
        NativeCoroutine::new(
            slf.py(),
            "SubagentTreeBudget.acquire",
            Acquire::new(&slf.get().budget, Then::NewPermit(slf.clone().unbind())),
        )
    }

    fn _acquire_slot(slf: &Bound<'_, Self>) -> PyResult<Py<NativeCoroutine>> {
        NativeCoroutine::new(
            slf.py(),
            "SubagentTreeBudget._acquire_slot",
            Acquire::new(&slf.get().budget, Then::Nothing),
        )
    }

    fn _release_slot(&self) {
        self.budget.release_slot();
    }
}

/// What an acquire does once it has its slot.
enum Then {
    NewPermit(Py<PySubagentTreeBudget>),
    MarkHeld(Py<PySubagentTreePermit>),
    Nothing,
}

/// The body of an acquire: take a slot now, or queue and suspend on a loop
/// future until a release hands one over.
struct Acquire {
    budget: Arc<SubagentTreeBudget>,
    wait: Option<u64>,
    started: bool,
    then: Option<Then>,
}

impl Acquire {
    fn new(budget: &Arc<SubagentTreeBudget>, then: Then) -> Self {
        Self {
            budget: Arc::clone(budget),
            wait: None,
            started: false,
            then: Some(then),
        }
    }

    fn finish(&mut self, py: Python<'_>) -> PyResult<Step> {
        self.wait = None;
        Ok(Step::Return(match self.then.take() {
            Some(Then::NewPermit(budget)) => {
                let shared =
                    SharedSubagentTreePermit::shared(Arc::clone(&budget.get().budget), true);
                Py::new(
                    py,
                    PySubagentTreePermit {
                        budget,
                        permit: shared,
                    },
                )?
                .into_any()
            }
            Some(Then::MarkHeld(permit)) => {
                permit.get().permit.mark_held();
                py.None()
            }
            Some(Then::Nothing) | None => py.None(),
        }))
    }

    fn suspend(&mut self, py: Python<'_>, id: u64) -> PyResult<Step> {
        let (future, event_loop) = loop_future(py)?;
        let waker = FutureWaker::waker(py, &future, event_loop)?;
        if self.budget.poll_wait(id, Some(&waker)) {
            return self.finish(py);
        }
        Ok(Step::Yield(future))
    }
}

impl Body for Acquire {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        if let Input::Throw(error) = input {
            if let Some(id) = self.wait.take() {
                self.budget.cancel_wait(id);
            }
            return Err(error);
        }
        if !self.started {
            self.started = true;
            if let Some(Then::MarkHeld(permit)) = &self.then
                && permit.get().permit.held()
            {
                return Ok(Step::Return(py.None()));
            }
            return match self.budget.try_acquire(None) {
                Attempt::Acquired => self.finish(py),
                Attempt::Queued(id) => {
                    self.wait = Some(id);
                    self.suspend(py, id)
                }
            };
        }
        match self.wait {
            Some(id) if self.budget.poll_wait(id, None) => self.finish(py),
            Some(id) => self.suspend(py, id),
            None => self.finish(py),
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        let _ = py;
        if let Some(id) = self.wait.take() {
            self.budget.cancel_wait(id);
        }
        Ok(())
    }
}

impl Drop for Acquire {
    fn drop(&mut self) {
        if let Some(id) = self.wait.take() {
            self.budget.cancel_wait(id);
        }
    }
}

// ---- SubagentTreePermit ----------------------------------------------------

/// One tree-budget permit, owned by a single executing child run. Whether
/// it holds its slot is the crate's [`SharedSubagentTreePermit`]: a run
/// state that carries this object hands the native turn the same one
/// ([`PySubagentTreePermit::native`]).
#[pyclass(
    name = "SubagentTreePermit",
    module = "protocore.runtime.subagent_budget",
    frozen
)]
pub(crate) struct PySubagentTreePermit {
    budget: Py<PySubagentTreeBudget>,
    permit: Arc<SharedSubagentTreePermit>,
}

crate::gc::gc_class!(PySubagentTreePermit { traverse: [budget] });

/// The host's object over a permit the crate holds (one it minted for a
/// child it dispatches): a fresh `SubagentTreePermit` over the same shared
/// permit. Its `_budget` is the object the run state holds over the same
/// budget (`permit._budget is run_state.subagent_tree_budget`, as
/// `budget.acquire()` makes it), a fresh one only when no run state holds it.
pub(crate) fn permit_object<'py>(
    py: Python<'py>,
    permit: &Arc<SharedSubagentTreePermit>,
) -> PyResult<Bound<'py, PyAny>> {
    let held = crate::bind::contracts_core::run_state::held_tree_budget(py, permit.budget())
        .and_then(|held| held.cast_into::<PySubagentTreeBudget>().ok());
    let budget = match held {
        Some(held) => held.unbind(),
        None => Py::new(
            py,
            PySubagentTreeBudget::from_shared(py, Arc::clone(permit.budget()))?,
        )?,
    };
    Ok(Py::new(
        py,
        PySubagentTreePermit {
            budget,
            permit: Arc::clone(permit),
        },
    )?
    .into_bound(py)
    .into_any())
}

impl PySubagentTreePermit {
    /// The crate's permit behind this object.
    pub(crate) fn native(&self) -> Arc<SharedSubagentTreePermit> {
        Arc::clone(&self.permit)
    }
}

#[pymethods]
impl PySubagentTreePermit {
    #[new]
    #[pyo3(signature = (budget, *, held))]
    fn new(budget: &Bound<'_, PyAny>, held: &Bound<'_, PyAny>) -> PyResult<Self> {
        let Ok(budget) = budget.cast::<PySubagentTreeBudget>() else {
            return Err(PyTypeError::new_err(format!(
                "a permit is of a SubagentTreeBudget, not {}",
                budget.get_type().name()?
            )));
        };
        let permit =
            SharedSubagentTreePermit::shared(Arc::clone(&budget.get().budget), held.is_truthy()?);
        Ok(Self {
            budget: budget.clone().unbind(),
            permit,
        })
    }

    /// Release the permit before awaiting this run's own children.
    fn release_while_waiting(slf: &Bound<'_, Self>) -> PyResult<Py<NativeCoroutine>> {
        let permit = slf.get().native();
        NativeCoroutine::new(
            slf.py(),
            "SubagentTreePermit.release_while_waiting",
            Ready::new(move |py| {
                permit.release_while_waiting();
                Ok(py.None())
            }),
        )
    }

    /// Reacquire the permit after this run's children have joined.
    fn reacquire(slf: &Bound<'_, Self>) -> PyResult<Py<NativeCoroutine>> {
        let budget = Arc::clone(slf.get().permit.budget());
        NativeCoroutine::new(
            slf.py(),
            "SubagentTreePermit.reacquire",
            Acquire::new(&budget, Then::MarkHeld(slf.clone().unbind())),
        )
    }

    /// Final release once the owning child run has completed.
    fn release(slf: &Bound<'_, Self>) -> PyResult<Py<NativeCoroutine>> {
        let permit = slf.get().native();
        NativeCoroutine::new(
            slf.py(),
            "SubagentTreePermit.release",
            Ready::new(move |py| {
                permit.release();
                Ok(py.None())
            }),
        )
    }

    fn _release_if_held(&self) {
        self.permit.release();
    }

    #[getter]
    fn _held(&self) -> bool {
        self.permit.held()
    }

    #[getter]
    fn _budget(&self, py: Python<'_>) -> Py<PySubagentTreeBudget> {
        self.budget.clone_ref(py)
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let work_ns = crate::surface::namespace::module(m, WORK)?;
    work_ns.add("_UNLIMITED", work::UNLIMITED)?;
    work_ns.add(
        "SUBAGENT_RUN_BUDGET_EXHAUSTED",
        SUBAGENT_RUN_BUDGET_EXHAUSTED,
    )?;
    work_ns.add("SUBAGENT_RUN_BUDGET_SHORT", SUBAGENT_RUN_BUDGET_SHORT)?;
    work_ns.add(
        "RUN_TREE_TOKEN_BUDGET_EXHAUSTED",
        RUN_TREE_TOKEN_BUDGET_EXHAUSTED,
    )?;
    work_ns.add_class::<PyChildRunGrant>()?;
    work_ns.add_class::<PyRunWorkLedger>()?;
    add_function(&work_ns, WORK, wrap_pyfunction!(_as_count, &work_ns)?)?;
    add_function(
        &work_ns,
        WORK,
        wrap_pyfunction!(mint_run_work_ledger, &work_ns)?,
    )?;

    let tree_ns = crate::surface::namespace::module(m, TREE)?;
    tree_ns.add("_UNLIMITED_TREE_CAP", UNLIMITED_TREE_CAP)?;
    tree_ns.add_class::<PySubagentTreeBudget>()?;
    tree_ns.add_class::<PySubagentTreePermit>()?;
    Ok(())
}
