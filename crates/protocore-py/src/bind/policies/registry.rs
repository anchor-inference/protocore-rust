// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.turn_policies`: `TURN_POLICY_ORDER`, `_order_index`
//! and `TurnPolicyRegistry` (`turn_policies/__init__.py:64-190`).
//!
//! The registry holds the host's policy objects as they were given, in the
//! order the crate's [`TURN_POLICY_ORDER`] fixes, and indexes them by the
//! coordinates each declares when it is built. The engine reads its
//! `policies` (`engine.turn_policies = registry`) and the turn consults them
//! natively. `apply(turn)`, a consultation the host drives, is an async
//! iterator over the policies at the turn's coordinate: each answers into a
//! fresh outcome on the host's own `turn`, the grants accumulate into one
//! outcome the turn is left holding, and the first policy that does not
//! answer `proceed` ends it. A policy of the core's set as it was built
//! runs as the crate's policy of its name (`query_a::core_policies`).

use protocore::runtime::turn_policies::{TURN_POLICY_ORDER, order_index};
use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use crate::bind::leaves::coro::{NativeCoroutine, Ready};
use crate::bind::leaves::{add_function, facade_attr};
use crate::bind::stream::driven::{Machine, Next, coroutine};
use crate::surface::namespace;

const CONTRACT: &str = "protocore.contracts.turn_policy";

const MODULE: &str = "protocore.runtime.turn_policies";

/// `_order_index(policy)`: the policy's place in the core's order, or the
/// facade's `UnknownTurnPolicyError`.
#[pyfunction]
#[pyo3(name = "_order_index")]
fn order_index_of(policy: &Bound<'_, PyAny>) -> PyResult<usize> {
    let py = policy.py();
    let name = policy.getattr("name")?;
    let known = name
        .extract::<String>()
        .ok()
        .and_then(|n| order_index(&n).ok());
    match known {
        Some(index) => Ok(index),
        None => Err(PyErr::from_value(
            facade_attr(py, MODULE, "UnknownTurnPolicyError")?.call1((name,))?,
        )),
    }
}

/// `TurnPolicyRegistry(policies)`.
#[pyclass(
    name = "TurnPolicyRegistry",
    module = "protocore.runtime.turn_policies",
    frozen
)]
pub(crate) struct PyTurnPolicyRegistry {
    policies: Py<PyTuple>,
    by_coordinate: Py<PyDict>,
}

crate::gc::gc_class!(PyTurnPolicyRegistry {
    traverse: [policies, by_coordinate]
});

impl PyTurnPolicyRegistry {
    fn build(policies: &Bound<'_, PyAny>) -> PyResult<Self> {
        let py = policies.py();
        // `sorted(policies, key=_order_index)`: every key first, then a
        // stable sort.
        let mut keyed = Vec::new();
        for policy in policies.try_iter()? {
            let policy = policy?;
            keyed.push((order_index_of(&policy)?, policy));
        }
        keyed.sort_by_key(|(index, _)| *index);
        let ordered: Vec<Bound<'_, PyAny>> = keyed.into_iter().map(|(_, p)| p).collect();
        let by_coordinate = PyDict::new(py);
        for policy in &ordered {
            for coordinate in policy.getattr("coordinates")?.try_iter()? {
                let coordinate = coordinate?;
                match by_coordinate.get_item(&coordinate)? {
                    Some(entries) => {
                        entries.call_method1("append", (policy,))?;
                    }
                    None => {
                        by_coordinate.set_item(&coordinate, vec![policy.clone()])?;
                    }
                }
            }
        }
        let frozen = PyDict::new(py);
        for (coordinate, entries) in by_coordinate.iter() {
            frozen.set_item(coordinate, entries.cast::<PyList>()?.to_tuple())?;
        }
        Ok(Self {
            policies: PyTuple::new(py, ordered)?.unbind(),
            by_coordinate: frozen.unbind(),
        })
    }
}

#[pymethods]
impl PyTurnPolicyRegistry {
    #[new]
    fn new(policies: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::build(policies)
    }

    /// Every installed policy, in the order they are consulted.
    #[getter]
    fn policies(&self, py: Python<'_>) -> Py<PyTuple> {
        self.policies.clone_ref(py)
    }

    /// This set with `other`'s policies substituted in by name.
    fn merged_with(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Self> {
        let by_name = PyDict::new(py);
        for policy in self.policies.bind(py).iter() {
            by_name.set_item(policy.getattr("name")?, &policy)?;
        }
        for policy in other.getattr("policies")?.try_iter()? {
            let policy = policy?;
            by_name.set_item(policy.getattr("name")?, &policy)?;
        }
        Self::build(by_name.values().as_any())
    }

    /// The policies consulted at `coordinate`, in order.
    fn at<'py>(
        &self,
        py: Python<'py>,
        coordinate: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        match self.by_coordinate.bind(py).get_item(coordinate)? {
            Some(entries) => Ok(entries),
            None => Ok(PyTuple::empty(py).into_any()),
        }
    }

    /// `async for event in registry.apply(turn)`: every policy at
    /// `turn.coordinate` until one takes the turn.
    fn apply(slf: &Bound<'_, Self>, turn: &Bound<'_, PyAny>) -> PyResult<Py<PyRegistryApply>> {
        Py::new(
            slf.py(),
            PyRegistryApply {
                registry: slf.clone().unbind(),
                turn: turn.clone().unbind(),
                policies: None,
                granted: None,
                index: 0,
                current: None,
                done: false,
            },
        )
    }
}

/// The async iterator of one `registry.apply(turn)`.
#[pyclass(name = "_registry_apply", module = "protocore.runtime.turn_policies")]
pub(crate) struct PyRegistryApply {
    registry: Py<PyTurnPolicyRegistry>,
    turn: Py<PyAny>,
    /// `self.at(turn.coordinate)`, read at the first step.
    policies: Option<Py<PyAny>>,
    /// The consultation's accumulated outcome, made at the first step.
    granted: Option<Py<PyAny>>,
    /// The policy consulted now (or next).
    index: usize,
    /// The async iterator of the policy consulted now.
    current: Option<Py<PyAny>>,
    done: bool,
}

crate::gc::gc_class!(PyRegistryApply {
    traverse: [registry, turn, policies, granted, current],
    clear: [policies, granted, current]
});

fn builtin<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import("builtins")?.getattr(name)
}

/// `TurnPolicyOutcome()`.
fn fresh_outcome(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    facade_attr(py, CONTRACT, "TurnPolicyOutcome")?.call0()
}

struct ApplyNext {
    it: Py<PyRegistryApply>,
}

impl ApplyNext {
    fn stop(&self, py: Python<'_>) -> PyErr {
        let mut this = self.it.bind(py).borrow_mut();
        this.done = true;
        this.current = None;
        PyStopAsyncIteration::new_err(())
    }

    /// The next await: the current policy's next event, or the next
    /// policy's first.
    fn advance(&mut self, py: Python<'_>) -> PyResult<Next> {
        let it = self.it.bind(py);
        let (turn, current) = {
            let this = it.borrow();
            if this.done {
                return Err(PyStopAsyncIteration::new_err(()));
            }
            (
                this.turn.clone_ref(py),
                this.current.as_ref().map(|c| c.clone_ref(py)),
            )
        };
        let turn = turn.bind(py);
        if let Some(current) = current {
            return Ok(Next::Await(
                builtin(py, "anext")?.call1((current,))?.unbind(),
            ));
        }
        let first = it.borrow().policies.is_none();
        if first {
            let granted = fresh_outcome(py)?;
            let registry = it.borrow().registry.clone_ref(py);
            let policies = registry
                .bind(py)
                .call_method1("at", (turn.getattr("coordinate")?,))?;
            let mut this = it.borrow_mut();
            this.granted = Some(granted.unbind());
            this.policies = Some(policies.unbind());
        }
        let (policies, index) = {
            let this = it.borrow();
            (this.policies.as_ref().map(|p| p.clone_ref(py)), this.index)
        };
        let Some(policies) = policies else {
            return Err(self.stop(py));
        };
        let policies = policies.bind(py);
        if index >= policies.len()? {
            return Err(self.stop(py));
        }
        let policy = policies.get_item(index)?;
        let opened = (|| -> PyResult<Bound<'_, PyAny>> {
            turn.setattr("outcome", fresh_outcome(py)?)?;
            builtin(py, "aiter")?.call1((policy.call_method1("apply", (turn,))?,))
        })();
        let opened = match opened {
            Ok(opened) => opened,
            Err(error) => {
                drop(self.stop(py));
                return Err(error);
            }
        };
        it.borrow_mut().current = Some(opened.clone().unbind());
        Ok(Next::Await(
            builtin(py, "anext")?.call1((opened,))?.unbind(),
        ))
    }

    /// The current policy finished: its answer joins the grants, and the
    /// turn is left holding them. `true` when the consultation goes on.
    fn spoken(&self, py: Python<'_>) -> PyResult<bool> {
        let it = self.it.bind(py);
        let (turn, granted) = {
            let mut this = it.borrow_mut();
            this.current = None;
            this.index += 1;
            (
                this.turn.clone_ref(py),
                this.granted.as_ref().map(|g| g.clone_ref(py)),
            )
        };
        let turn = turn.bind(py);
        let Some(granted) = granted else {
            return Ok(false);
        };
        let granted = granted.bind(py);
        let spoken = turn.getattr("outcome")?;
        for grant in ["extra_turn", "rebuild_context"] {
            // `granted.x = granted.x or spoken.x`.
            let kept = granted.getattr(grant)?;
            let value = if kept.is_truthy()? {
                kept
            } else {
                spoken.getattr(grant)?
            };
            granted.setattr(grant, value)?;
        }
        let budget = spoken.getattr("turn_budget")?;
        if !budget.is_none() {
            granted.setattr("turn_budget", budget)?;
        }
        let reason = spoken.getattr("reason")?;
        if reason.is_truthy()? {
            granted.setattr("reason", reason)?;
        }
        let calls = spoken.getattr("tool_calls")?;
        if !calls.is_none() {
            granted.setattr("tool_calls", calls)?;
        }
        let directive = spoken.getattr("directive")?;
        granted.setattr("directive", &directive)?;
        turn.setattr("outcome", granted)?;
        let proceed = facade_attr(py, CONTRACT, "TurnDirective")?.getattr("proceed")?;
        Ok(directive.is(&proceed))
    }
}

impl Machine for ApplyNext {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        self.advance(py)
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        match result {
            Ok(event) => Ok(Next::Return(event)),
            Err(error) if error.is_instance_of::<PyStopAsyncIteration>(py) => {
                let goes_on = match self.spoken(py) {
                    Ok(goes_on) => goes_on,
                    Err(error) => {
                        drop(self.stop(py));
                        return Err(error);
                    }
                };
                if !goes_on {
                    return Err(self.stop(py));
                }
                self.advance(py)
            }
            Err(error) => {
                drop(self.stop(py));
                Err(error)
            }
        }
    }
}

/// `aclose()`: the policy consulted now is closed with the consultation.
struct CloseNext {
    current: Option<Py<PyAny>>,
}

impl Machine for CloseNext {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        match self.current.take() {
            Some(current) => match current.bind(py).getattr_opt("aclose")? {
                Some(aclose) => Ok(Next::Await(aclose.call0()?.unbind())),
                None => Ok(Next::Return(py.None())),
            },
            None => Ok(Next::Return(py.None())),
        }
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        result.map(|_| Next::Return(py.None()))
    }
}

#[pymethods]
impl PyRegistryApply {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        coroutine(py, "TurnPolicyRegistry.apply", ApplyNext { it: slf })
    }

    fn aclose(&mut self, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        let was_done = std::mem::replace(&mut self.done, true);
        let current = self.current.take();
        if was_done || current.is_none() {
            return NativeCoroutine::new(
                py,
                "TurnPolicyRegistry.apply.aclose",
                Ready::new(|py: Python<'_>| Ok(py.None())),
            );
        }
        coroutine(py, "TurnPolicyRegistry.apply.aclose", CloseNext { current })
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add(
        "TURN_POLICY_ORDER",
        PyTuple::new(m.py(), TURN_POLICY_ORDER)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(order_index_of, &ns)?)?;
    ns.add_class::<PyTurnPolicyRegistry>()?;
    Ok(())
}
