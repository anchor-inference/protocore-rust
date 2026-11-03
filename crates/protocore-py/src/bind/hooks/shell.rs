// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.safety.shell`: `DefaultShellSafetyPolicy` and the deny list.
//!
//! The policy is the crate's, matching as the running interpreter's `re`
//! does (its table is chosen by `sys.version_info`; an interpreter the pin's
//! deny list has no table for is refused when the policy is made, not
//! answered differently). `ShellPolicyDecision` is the pin's dataclass,
//! copied into the facade (a carrier the native turn never reads: it reads
//! the crate's decision), and `ShellPolicyVerdict`, `ShellSafetyError` are
//! the facade's classes; the decision is built from them when it is
//! returned.
//!
//! A command with a lone surrogate (a `str` no UTF-8 string can hold) is
//! evaluated with U+FFFD in its place: `export/scripts/gen_shell_patterns.py`
//! checks, for every atom of every pattern, that the pin's `re` treats
//! every surrogate as it treats U+FFFD, so the decision is the same.
//!
//! A subclass that overrides `_evaluate_segment` (or `evaluate`, for the
//! substitution bodies) is honoured: the walk then calls the override, as
//! the reference's `evaluate` calls `self._evaluate_segment`.

use protocore::runtime::chain_parser::parse_chain;
use protocore::safety::shell::{self as core, CMDPOS, deny_patterns};
use protocore::safety::{ShellPolicyDecision, ShellPolicyVerdict};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::{PyString, PyTuple, PyType};

use crate::bind::leaves::facade_attr;

const MODULE: &str = "protocore.safety.shell";

/// Conservative deny policy applied to every sub-command of a chain.
#[pyclass(
    subclass,
    name = "DefaultShellSafetyPolicy",
    module = "protocore.safety.shell"
)]
pub(crate) struct PyDefaultShellSafetyPolicy {
    policy: core::DefaultShellSafetyPolicy,
}

fn running_policy(py: Python<'_>) -> PyResult<core::DefaultShellSafetyPolicy> {
    let info = py.import("sys")?.getattr("version_info")?;
    let version = format!(
        "{}.{}",
        info.getattr("major")?.extract::<u32>()?,
        info.getattr("minor")?.extract::<u32>()?
    );
    core::DefaultShellSafetyPolicy::for_python(&version).ok_or_else(|| {
        PyRuntimeError::new_err(format!(
            "the shell safety policy has no deny table for Python {version} (it has {}): \
             its classes and case folding follow the interpreter's Unicode database",
            core::DefaultShellSafetyPolicy::pythons()
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })
}

/// The command as the crate takes it: a lone surrogate becomes U+FFFD.
fn command_text(command: &Bound<'_, PyString>) -> String {
    command.to_string_lossy().into_owned()
}

fn decision_to_py(py: Python<'_>, decision: ShellPolicyDecision) -> PyResult<Py<PyAny>> {
    let verdict_class = facade_attr(py, MODULE, "ShellPolicyVerdict")?;
    let verdict = verdict_class.getattr(match decision.verdict {
        ShellPolicyVerdict::Allow => "allow",
        ShellPolicyVerdict::Deny => "deny",
    })?;
    let class = facade_attr(py, MODULE, "ShellPolicyDecision")?;
    Ok(class
        .call1((verdict, decision.reason, decision.matched_pattern))?
        .unbind())
}

/// Whether the object's class replaces the method `name` of the native class.
fn overrides(slf: &Bound<'_, PyDefaultShellSafetyPolicy>, name: &str) -> PyResult<bool> {
    let py = slf.py();
    let own = slf.get_type();
    if own.is(py.get_type::<PyDefaultShellSafetyPolicy>()) {
        return Ok(false);
    }
    let base = py.get_type::<PyDefaultShellSafetyPolicy>().getattr(name)?;
    Ok(!own.getattr(name)?.is(&base))
}

fn is_deny(py: Python<'_>, decision: &Bound<'_, PyAny>) -> PyResult<bool> {
    let deny = facade_attr(py, MODULE, "ShellPolicyVerdict")?.getattr("deny")?;
    Ok(decision.getattr("verdict")?.is(&deny))
}

#[pymethods]
impl PyDefaultShellSafetyPolicy {
    /// As `object.__new__` for a class without `__init__`: arguments are
    /// refused unless a subclass's `__init__` takes them.
    #[new]
    #[classmethod]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        cls: &Bound<'_, PyType>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, pyo3::types::PyDict>>,
    ) -> PyResult<Self> {
        let py = cls.py();
        if !args.is_empty() || kwargs.is_some_and(|k| !k.is_empty()) {
            let object_init = py.get_type::<pyo3::types::PyAny>().getattr("__init__")?;
            if cls.getattr("__init__")?.is(&object_init) {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "{}() takes no arguments",
                    cls.name()?
                )));
            }
        }
        Ok(Self {
            policy: running_policy(py)?,
        })
    }

    /// Return the decision for a full command line: the deny patterns on the
    /// full command, then on every sub-command and substitution body.
    fn evaluate(slf: &Bound<'_, Self>, command: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let text = command.cast::<PyString>()?;
        if !overrides(slf, "_evaluate_segment")? && !overrides(slf, "evaluate")? {
            let decision = slf.borrow().policy.evaluate(&command_text(text));
            return decision_to_py(py, decision);
        }
        // The reference's walk, calling the subclass's methods.
        let policy = slf.borrow().policy;
        let text = command_text(text);
        if text.chars().all(|c| policy.is_space(c)) {
            return decision_to_py(py, ShellPolicyDecision::allow());
        }
        let full = slf.call_method1("_evaluate_segment", (command,))?;
        if is_deny(py, &full)? {
            return Ok(full.unbind());
        }
        for segment in parse_chain(&text) {
            let verdict = slf.call_method1("_evaluate_segment", (segment.raw.as_str(),))?;
            if is_deny(py, &verdict)? {
                return Ok(verdict.unbind());
            }
            for sub in &segment.substitutions {
                let sub_verdict = slf.call_method1("evaluate", (sub.as_str(),))?;
                if is_deny(py, &sub_verdict)? {
                    return Ok(sub_verdict.unbind());
                }
            }
        }
        decision_to_py(py, ShellPolicyDecision::allow())
    }

    fn _evaluate_segment(
        &self,
        py: Python<'_>,
        segment: &Bound<'_, PyString>,
    ) -> PyResult<Py<PyAny>> {
        decision_to_py(py, self.policy.evaluate_segment(&command_text(segment)))
    }
}

/// `_COMPILED`: the deny list compiled by the running interpreter's `re`,
/// as the reference holds it (nothing in the crate reads it).
fn compiled(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let re = py.import("re")?;
    let ignorecase = re.getattr("IGNORECASE")?;
    let items = deny_patterns()
        .iter()
        .map(|(pattern, reason)| {
            let compiled = re.getattr("compile")?.call1((*pattern, &ignorecase))?;
            PyTuple::new(py, [compiled, PyString::new(py, reason).into_any()])
        })
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyTuple::new(py, items)?.into_any().unbind())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyDefaultShellSafetyPolicy>()?;
    ns.add("_CMDPOS", CMDPOS)?;
    let patterns = deny_patterns()
        .iter()
        .map(|(pattern, reason)| PyTuple::new(py, [*pattern, *reason]))
        .collect::<PyResult<Vec<_>>>()?;
    ns.add("_DENY_PATTERNS", PyTuple::new(py, patterns)?)?;
    ns.add("_COMPILED", compiled(py)?)?;
    Ok(())
}
