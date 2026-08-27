// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;

use protocore::runtime::answer_narration as narration;
use pyo3::types::PyModule;

use protocore::runtime::answer_narration::{self, NarrationSpan};

use crate::compat::register_submodule;

fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let message = format!("cannot assign to field '{name}'");
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1((message.clone(),))?))
    };
    built().unwrap_or_else(|_| PyAttributeError::new_err(message))
}

/// How much leading narration the text has, and whether that can still grow.
#[pyclass(
    frozen,
    subclass,
    name = "NarrationSpan",
    module = "protocore.runtime.answer_narration"
)]
#[derive(Clone)]
pub(crate) struct PyNarrationSpan {
    inner: NarrationSpan,
}

#[pymethods]
impl PyNarrationSpan {
    #[new]
    #[pyo3(signature = (length, settled))]
    fn new(length: usize, settled: bool) -> Self {
        Self {
            inner: NarrationSpan { length, settled },
        }
    }

    #[getter]
    fn length(&self) -> usize {
        self.inner.length
    }

    #[getter]
    fn settled(&self) -> bool {
        self.inner.settled
    }

    #[getter]
    fn found(&self) -> bool {
        self.inner.found()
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
        self.inner.length.hash(&mut hasher);
        self.inner.settled.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "NarrationSpan(length={}, settled={})",
            self.inner.length,
            if self.inner.settled { "True" } else { "False" }
        )
    }
}

/// Measure the run of process narration at the head of `text`.
#[pyfunction]
#[pyo3(name = "leading_narration_span")]
#[pyo3(signature = (text, *, scan_chars, complete))]
fn leading_narration_span_py(
    py: Python<'_>,
    text: &str,
    scan_chars: i64,
    complete: bool,
) -> PyResult<Py<PyNarrationSpan>> {
    let ceiling = usize::try_from(scan_chars).unwrap_or(0);
    let span = answer_narration::leading_narration_span(text, ceiling, complete);
    Py::new(py, PyNarrationSpan { inner: span })
}

/// Whether one sentence is the run claiming its own gathering is complete.
#[pyfunction]
#[pyo3(name = "_is_state")]
fn is_state_py(sentence: &str) -> bool {
    narration::is_state(sentence)
}

/// Whether one sentence is the run announcing what it is about to write.
#[pyfunction]
#[pyo3(name = "_is_intent", signature = (sentence, *, after_state))]
fn is_intent_py(sentence: &str, after_state: bool) -> bool {
    narration::is_intent(sentence, after_state)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "answer_narration",
        "protocore._native.runtime.answer_narration",
    )?;
    m.add_class::<PyNarrationSpan>()?;
    m.add_function(wrap_pyfunction!(leading_narration_span_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_state_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_intent_py, &m)?)?;
    for (name, pattern) in [
        ("SELF_PATTERN", narration::SELF_PATTERN),
        ("ENOUGH_PATTERN", narration::ENOUGH_PATTERN),
        ("MATERIAL_PATTERN", narration::MATERIAL_PATTERN),
        ("DONE_PATTERN", narration::DONE_PATTERN),
        ("ACT_1SG_PATTERN", narration::ACT_1SG_PATTERN),
        ("INTENT_VERB_PATTERN", narration::INTENT_VERB_PATTERN),
        ("PURPOSE_PATTERN", narration::PURPOSE_PATTERN),
        ("DELIVERABLE_PATTERN", narration::DELIVERABLE_PATTERN),
        ("PRESENTATIVE_PATTERN", narration::PRESENTATIVE_PATTERN),
    ] {
        m.add(name, pattern)?;
    }
    m.add(
        "_MAX_STATE_SENTENCE_CHARS",
        narration::MAX_STATE_SENTENCE_CHARS,
    )?;
    m.add(
        "_MAX_INTENT_SENTENCE_CHARS",
        narration::MAX_INTENT_SENTENCE_CHARS,
    )?;
    Ok(())
}
