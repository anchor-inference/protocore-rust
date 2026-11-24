// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.context.carrier`: the summary carrier and its budgets.
//!
//! `Carrier` is the reference's frozen, slotted dataclass as a native class
//! (fields as given, equality, hashing, `repr`, `FrozenInstanceError`); what
//! `dataclasses` reads off it is the types area's emulation.

use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple};

use protocore::runtime::context::carrier as core;

use crate::bind::leaves::add_function;
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.context.carrier";

const FIELDS: &[&str] = &[
    "text",
    "tokens",
    "sections",
    "headed",
    "clamped",
    "recovered",
    "echoed_lines",
];

/// A summary as it will be committed, and how it got that way.
#[pyclass(frozen, name = "Carrier", module = "protocore.runtime.context.carrier")]
pub(crate) struct PyCarrier {
    values: [Py<PyAny>; 7],
}

crate::gc::gc_class!(PyCarrier { traverse: [values] });

impl PyCarrier {
    fn from_core(py: Python<'_>, carrier: core::Carrier) -> PyResult<Py<Self>> {
        let sections = PyTuple::new(py, &carrier.sections)?.into_any().unbind();
        Py::new(
            py,
            Self {
                values: [
                    PyString::new(py, &carrier.text).into_any().unbind(),
                    carrier.tokens.into_pyobject(py)?.into_any().unbind(),
                    sections,
                    PyBool::new(py, carrier.headed)
                        .to_owned()
                        .into_any()
                        .unbind(),
                    PyBool::new(py, carrier.clamped)
                        .to_owned()
                        .into_any()
                        .unbind(),
                    PyString::new(py, &carrier.recovered).into_any().unbind(),
                    carrier.echoed_lines.into_pyobject(py)?.into_any().unbind(),
                ],
            },
        )
    }

    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.values.iter().map(|v| v.bind(py)))
    }
}

#[pymethods]
impl PyCarrier {
    #[new]
    #[pyo3(signature = (text, tokens, sections, headed, clamped, recovered=None, echoed_lines=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        text: Py<PyAny>,
        tokens: Py<PyAny>,
        sections: Py<PyAny>,
        headed: Py<PyAny>,
        clamped: Py<PyAny>,
        recovered: Option<Py<PyAny>>,
        echoed_lines: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            values: [
                text,
                tokens,
                sections,
                headed,
                clamped,
                recovered.unwrap_or_else(|| PyString::new(py, "").into_any().unbind()),
                match echoed_lines {
                    Some(value) => value,
                    None => 0i64.into_pyobject(py)?.into_any().unbind(),
                },
            ],
        })
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, FIELDS)?.unbind())
    }

    #[getter]
    fn text(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[0].clone_ref(py)
    }

    #[getter]
    fn tokens(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[1].clone_ref(py)
    }

    #[getter]
    fn sections(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[2].clone_ref(py)
    }

    #[getter]
    fn headed(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[3].clone_ref(py)
    }

    #[getter]
    fn clamped(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[4].clone_ref(py)
    }

    #[getter]
    fn recovered(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[5].clone_ref(py)
    }

    #[getter]
    fn echoed_lines(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[6].clone_ref(py)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(py, "Carrier", name, FIELDS, false))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(py, "Carrier", name, FIELDS, true))
    }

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
        if !matches!(op, CompareOp::Eq | CompareOp::Ne) || !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let Ok(other) = other.cast::<Self>() else {
            return Ok(py.NotImplemented());
        };
        let equal = slf.get().fields(py)?.eq(other.get().fields(py)?)?;
        let answer = if matches!(op, CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let parts = FIELDS
            .iter()
            .zip(&self.values)
            .map(|(name, value)| Ok(format!("{name}={}", value.bind(py).repr()?)))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(format!("Carrier({})", parts.join(", ")))
    }
}

/// What the `__setattr__` / `__delattr__` of a frozen dataclass declared with
/// `slots=True` raises: `FrozenInstanceError` for a field, and for any other
/// name the `TypeError` of its `super(cls, self)` call up to CPython 3.14
/// (3.15: `FrozenInstanceError` for every name).
fn slotted_frozen_error(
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

/// `read_carrier(raw, *, budget_tokens, rc, truncated=False, instruction="")`.
#[pyfunction]
#[pyo3(signature = (raw, *, budget_tokens, rc, truncated=false, instruction=""))]
fn read_carrier(
    py: Python<'_>,
    raw: &str,
    budget_tokens: i64,
    rc: &Bound<'_, PyAny>,
    truncated: bool,
    instruction: &str,
) -> PyResult<Py<PyCarrier>> {
    let rc = snapshot_of(rc)?;
    let carrier = core::read_carrier(raw, budget_tokens, &rc, truncated, instruction);
    PyCarrier::from_core(py, carrier)
}

/// `summary_output_budget(before_tokens, rc, *, ceiling)`.
#[pyfunction]
#[pyo3(signature = (before_tokens, rc, *, ceiling))]
fn summary_output_budget(before_tokens: i64, rc: &Bound<'_, PyAny>, ceiling: i64) -> PyResult<i64> {
    Ok(core::summary_output_budget(
        before_tokens,
        &*snapshot_of(rc)?,
        ceiling,
    ))
}

/// `request_max_tokens(budget_tokens)`.
#[pyfunction]
fn request_max_tokens(budget_tokens: i64) -> i64 {
    core::request_max_tokens(budget_tokens)
}

/// `instruction_sentences(instruction, *, min_chars=30)`.
#[pyfunction]
#[pyo3(signature = (instruction, *, min_chars=30))]
fn instruction_sentences<'py>(
    py: Python<'py>,
    instruction: &str,
    min_chars: i64,
) -> PyResult<Bound<'py, PyTuple>> {
    let min = usize::try_from(min_chars).unwrap_or(0);
    PyTuple::new(py, core::instruction_sentences(instruction, min))
}

/// `carrier_header(*, messages, kind, pointer)`.
#[pyfunction]
#[pyo3(signature = (*, messages, kind, pointer))]
fn carrier_header(messages: i64, kind: &str, pointer: &str) -> String {
    core::carrier_header(messages, kind, pointer)
}

// ---- the module's private helpers ---------------------------------------------

/// `_heading_alternation()`.
#[pyfunction]
fn _heading_alternation() -> String {
    core::heading_alternation()
}

/// `_canonical_heading(found)`.
#[pyfunction]
fn _canonical_heading(found: &str) -> Option<&'static str> {
    core::canonical_heading(found)
}

/// `_strip_reasoning(text)`.
#[pyfunction]
fn _strip_reasoning(text: &str) -> String {
    core::strip_reasoning(text)
}

/// `_strip_fences(text)`.
#[pyfunction]
fn _strip_fences(text: &str) -> String {
    core::strip_fences(text)
}

/// `_unescape_json_fragment(fragment)`.
#[pyfunction]
fn _unescape_json_fragment(fragment: &str) -> String {
    core::unescape_json_fragment(fragment)
}

/// `_from_json(text)`.
#[pyfunction]
fn _from_json(text: &str) -> Option<(String, &'static str)> {
    core::from_json(text)
}

/// `_normalise(sentence)`.
#[pyfunction]
fn _normalise(sentence: &str) -> String {
    core::normalise(sentence)
}

/// `_scrub_echo(lines, sentences)`: the list it was given when there is no
/// sentence to look for, a new one otherwise.
#[pyfunction]
fn _scrub_echo<'py>(
    py: Python<'py>,
    lines: &Bound<'py, PyAny>,
    sentences: &Bound<'py, PyAny>,
) -> PyResult<(Py<PyAny>, i64)> {
    let sentences: Vec<String> = sentences
        .try_iter()?
        .map(|s| s?.extract::<String>())
        .collect::<PyResult<_>>()?;
    if sentences.is_empty() {
        return Ok((lines.clone().unbind(), 0));
    }
    let lines: Vec<String> = lines
        .try_iter()?
        .map(|s| s?.extract::<String>())
        .collect::<PyResult<_>>()?;
    let (kept, removed) = core::scrub_echo(lines, &sentences);
    Ok((PyList::new(py, kept)?.into_any().unbind(), removed))
}

/// `_sectionise(lines)`: the sections in the order they first appear.
#[pyfunction]
fn _sectionise<'py>(py: Python<'py>, lines: Vec<String>) -> PyResult<(Bound<'py, PyDict>, bool)> {
    let (sections, headed) = core::sectionise(lines);
    let out = PyDict::new(py);
    for (name, body) in sections {
        out.set_item(name, PyList::new(py, body)?)?;
    }
    Ok((out, headed))
}

/// `_cut_line(line, budget, rc)`.
#[pyfunction]
fn _cut_line(line: &str, budget: i64, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::cut_line(line, budget, &*snapshot_of(rc)?))
}

/// `_clamp_section(lines, budget, rc)`.
#[pyfunction]
fn _clamp_section<'py>(
    py: Python<'py>,
    lines: Vec<String>,
    budget: i64,
    rc: &Bound<'py, PyAny>,
) -> PyResult<(Bound<'py, PyList>, i64, bool)> {
    let (kept, spent, clamped) = core::clamp_section(&lines, budget, &*snapshot_of(rc)?);
    Ok((PyList::new(py, kept)?, spent, clamped))
}

/// `_allocate(sizes, budget)`: a name that is no section is the `KeyError`
/// of the pin's share table.
#[pyfunction]
fn _allocate<'py>(
    py: Python<'py>,
    sizes: &Bound<'py, PyDict>,
    budget: i64,
) -> PyResult<Bound<'py, PyDict>> {
    let mut read = Vec::with_capacity(sizes.len());
    for (name, size) in sizes.iter() {
        let text: String = name.extract()?;
        if text != core::NOTES_SECTION && !core::SECTIONS.iter().any(|(n, _)| *n == text) {
            return Err(pyo3::exceptions::PyKeyError::new_err(name.unbind()));
        }
        read.push((text, size.extract::<i64>()?));
    }
    let out = PyDict::new(py);
    for (name, granted) in core::allocate(&read, budget) {
        out.set_item(name, granted)?;
    }
    Ok(out)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add_class::<PyCarrier>()?;
    ns.add("NOTES_SECTION", core::NOTES_SECTION)?;
    let sections = core::SECTIONS
        .iter()
        .map(|(name, share)| {
            PyTuple::new(
                py,
                [
                    name.into_pyobject(py)?.into_any(),
                    share.into_pyobject(py)?.into_any(),
                ],
            )
        })
        .collect::<PyResult<Vec<_>>>()?;
    ns.add("SECTIONS", PyTuple::new(py, sections)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(read_carrier, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(summary_output_budget, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(request_max_tokens, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(instruction_sentences, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(carrier_header, &ns)?)?;
    let names = PyDict::new(py);
    for (name, _) in core::SECTIONS {
        names.set_item(name.to_lowercase(), name)?;
    }
    ns.add("_HEADING_NAMES", names)?;
    let re = py.import("re")?;
    let flag = |name: &str| re.getattr(name);
    ns.add(
        "_HEADING_RE",
        re.call_method1("compile", (core::heading_pattern(), flag("IGNORECASE")?))?,
    )?;
    ns.add(
        "_THINK_RE",
        re.call_method1(
            "compile",
            (
                core::THINK_PATTERN,
                flag("DOTALL")?.bitor(&flag("IGNORECASE")?)?,
            ),
        )?,
    )?;
    ns.add(
        "_FENCE_RE",
        re.call_method1("compile", (core::FENCE_PATTERN,))?,
    )?;
    ns.add(
        "_SUMMARY_KEY_RE",
        re.call_method1("compile", (core::SUMMARY_KEY_PATTERN, flag("DOTALL")?))?,
    )?;
    for function in [
        wrap_pyfunction!(_heading_alternation, &ns)?,
        wrap_pyfunction!(_canonical_heading, &ns)?,
        wrap_pyfunction!(_strip_reasoning, &ns)?,
        wrap_pyfunction!(_strip_fences, &ns)?,
        wrap_pyfunction!(_unescape_json_fragment, &ns)?,
        wrap_pyfunction!(_from_json, &ns)?,
        wrap_pyfunction!(_normalise, &ns)?,
        wrap_pyfunction!(_scrub_echo, &ns)?,
        wrap_pyfunction!(_sectionise, &ns)?,
        wrap_pyfunction!(_cut_line, &ns)?,
        wrap_pyfunction!(_clamp_section, &ns)?,
        wrap_pyfunction!(_allocate, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
