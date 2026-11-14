// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `coordinates` of a native turn policy as the class attribute the
//! reference declares (`coordinates = frozenset({TurnCoordinate.x})`).
//!
//! The members are the facade's `TurnCoordinate`, which cannot be imported
//! while the extension itself is loading. The class therefore holds a
//! descriptor at first; the first read - on the class or an instance - makes
//! the frozenset and puts it on the class in the descriptor's place, so from
//! then on `Policy.coordinates` and `Policy.__dict__["coordinates"]` are the
//! frozenset itself.

use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyType};

use crate::bind::leaves::facade_attr;

const CONTRACT: &str = "protocore.contracts.turn_policy";

/// The stand-in a native policy class holds under `coordinates` until the
/// first read.
#[pyclass(
    frozen,
    name = "_ClassCoordinates",
    module = "protocore.contracts.turn_policy"
)]
struct ClassCoordinates {
    owner: Py<PyType>,
    members: &'static [&'static str],
}

crate::gc::gc_class!(ClassCoordinates { traverse: [owner] });

#[pymethods]
impl ClassCoordinates {
    fn __get__(
        &self,
        py: Python<'_>,
        _instance: Option<&Bound<'_, PyAny>>,
        _owner: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let coordinate = facade_attr(py, CONTRACT, "TurnCoordinate")?;
        let members = self
            .members
            .iter()
            .map(|value| coordinate.call1((*value,)))
            .collect::<PyResult<Vec<_>>>()?;
        let made = PyFrozenSet::new(py, &members)?.into_any();
        self.owner.bind(py).setattr("coordinates", &made)?;
        Ok(made.unbind())
    }
}

/// Put `coordinates` (the `TurnCoordinate` values `members`) on `class`.
pub(crate) fn install(class: &Bound<'_, PyType>, members: &'static [&'static str]) -> PyResult<()> {
    let py = class.py();
    let stand_in = Py::new(
        py,
        ClassCoordinates {
            owner: class.clone().unbind(),
            members,
        },
    )?;
    class.setattr("coordinates", stand_in)
}
