// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

use protocore::runtime::loop_guard::{
    self, LoopGuardHit, canonical_tool_fingerprint, identical_tool_should_block,
};

use crate::compat::{py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let message = format!("cannot assign to field '{name}'");
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1((message.clone(),))?))
    };
    built().unwrap_or_else(|_| PyAttributeError::new_err(message))
}

/// One firing of the loop guard.
#[pyclass(
    frozen,
    subclass,
    name = "LoopGuardHit",
    module = "protocore.runtime.loop_guard"
)]
#[derive(Clone)]
pub(crate) struct PyLoopGuardHit {
    inner: LoopGuardHit,
}

impl PyLoopGuardHit {
    fn wrap(py: Python<'_>, inner: LoopGuardHit) -> PyResult<Py<Self>> {
        Py::new(py, Self { inner })
    }
}

#[pymethods]
impl PyLoopGuardHit {
    #[new]
    #[pyo3(signature = (kind, nudge_index, stripped_chars, fingerprint))]
    fn new(kind: String, nudge_index: i64, stripped_chars: i64, fingerprint: String) -> Self {
        Self {
            inner: LoopGuardHit {
                kind,
                nudge_index,
                stripped_chars,
                fingerprint,
            },
        }
    }

    #[getter]
    fn kind(&self) -> String {
        self.inner.kind.clone()
    }

    #[getter]
    fn nudge_index(&self) -> i64 {
        self.inner.nudge_index
    }

    #[getter]
    fn stripped_chars(&self) -> i64 {
        self.inner.stripped_chars
    }

    #[getter]
    fn fingerprint(&self) -> String {
        self.inner.fingerprint.clone()
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.inner.kind.hash(&mut hasher);
        self.inner.nudge_index.hash(&mut hasher);
        self.inner.stripped_chars.hash(&mut hasher);
        self.inner.fingerprint.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "LoopGuardHit(kind={:?}, nudge_index={}, stripped_chars={}, fingerprint={:?})",
            self.inner.kind,
            self.inner.nudge_index,
            self.inner.stripped_chars,
            self.inner.fingerprint
        )
    }
}

/// Cut a repeated tail off `buffer`, returning what is kept and how much went.
#[pyfunction]
#[pyo3(name = "repeating_tail_cut")]
#[pyo3(signature = (buffer, *, min_chars, window_tokens))]
fn repeating_tail_cut_py(buffer: &str, min_chars: i64, window_tokens: i64) -> (String, i64) {
    loop_guard::repeating_tail_cut(buffer, min_chars, window_tokens)
}

/// Cut a repeating tail from the visible text, the reasoning, or both.
#[pyfunction]
#[pyo3(name = "inspect_stream_repeat")]
fn inspect_stream_repeat_py(
    py: Python<'_>,
    text_buffer: &str,
    reasoning_buffer: &str,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let constants = snapshot_from_py(&rc)?;
    let (text, reasoning, hit) =
        loop_guard::inspect_stream_repeat(text_buffer, reasoning_buffer, &constants);
    let carried: Py<PyAny> = match hit {
        None => py.None(),
        Some(hit) => PyLoopGuardHit::wrap(py, hit)?.into_any(),
    };
    Ok((text, reasoning, carried)
        .into_pyobject(py)?
        .unbind()
        .into_any())
}

/// The stable identity of one tool call, for identical-call detection.
#[pyfunction]
#[pyo3(name = "canonical_tool_fingerprint")]
fn canonical_tool_fingerprint_py(name: &str, arguments: Bound<'_, PyAny>) -> PyResult<String> {
    let value = py_to_value(&arguments)?;
    Ok(canonical_tool_fingerprint(name, &value))
}

/// Whether this fingerprint has already been executed as often as it may be.
#[pyfunction]
#[pyo3(name = "identical_tool_should_block")]
fn identical_tool_should_block_py(
    fingerprint: &str,
    prior_counts: Bound<'_, PyDict>,
    rc: Bound<'_, PyAny>,
) -> PyResult<bool> {
    let mut counts: IndexMap<String, i64> = IndexMap::new();
    for (key, value) in prior_counts.iter() {
        counts.insert(key.extract::<String>()?, value.extract::<i64>()?);
    }
    let constants = snapshot_from_py(&rc)?;
    Ok(identical_tool_should_block(
        fingerprint,
        &counts,
        &constants,
    ))
}

/// One passage with its runs of whitespace collapsed, as the guard compares it.
#[pyfunction]
#[pyo3(name = "_normalize_passage")]
fn normalize_passage_py(text: &str) -> String {
    protocore::runtime::loop_guard::normalize_passage(text)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "loop_guard", "protocore._native.runtime.loop_guard")?;
    m.add_class::<PyLoopGuardHit>()?;
    m.add_function(wrap_pyfunction!(repeating_tail_cut_py, &m)?)?;
    m.add_function(wrap_pyfunction!(inspect_stream_repeat_py, &m)?)?;
    m.add_function(wrap_pyfunction!(canonical_tool_fingerprint_py, &m)?)?;
    m.add_function(wrap_pyfunction!(identical_tool_should_block_py, &m)?)?;
    m.add_function(wrap_pyfunction!(normalize_passage_py, &m)?)?;
    Ok(())
}
