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
//! natively; `apply`, a consultation driven from Python, is not built.

use protocore::runtime::turn_policies::{TURN_POLICY_ORDER, order_index};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;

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

    /// `async apply(turn)`: a consultation driven from Python.
    fn apply(&self, _turn: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Err(crate::surface::unbuilt::UnbuiltError::new_err(
            "protocore.runtime.turn_policies.TurnPolicyRegistry.apply is not built yet: its \
             native translation (area policies) has not landed in this wheel; the turn consults \
             the registry natively",
        ))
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
