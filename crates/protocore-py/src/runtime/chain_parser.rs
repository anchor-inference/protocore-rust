// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule, PyTuple};

use protocore::runtime::chain_parser::{self, ChainOperator, CommandSegment};

use crate::compat::{facade_member, pydantic_validation_error};

const FACADE: &str = "protocore.runtime.chain_parser";

fn operator_to_py(py: Python<'_>, op: Option<ChainOperator>) -> PyResult<Py<PyAny>> {
    match op {
        None => Ok(py.None()),
        Some(op) => facade_member(py, FACADE, "ChainOperator", op.member_name()),
    }
}

fn operator_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Option<ChainOperator>> {
    if obj.is_none() {
        return Ok(None);
    }
    let text = match obj
        .getattr("value")
        .ok()
        .and_then(|v| v.extract::<String>().ok())
    {
        Some(text) => text,
        None => obj.extract::<String>()?,
    };
    ChainOperator::parse(&text).map(Some).ok_or_else(|| {
        pydantic_validation_error(
            obj.py(),
            "ChainOperator",
            &format!("unknown chain operator: {text}"),
        )
    })
}

/// A single sub-command in a chain.
#[pyclass(
    frozen,
    subclass,
    name = "CommandSegment",
    module = "protocore.runtime.chain_parser"
)]
#[derive(Clone)]
pub(crate) struct PyCommandSegment {
    pub(crate) inner: CommandSegment,
}

#[pymethods]
impl PyCommandSegment {
    #[new]
    #[pyo3(signature = (raw, substitutions=None, leading_op=None))]
    fn new(
        raw: String,
        substitutions: Option<Bound<'_, PyAny>>,
        leading_op: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let substitutions = match substitutions {
            None => Vec::new(),
            Some(value) => value.extract::<Vec<String>>()?,
        };
        let leading_op = match leading_op {
            None => None,
            Some(value) => operator_from_py(&value)?,
        };
        Ok(Self {
            inner: CommandSegment {
                raw,
                substitutions,
                leading_op,
            },
        })
    }

    /// Verbatim sub-command text, unescaped.
    #[getter]
    fn raw(&self) -> String {
        self.inner.raw.clone()
    }

    /// `$()` and backtick substitution bodies inside this segment.
    #[getter]
    fn substitutions(&self, py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, self.inner.substitutions.iter())?.unbind())
    }

    /// Operator that connected this segment to its predecessor.
    #[getter]
    fn leading_op(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        operator_to_py(py, self.inner.leading_op)
    }

    fn __setattr__(&self, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(PyAttributeError::new_err(format!(
            "cannot assign to field '{name}'"
        )))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> isize {
        let mut acc = 0isize;
        for byte in self.inner.raw.as_bytes() {
            acc = acc.wrapping_mul(31).wrapping_add(*byte as isize);
        }
        for sub in &self.inner.substitutions {
            for byte in sub.as_bytes() {
                acc = acc.wrapping_mul(31).wrapping_add(*byte as isize);
            }
        }
        if let Some(op) = self.inner.leading_op {
            for byte in op.as_str().as_bytes() {
                acc = acc.wrapping_mul(31).wrapping_add(*byte as isize);
            }
        }
        acc
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let raw = self
            .inner
            .raw
            .clone()
            .into_pyobject(py)?
            .repr()?
            .to_string();
        let subs = self.substitutions(py)?.bind(py).repr()?.to_string();
        let op = operator_to_py(py, self.inner.leading_op)?
            .bind(py)
            .repr()?
            .to_string();
        Ok(format!(
            "CommandSegment(raw={raw}, substitutions={subs}, leading_op={op})"
        ))
    }
}

/// Parse a shell command line into a chain of `CommandSegment`.
#[pyfunction]
#[pyo3(name = "parse_chain")]
fn parse_chain_py(py: Python<'_>, command: &str) -> PyResult<Py<PyList>> {
    let segments = chain_parser::parse_chain(command);
    let out = PyList::empty(py);
    for inner in segments {
        out.append(Py::new(py, PyCommandSegment { inner })?)?;
    }
    Ok(out.unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "chain_parser",
        "protocore._native.runtime.chain_parser",
    )?;
    m.add_class::<PyCommandSegment>()?;
    m.add_function(wrap_pyfunction!(parse_chain_py, &m)?)?;
    Ok(())
}
