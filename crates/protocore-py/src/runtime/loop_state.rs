// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyModule, PyTuple};

use protocore::runtime::loop_state::{self, LoopState, TERMINAL_STATES};

const FACADE: &str = "protocore.runtime.loop_state";

/// Build the error, carrying the offending pair the caller handed us so a
/// reader of `from_state` / `to_state` sees exactly what it passed.
///
/// The class is the facade's, because its constructor takes the pair and
/// builds the message from it; a caller that raises one itself gets the same
/// message this does.
fn invalid_transition(
    py: Python<'_>,
    from_state: &Bound<'_, PyAny>,
    to_state: &Bound<'_, PyAny>,
    from_value: &str,
    to_value: &str,
) -> PyErr {
    let build = || -> PyResult<PyErr> {
        let cls = py.import(FACADE)?.getattr("InvalidStateTransitionError")?;
        match cls.call1((from_state, to_state)) {
            Ok(instance) => Ok(PyErr::from_value(instance)),
            // A phase that is not one of the facade's members has no value to
            // read, and the pair still has to reach the caller, so the message
            // is written from what was read off it and the pair attached.
            Err(_) => {
                let message =
                    format!("invalid LoopState transition: {from_value} \u{2192} {to_value}");
                let instance = cls.call_method1("__new__", (&cls,))?;
                instance.setattr("args", (message,))?;
                instance.setattr("from_state", from_state)?;
                instance.setattr("to_state", to_state)?;
                Ok(PyErr::from_value(instance))
            }
        }
    };
    build().unwrap_or_else(|err| err)
}

/// Read a phase off whatever the caller passed; the facade's members are
/// strings, so anything that reads as one is accepted.
fn phase_value(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(text) = obj.getattr("value").and_then(|v| v.extract::<String>()) {
        return Ok(text);
    }
    obj.extract::<String>()
}

/// Build the refusal for one illegal transition, for a caller outside this
/// module that already knows both phases.
pub(crate) fn invalid_transition_error(
    py: Python<'_>,
    from_state: LoopState,
    to_state: LoopState,
) -> PyErr {
    let build = || -> PyResult<PyErr> {
        let facade = py.import(FACADE)?.getattr("LoopState")?;
        let from_member = facade.call1((from_state.as_str(),))?;
        let to_member = facade.call1((to_state.as_str(),))?;
        Ok(invalid_transition(
            py,
            &from_member,
            &to_member,
            from_state.as_str(),
            to_state.as_str(),
        ))
    };
    build().unwrap_or_else(|err| err)
}

/// Raise `InvalidStateTransitionError` if the transition is illegal.
#[pyfunction]
#[pyo3(name = "assert_transition")]
fn assert_transition_py(
    py: Python<'_>,
    from_state: Bound<'_, PyAny>,
    to_state: Bound<'_, PyAny>,
) -> PyResult<()> {
    let from_value = phase_value(&from_state)?;
    let to_value = phase_value(&to_state)?;
    let legal = match (LoopState::parse(&from_value), LoopState::parse(&to_value)) {
        (Some(from), Some(to)) => loop_state::assert_transition(from, to).is_ok(),
        _ => false,
    };
    if legal {
        Ok(())
    } else {
        Err(invalid_transition(
            py,
            &from_state,
            &to_state,
            &from_value,
            &to_value,
        ))
    }
}

/// Return `True` if `state` is a terminal phase.
#[pyfunction]
#[pyo3(name = "is_terminal")]
fn is_terminal_py(state: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(LoopState::parse(&phase_value(&state)?).is_some_and(loop_state::is_terminal))
}

/// The terminal phases, so the facade can build its frozen set from the one
/// table that decides which they are.
#[pyfunction]
fn terminal_state_values(py: Python<'_>) -> PyResult<Py<PyTuple>> {
    Ok(PyTuple::new(py, TERMINAL_STATES.iter().map(|s| s.as_str()))?.unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "loop_state",
        "protocore._native.runtime.loop_state",
    )?;
    m.add_function(wrap_pyfunction!(assert_transition_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_terminal_py, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_state_values, &m)?)?;
    Ok(())
}
