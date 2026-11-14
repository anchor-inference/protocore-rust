// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.loop_state`: the transition table and its checks.
//!
//! `LoopState`, `InvalidStateTransitionError` and `UnwitnessedAwaitError`
//! are the facade's classes. A state is read by its value, as the
//! reference's `frozenset` and `dict` lookups read a `StrEnum` member (a
//! plain string of the same value matches too); `assert_awaiting_is_witnessed`
//! compares by identity with `LoopState.AWAITING`, as the reference does.

use protocore::runtime::loop_state::{
    self as core, LoopState, TERMINAL_STATES, UNWITNESSED_AWAIT_MESSAGE,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyString};

use super::{add_function, facade_attr};

const MODULE: &str = "protocore.runtime.loop_state";

fn member<'py>(py: Python<'py>, state: LoopState) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, MODULE, "LoopState")?.getattr(state.member_name())
}

/// How the reference looks a value up: as a key of its table of
/// transitions, or in a set of states.
#[derive(Clone, Copy)]
enum Lookup {
    DictKey,
    SetElement,
}

/// The state a value stands for in a lookup by value: hashing it first, so
/// an unhashable value fails as the reference's dict or set lookup does.
fn looked_up(value: &Bound<'_, PyAny>, lookup: Lookup) -> PyResult<Option<LoopState>> {
    match lookup {
        Lookup::DictKey => crate::types::interpreter::hash_as_dict_key(value)?,
        Lookup::SetElement => crate::types::interpreter::hash_as_set_element(value)?,
    }
    Ok(value
        .cast::<PyString>()
        .ok()
        .and_then(|text| text.to_str().ok().and_then(LoopState::parse)))
}

fn terminal_states(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let members = TERMINAL_STATES
        .iter()
        .map(|state| member(py, *state))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyFrozenSet::new(py, &members)?.into_any().unbind())
}

fn valid_transitions(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let table = PyDict::new(py);
    for state in LoopState::ALL {
        let targets = core::legal_targets(state)
            .iter()
            .map(|target| member(py, *target))
            .collect::<PyResult<Vec<_>>>()?;
        table.set_item(member(py, state)?, PyFrozenSet::new(py, &targets)?)?;
    }
    Ok(table.into_any().unbind())
}

#[pyfunction]
fn assert_transition(from_state: &Bound<'_, PyAny>, to_state: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = from_state.py();
    // `_VALID_TRANSITIONS.get(from_state, frozenset())`, then
    // `to_state not in legal`.
    let from = looked_up(from_state, Lookup::DictKey)?;
    let to = looked_up(to_state, Lookup::SetElement)?;
    let legal = match (from, to) {
        (Some(from), Some(to)) => core::assert_transition(from, to).is_ok(),
        _ => false,
    };
    if legal {
        return Ok(());
    }
    let error =
        facade_attr(py, MODULE, "InvalidStateTransitionError")?.call1((from_state, to_state))?;
    Err(PyErr::from_value(error))
}

#[pyfunction]
fn assert_awaiting_is_witnessed(
    to_state: &Bound<'_, PyAny>,
    pending_interrupts: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = to_state.py();
    if !to_state.is(&member(py, LoopState::Awaiting)?) {
        return Ok(());
    }
    let pending = match pending_interrupts.extract::<i64>() {
        Ok(count) => count,
        // A count the crate cannot hold is compared as Python compares it.
        Err(_) => {
            if pending_interrupts.le(0)? {
                0
            } else {
                1
            }
        }
    };
    if core::assert_awaiting_is_witnessed(LoopState::Awaiting, pending).is_ok() {
        return Ok(());
    }
    let error =
        facade_attr(py, MODULE, "UnwitnessedAwaitError")?.call1((UNWITNESSED_AWAIT_MESSAGE,))?;
    Err(PyErr::from_value(error))
}

#[pyfunction]
fn is_terminal(state: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(looked_up(state, Lookup::SetElement)?.is_some_and(core::is_terminal))
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "TERMINAL_STATES" => Some(terminal_states(py)?),
        "_VALID_TRANSITIONS" => Some(valid_transitions(py)?),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(assert_transition, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(assert_awaiting_is_witnessed, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(is_terminal, &ns)?)?;
    super::publish_lazy(m, MODULE, lazy)
}
