// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.answer_narration` over
//! `protocore::runtime::answer_narration`.
//!
//! The module's compiled patterns are published as Python `re.Pattern`
//! objects of the reference's own pattern text and flags (they are data the
//! module exposes; the measurement itself is the crate's).

use protocore::runtime::answer_narration as core;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyModule};

use crate::bind::leaves::add_function;
use crate::native_dataclass;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.answer_narration";

native_dataclass!(
    PyNarrationSpan,
    "NarrationSpan",
    "protocore.runtime.answer_narration"
);

#[pymethods]
impl PyNarrationSpan {
    /// `found` (`answer_narration.py:146`): `self.length > 0`.
    #[getter]
    fn found(&self, py: Python<'_>) -> PyResult<bool> {
        self.field(py, "length").gt(0)
    }
}

fn span_object(py: Python<'_>, span: core::NarrationSpan) -> PyResult<Py<PyNarrationSpan>> {
    Py::new(
        py,
        PyNarrationSpan::of(vec![
            span.length.into_pyobject(py)?.into_any().unbind(),
            PyBool::new(py, span.settled).to_owned().into_any().unbind(),
        ]),
    )
}

/// `leading_narration_span(text, *, scan_chars, complete)`.
#[pyfunction]
#[pyo3(signature = (text, *, scan_chars, complete))]
fn leading_narration_span(
    py: Python<'_>,
    text: &str,
    scan_chars: i64,
    complete: bool,
) -> PyResult<Py<PyNarrationSpan>> {
    span_object(py, core::leading_narration_span(text, scan_chars, complete))
}

/// `_is_state(sentence)`.
#[pyfunction]
fn _is_state(sentence: &str) -> bool {
    core::is_state(sentence)
}

/// `_is_intent(sentence, *, after_state)`.
#[pyfunction]
#[pyo3(signature = (sentence, *, after_state))]
fn _is_intent(sentence: &str, after_state: bool) -> bool {
    core::is_intent(sentence, after_state)
}

/// The reference's patterns and flags (`answer_narration.py:50-123`).
const PATTERNS: [(&str, &str, bool); 10] = [
    ("_SENTENCE_END", r"(?<=[.!?…])[ \t]+", false),
    ("_SELF", core::SELF_PATTERN, true),
    ("_ENOUGH", core::ENOUGH_PATTERN, true),
    ("_MATERIAL", core::MATERIAL_PATTERN, true),
    ("_DONE", core::DONE_PATTERN, true),
    ("_ACT_1SG", core::ACT_1SG_PATTERN, true),
    ("_INTENT_VERB", core::INTENT_VERB_PATTERN, true),
    ("_PURPOSE", core::PURPOSE_PATTERN, true),
    ("_DELIVERABLE", core::DELIVERABLE_PATTERN, true),
    ("_PRESENTATIVE", core::PRESENTATIVE_PATTERN, true),
];

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add_class::<PyNarrationSpan>()?;
    ns.add("_MAX_STATE_SENTENCE_CHARS", core::MAX_STATE_SENTENCE_CHARS)?;
    ns.add(
        "_MAX_INTENT_SENTENCE_CHARS",
        core::MAX_INTENT_SENTENCE_CHARS,
    )?;
    let re = py.import("re")?;
    let ignorecase = re.getattr("IGNORECASE")?;
    for (name, pattern, ignore_case) in PATTERNS {
        let compiled = if ignore_case {
            re.call_method1("compile", (pattern, &ignorecase))?
        } else {
            re.call_method1("compile", (pattern,))?
        };
        ns.add(name, compiled)?;
    }
    for function in [
        wrap_pyfunction!(leading_narration_span, &ns)?,
        wrap_pyfunction!(_is_state, &ns)?,
        wrap_pyfunction!(_is_intent, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
