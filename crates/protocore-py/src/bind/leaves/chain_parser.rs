// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.chain_parser`: `parse_chain` and `CommandSegment`.
//!
//! The parser is the crate's. `CommandSegment` is the reference's frozen,
//! slotted dataclass as a native class: the three fields as given, equality
//! and hashing over them, the dataclass `repr`, `FrozenInstanceError` on
//! assignment, `__match_args__`. `leading_op` holds members of the facade's
//! `ChainOperator`, so `segment.leading_op is ChainOperator.PIPE` holds.
//! What it does not have yet is what `dataclasses` reads off a dataclass
//! (`fields`, `replace`, `asdict`): that emulation is the types area's.

use protocore::runtime::chain_parser::{self as core, ChainOperator};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyFrozenSet, PyList, PyString, PyTuple};

use super::{add_function, facade_attr};

const MODULE: &str = "protocore.runtime.chain_parser";

/// The dataclass fields of `CommandSegment`, in order.
const FIELDS: &[&str] = &["raw", "substitutions", "leading_op"];

/// A single sub-command in a chain.
#[pyclass(
    frozen,
    name = "CommandSegment",
    module = "protocore.runtime.chain_parser"
)]
pub(crate) struct PyCommandSegment {
    raw: Py<PyAny>,
    substitutions: Py<PyAny>,
    leading_op: Py<PyAny>,
}

crate::gc::gc_class!(PyCommandSegment {
    traverse: [raw, substitutions, leading_op]
});

impl PyCommandSegment {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                self.raw.bind(py),
                self.substitutions.bind(py),
                self.leading_op.bind(py),
            ],
        )
    }
}

#[pymethods]
impl PyCommandSegment {
    #[new]
    #[pyo3(signature = (raw, substitutions=None, leading_op=None))]
    fn new(
        py: Python<'_>,
        raw: Py<PyAny>,
        substitutions: Option<Py<PyAny>>,
        leading_op: Option<Py<PyAny>>,
    ) -> Self {
        Self {
            raw,
            substitutions: substitutions.unwrap_or_else(|| PyTuple::empty(py).into_any().unbind()),
            leading_op: leading_op.unwrap_or_else(|| py.None()),
        }
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, FIELDS)?.unbind())
    }

    #[getter]
    fn raw(&self, py: Python<'_>) -> Py<PyAny> {
        self.raw.clone_ref(py)
    }

    #[getter]
    fn substitutions(&self, py: Python<'_>) -> Py<PyAny> {
        self.substitutions.clone_ref(py)
    }

    #[getter]
    fn leading_op(&self, py: Python<'_>) -> Py<PyAny> {
        self.leading_op.clone_ref(py)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "CommandSegment",
            name,
            FIELDS,
            false,
        ))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "CommandSegment",
            name,
            FIELDS,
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
        let not_implemented = || py.NotImplemented();
        if !matches!(op, CompareOp::Eq | CompareOp::Ne) || !other.get_type().is(slf.get_type()) {
            return Ok(not_implemented());
        }
        let Ok(other) = other.cast::<Self>() else {
            return Ok(not_implemented());
        };
        let equal = slf.get().fields(py)?.eq(other.get().fields(py)?)?;
        let answer = if matches!(op, CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(pyo3::types::PyBool::new(py, answer)
            .to_owned()
            .into_any()
            .unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "CommandSegment(raw={}, substitutions={}, leading_op={})",
            self.raw.bind(py).repr()?,
            self.substitutions.bind(py).repr()?,
            self.leading_op.bind(py).repr()?
        ))
    }
}

/// What the `__setattr__` / `__delattr__` of a frozen dataclass declared with
/// `slots=True` raises: `FrozenInstanceError` for a field, and for any other
/// name the `TypeError` of its `super(cls, self)` call up to CPython 3.14,
/// since `slots=True` rebuilds the class the generated method still names
/// (3.15: `FrozenInstanceError` for every name).
pub(crate) fn slotted_frozen_error(
    py: Python<'_>,
    class: &str,
    name: &str,
    fields: &[&str],
    delete: bool,
) -> PyErr {
    if !fields.contains(&name) {
        return crate::types::interpreter::slotted_unknown_name_error(py, class, name, delete);
    }
    let verb = if delete { "delete" } else { "assign to" };
    match py
        .import("dataclasses")
        .and_then(|m| m.getattr("FrozenInstanceError"))
        .and_then(|kind| kind.call1((format!("cannot {verb} field '{name}'"),)))
    {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}

fn operator<'py>(py: Python<'py>, op: Option<ChainOperator>) -> PyResult<Bound<'py, PyAny>> {
    match op {
        None => Ok(py.None().into_bound(py)),
        Some(op) => facade_attr(py, MODULE, "ChainOperator")?.getattr(op.member_name()),
    }
}

/// Parse a shell command line into a chain of `CommandSegment`.
#[pyfunction]
fn parse_chain<'py>(command: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let py = command.py();
    if !command.is_truthy()? {
        return Ok(PyList::empty(py));
    }
    let Ok(text) = command.cast::<PyString>() else {
        return Err(PyTypeError::new_err(format!(
            "parse_chain() takes a str, not {}",
            command.get_type().name()?
        )));
    };
    let segments = core::parse_chain(&text.to_cow()?);
    let list = PyList::empty(py);
    for segment in segments {
        let made = PyCommandSegment {
            raw: PyString::new(py, &segment.raw).into_any().unbind(),
            substitutions: PyTuple::new(py, &segment.substitutions)?
                .into_any()
                .unbind(),
            leading_op: operator(py, segment.leading_op)?.unbind(),
        };
        list.append(Py::new(py, made)?)?;
    }
    Ok(list)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyCommandSegment>()?;
    ns.add("_TWO_CHAR_OPS", PyFrozenSet::new(py, core::TWO_CHAR_OPS)?)?;
    ns.add("_ONE_CHAR_OPS", PyFrozenSet::new(py, core::ONE_CHAR_OPS)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(parse_chain, &ns)?)?;
    Ok(())
}
