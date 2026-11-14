// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_result_split`: `ResultProjection` and
//! `project_result_content`.
//!
//! The decision is the crate's (`split_plan`), on the length of the text in
//! code points; the head is cut from the Python string itself, so a text the
//! crate could not hold (a lone surrogate) is cut as the reference cuts it,
//! and a text that is not cut is handed back as the very object.

use protocore::runtime::tool_result_split::split_plan;
use pyo3::prelude::*;
use pyo3::types::{PyString, PyTuple};

use super::dataclass::{self, FieldDefault};
use crate::bind::leaves::{add_function, slotted_frozen_error};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.tool_result_split";
const FIELDS: &[&str] = &["content", "dropped_chars"];

/// One result's text as the next request should carry it.
#[pyclass(
    name = "ResultProjection",
    module = "protocore.runtime.tool_result_split",
    frozen
)]
pub(crate) struct PyResultProjection {
    content: Py<PyAny>,
    dropped_chars: Py<PyAny>,
}

crate::gc::gc_class!(PyResultProjection {
    traverse: [content, dropped_chars]
});

impl PyResultProjection {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, [self.content.bind(py), self.dropped_chars.bind(py)])
    }
}

#[pymethods]
impl PyResultProjection {
    #[new]
    #[pyo3(signature = (content, dropped_chars = None))]
    fn new(py: Python<'_>, content: Py<PyAny>, dropped_chars: Option<Py<PyAny>>) -> PyResult<Self> {
        Ok(Self {
            content,
            dropped_chars: match dropped_chars {
                Some(value) => value,
                None => 0i64.into_pyobject(py)?.into_any().unbind(),
            },
        })
    }

    #[getter]
    fn content(&self, py: Python<'_>) -> Py<PyAny> {
        self.content.clone_ref(py)
    }

    #[getter]
    fn dropped_chars(&self, py: Python<'_>) -> Py<PyAny> {
        self.dropped_chars.clone_ref(py)
    }

    #[getter]
    fn is_shortened(&self, py: Python<'_>) -> PyResult<bool> {
        self.dropped_chars.bind(py).gt(0)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "ResultProjection",
            name,
            FIELDS,
            false,
        ))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "ResultProjection",
            name,
            FIELDS,
            true,
        ))
    }

    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let equal = slf.get().fields(py)?.eq(other.get().fields(py)?)?;
        Ok(equal.into_pyobject(py)?.to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "ResultProjection(content={}, dropped_chars={})",
            self.content.bind(py).repr()?,
            self.dropped_chars.bind(py).repr()?
        ))
    }

    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        let py = slf.py();
        Ok((slf.get_type().into_any(), slf.get().fields(py)?))
    }
}

/// Shorten ``content`` for the next request, or hand it back untouched.
#[pyfunction]
#[pyo3(signature = (content, *, rc, canonical_ref = None))]
fn project_result_content(
    py: Python<'_>,
    content: &Bound<'_, PyString>,
    rc: &Bound<'_, PyAny>,
    canonical_ref: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyResultProjection> {
    let rc = snapshot_of(rc)?;
    let reference = match canonical_ref {
        Some(value) if value.is_truthy()? => Some(value.str()?.to_str()?.to_string()),
        _ => None,
    };
    let len = i64::try_from(content.len()?).unwrap_or(i64::MAX);
    match split_plan(len, &rc, reference.as_deref()) {
        None => PyResultProjection::new(py, content.clone().into_any().unbind(), None),
        Some(plan) => {
            let stop = isize::try_from(plan.head_stop).unwrap_or(isize::MAX);
            let head = content.get_item(pyo3::types::PySlice::new(py, 0, stop, 1))?;
            let projected = head.add("\n")?.add(plan.pointer)?;
            PyResultProjection::new(
                py,
                projected.unbind(),
                Some(plan.dropped.into_pyobject(py)?.into_any().unbind()),
            )
        }
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    let class = py.get_type::<PyResultProjection>();
    dataclass::shape(
        py,
        &class,
        &[
            ("content", "str", FieldDefault::None),
            (
                "dropped_chars",
                "int",
                FieldDefault::Value(0i64.into_pyobject(py)?.into_any().unbind()),
            ),
        ],
        true,
    )?;
    ns.add("ResultProjection", class)?;
    add_function(&ns, MODULE, wrap_pyfunction!(project_result_content, &ns)?)?;
    Ok(())
}
