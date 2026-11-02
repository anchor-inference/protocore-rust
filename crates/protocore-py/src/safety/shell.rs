// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::{PyAttributeError, PyException};
use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::safety::shell::{DefaultShellSafetyPolicy, ShellPolicyDecision, ShellPolicyVerdict};

use crate::compat::{facade_member, pydantic_validation_error};

const FACADE: &str = "protocore.safety.shell";

pyo3::create_exception!(
    shell,
    ShellSafetyError,
    PyException,
    "Raised when a shell command violates the safety policy."
);

fn verdict_to_py(py: Python<'_>, verdict: ShellPolicyVerdict) -> PyResult<Py<PyAny>> {
    facade_member(py, FACADE, "ShellPolicyVerdict", verdict.as_str())
}

fn verdict_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ShellPolicyVerdict> {
    let text = match obj
        .getattr("value")
        .ok()
        .and_then(|v| v.extract::<String>().ok())
    {
        Some(text) => text,
        None => obj.extract::<String>()?,
    };
    ShellPolicyVerdict::parse(&text).ok_or_else(|| {
        pydantic_validation_error(
            obj.py(),
            "ShellPolicyVerdict",
            &format!("unknown policy verdict: {text}"),
        )
    })
}

/// Result of policy evaluation.
#[pyclass(
    frozen,
    subclass,
    name = "ShellPolicyDecision",
    module = "protocore.safety.shell"
)]
#[derive(Clone)]
pub(crate) struct PyShellPolicyDecision {
    pub(crate) inner: ShellPolicyDecision,
}

#[pymethods]
impl PyShellPolicyDecision {
    #[new]
    #[pyo3(signature = (verdict, reason=String::new(), matched_pattern=String::new()))]
    fn new(verdict: Bound<'_, PyAny>, reason: String, matched_pattern: String) -> PyResult<Self> {
        Ok(Self {
            inner: ShellPolicyDecision {
                verdict: verdict_from_py(&verdict)?,
                reason,
                matched_pattern,
            },
        })
    }

    #[getter]
    fn verdict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        verdict_to_py(py, self.inner.verdict)
    }

    #[getter]
    fn reason(&self) -> String {
        self.inner.reason.clone()
    }

    /// The deny pattern that produced this decision, as the rule is written.
    #[getter]
    fn matched_pattern(&self) -> String {
        self.inner.matched_pattern.clone()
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
        for field in [
            self.inner.verdict.as_str(),
            self.inner.reason.as_str(),
            self.inner.matched_pattern.as_str(),
        ] {
            for byte in field.as_bytes() {
                acc = acc.wrapping_mul(31).wrapping_add(*byte as isize);
            }
        }
        acc
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let verdict = verdict_to_py(py, self.inner.verdict)?
            .bind(py)
            .repr()?
            .to_string();
        let reason = self
            .inner
            .reason
            .clone()
            .into_pyobject(py)?
            .repr()?
            .to_string();
        let pattern = self
            .inner
            .matched_pattern
            .clone()
            .into_pyobject(py)?
            .repr()?
            .to_string();
        Ok(format!(
            "ShellPolicyDecision(verdict={verdict}, reason={reason}, matched_pattern={pattern})"
        ))
    }
}

/// Conservative deny policy applied to every sub-command of a chain.
#[pyclass(
    frozen,
    subclass,
    name = "DefaultShellSafetyPolicy",
    module = "protocore.safety.shell"
)]
pub(crate) struct PyDefaultShellSafetyPolicy {
    inner: DefaultShellSafetyPolicy,
}

#[pymethods]
impl PyDefaultShellSafetyPolicy {
    #[new]
    fn new() -> Self {
        Self {
            inner: DefaultShellSafetyPolicy::new(),
        }
    }

    /// Return a `ShellPolicyDecision` for a full command line.
    ///
    /// The deny patterns run against the whole command first, which catches a
    /// multi-segment attack, then against every sub-command and every
    /// substitution body. The first match denies.
    fn evaluate(&self, py: Python<'_>, command: &str) -> PyResult<Py<PyShellPolicyDecision>> {
        Py::new(
            py,
            PyShellPolicyDecision {
                inner: self.inner.evaluate(command),
            },
        )
    }

    #[pyo3(name = "_evaluate_segment")]
    fn evaluate_segment(
        &self,
        py: Python<'_>,
        segment: &str,
    ) -> PyResult<Py<PyShellPolicyDecision>> {
        Py::new(
            py,
            PyShellPolicyDecision {
                inner: self.inner.evaluate_segment(segment),
            },
        )
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(parent, "shell", "protocore._native.safety.shell")?;
    let exception = m.py().get_type::<ShellSafetyError>();
    exception.setattr("__module__", FACADE)?;
    m.add("ShellSafetyError", exception)?;
    m.add_class::<PyShellPolicyDecision>()?;
    m.add_class::<PyDefaultShellSafetyPolicy>()?;
    let py = m.py();
    m.add("_CMDPOS", protocore::safety::shell::CMDPOS)?;
    let patterns: Vec<(String, &str)> = protocore::safety::shell::deny_patterns();
    m.add("_DENY_PATTERNS", pyo3::types::PyTuple::new(py, patterns)?)?;
    Ok(())
}
