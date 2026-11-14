// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.manifest_diff`: `ManifestDiff`,
//! `diff_request_manifests` and the module's helpers.
//!
//! The manifests are read through their own `model_dump_json` into the
//! crate's `RequestManifest`; which parts changed, where the stable history
//! ends and what the diff concludes are the crate's. Message bodies stay
//! Python objects - decoded by `json.loads` when they are text - and are
//! compared with Python's `!=`, as the reference compares them, so a host
//! that hands its own decoded objects gets the reference's answer.

use protocore::contracts::observability::RequestManifest;
use protocore::contracts::turn_context::VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY;
use protocore::runtime::manifest_diff::{
    ManifestDiff, OTHER_PARTS, PREFIX_ORDER, changed_parts, conclude, first_difference, part_words,
    stable_len, volatile_suffix,
};
use pyo3::exceptions::{PyKeyError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyInt, PyList, PyString, PyTuple};

use super::dataclass::{self, FieldDefault};
use crate::bind::leaves::{add_function, slotted_frozen_error};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.manifest_diff";
const FIELDS: &[&str] = &[
    "changed",
    "prefix_break",
    "first_changed_message",
    "history_known",
];

/// What changed from one request to the next.
#[pyclass(
    name = "ManifestDiff",
    module = "protocore.runtime.manifest_diff",
    frozen
)]
pub(crate) struct PyManifestDiff {
    changed: Py<PyAny>,
    prefix_break: Py<PyAny>,
    first_changed_message: Py<PyAny>,
    history_known: Py<PyAny>,
}

crate::gc::gc_class!(PyManifestDiff {
    traverse: [changed, prefix_break, first_changed_message, history_known]
});

impl PyManifestDiff {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                self.changed.bind(py),
                self.prefix_break.bind(py),
                self.first_changed_message.bind(py),
                self.history_known.bind(py),
            ],
        )
    }

    fn of(py: Python<'_>, diff: ManifestDiff) -> PyResult<Self> {
        Ok(Self {
            changed: PyTuple::new(py, diff.changed)?.into_any().unbind(),
            prefix_break: diff.prefix_break.into_pyobject(py)?.into_any().unbind(),
            first_changed_message: diff
                .first_changed_message
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            history_known: PyBool::new(py, diff.history_known)
                .to_owned()
                .into_any()
                .unbind(),
        })
    }
}

#[pymethods]
impl PyManifestDiff {
    #[new]
    fn new(
        changed: Py<PyAny>,
        prefix_break: Py<PyAny>,
        first_changed_message: Py<PyAny>,
        history_known: Py<PyAny>,
    ) -> Self {
        Self {
            changed,
            prefix_break,
            first_changed_message,
            history_known,
        }
    }

    #[getter]
    fn changed(&self, py: Python<'_>) -> Py<PyAny> {
        self.changed.clone_ref(py)
    }

    #[getter]
    fn prefix_break(&self, py: Python<'_>) -> Py<PyAny> {
        self.prefix_break.clone_ref(py)
    }

    #[getter]
    fn first_changed_message(&self, py: Python<'_>) -> Py<PyAny> {
        self.first_changed_message.clone_ref(py)
    }

    #[getter]
    fn history_known(&self, py: Python<'_>) -> Py<PyAny> {
        self.history_known.clone_ref(py)
    }

    /// One line for a log or a status view.
    fn describe(&self, py: Python<'_>) -> PyResult<String> {
        let prefix_break: Option<String> = self.prefix_break.bind(py).extract()?;
        if let Some(part) = prefix_break.as_deref()
            && part != "messages"
            && part_words(part).is_empty()
        {
            return Err(PyKeyError::new_err(part.to_string()));
        }
        let changed: Vec<String> = self
            .changed
            .bind(py)
            .try_iter()?
            .map(|part| part?.extract::<String>())
            .collect::<PyResult<_>>()?;
        let index = self.first_changed_message.bind(py);
        let diff = ManifestDiff {
            changed,
            prefix_break,
            first_changed_message: index.extract::<Option<i64>>().ok().flatten(),
            history_known: self.history_known.bind(py).is_truthy()?,
        };
        let mut line = diff.describe();
        if diff.prefix_break.as_deref() == Some("messages") && diff.first_changed_message.is_none()
        {
            // An index the crate cannot hold is named as Python names it.
            line = line.replacen("message None", &format!("message {}", index.str()?), 1);
        }
        Ok(line)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "ManifestDiff",
            name,
            FIELDS,
            false,
        ))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(py, "ManifestDiff", name, FIELDS, true))
    }

    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let equal = slf.get().fields(py)?.eq(other.get().fields(py)?)?;
        Ok(PyBool::new(py, equal).to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "ManifestDiff(changed={}, prefix_break={}, first_changed_message={}, history_known={})",
            self.changed.bind(py).repr()?,
            self.prefix_break.bind(py).repr()?,
            self.first_changed_message.bind(py).repr()?,
            self.history_known.bind(py).repr()?
        ))
    }

    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        Ok((slf.get_type().into_any(), slf.get().fields(slf.py())?))
    }
}

/// `_decode(bodies)`.
#[pyfunction]
fn _decode<'py>(
    py: Python<'py>,
    bodies: Option<&Bound<'py, PyAny>>,
) -> PyResult<Option<Bound<'py, PyList>>> {
    let Some(bodies) = bodies.filter(|b| !b.is_none()) else {
        return Ok(None);
    };
    if bodies.is_instance_of::<PyBytes>() || bodies.is_instance_of::<PyString>() {
        let decoded = py.import("json")?.call_method1("loads", (bodies,))?;
        if decoded.is_instance_of::<PyList>() {
            return Ok(Some(PyList::new(
                py,
                decoded.try_iter()?.collect::<PyResult<Vec<_>>>()?,
            )?));
        }
        return Ok(None);
    }
    Ok(Some(PyList::new(
        py,
        bodies.try_iter()?.collect::<PyResult<Vec<_>>>()?,
    )?))
}

/// `_inline(value)`.
#[pyfunction]
fn _inline<'py>(
    py: Python<'py>,
    value: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyList>>> {
    let inline = value.getattr("inline")?;
    if inline.is_none() {
        return Ok(None);
    }
    _decode(py, Some(&inline))
}

/// How many trailing messages the request declared volatile; 0 when unknown.
#[pyfunction]
fn _volatile_suffix<'py>(
    py: Python<'py>,
    manifest: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let zero = || Ok(0i64.into_pyobject(py)?.into_any());
    let inline = manifest.getattr("extra")?.getattr("inline")?;
    if inline.is_none() {
        return zero();
    }
    let extra = py.import("json")?.call_method1("loads", (inline,))?;
    let Ok(extra) = extra.cast::<PyDict>() else {
        return zero();
    };
    match extra.get_item(VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY)? {
        Some(count) if count.is_instance_of::<PyInt>() && count.gt(0)? => Ok(count),
        _ => zero(),
    }
}

/// The first index where ``previous`` stops being a prefix of ``current``.
#[pyfunction]
fn _first_difference(
    previous: &Bound<'_, PyAny>,
    current: &Bound<'_, PyAny>,
) -> PyResult<Option<usize>> {
    let (before, after) = (previous.len()?, current.len()?);
    first_difference(before, after, |index| {
        current.get_item(index)?.ne(previous.get_item(index)?)
    })
}

fn manifest_of(obj: &Bound<'_, PyAny>) -> PyResult<RequestManifest> {
    let text: String = obj.call_method0("model_dump_json")?.extract()?;
    serde_json::from_str(&text)
        .map_err(|error| PyValueError::new_err(format!("not a request manifest: {error}")))
}

/// Compare two manifests of consecutive requests.
#[pyfunction]
#[pyo3(signature = (previous, current, *, previous_messages = None, current_messages = None))]
fn diff_request_manifests<'py>(
    py: Python<'py>,
    previous: &Bound<'py, PyAny>,
    current: &Bound<'py, PyAny>,
    previous_messages: Option<&Bound<'py, PyAny>>,
    current_messages: Option<&Bound<'py, PyAny>>,
) -> PyResult<PyManifestDiff> {
    let (before_manifest, after_manifest) = (manifest_of(previous)?, manifest_of(current)?);
    let ordered = changed_parts(&before_manifest, &after_manifest);
    let side = |given: Option<&Bound<'py, PyAny>>, manifest: &Bound<'py, PyAny>| match given
        .filter(|g| !g.is_none())
    {
        Some(bodies) => _decode(py, Some(bodies)),
        None => _inline(py, &manifest.getattr("messages")?),
    };
    let before = side(previous_messages, previous)?;
    let after = side(current_messages, current)?;
    let history_known = before.is_some() && after.is_some();
    let mut first_changed = None;
    if ordered.iter().any(|part| part == "messages")
        && let (Some(before), Some(after)) = (&before, &after)
    {
        let suffix = |m: &RequestManifest| {
            volatile_suffix(m).map_err(|e| PyValueError::new_err(e.to_string()))
        };
        let stable_before = stable_len(before.len(), suffix(&before_manifest)?);
        let stable_after = stable_len(after.len(), suffix(&after_manifest)?);
        first_changed = first_difference(stable_before, stable_after, |index| {
            after.get_item(index)?.ne(before.get_item(index)?)
        })?;
    }
    PyManifestDiff::of(py, conclude(ordered, first_changed, history_known))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add("_PREFIX_ORDER", PyTuple::new(py, PREFIX_ORDER)?)?;
    ns.add("_OTHER_PARTS", PyTuple::new(py, OTHER_PARTS)?)?;
    let words = PyDict::new(py);
    for part in &PREFIX_ORDER {
        words.set_item(part, part_words(part))?;
    }
    ns.add("_PART_WORDS", words)?;
    let class = py.get_type::<PyManifestDiff>();
    dataclass::shape(
        py,
        &class,
        &[
            ("changed", "tuple[str, ...]", FieldDefault::None),
            ("prefix_break", "str | None", FieldDefault::None),
            ("first_changed_message", "int | None", FieldDefault::None),
            ("history_known", "bool", FieldDefault::None),
        ],
        true,
    )?;
    ns.add("ManifestDiff", class)?;
    for function in [
        wrap_pyfunction!(_decode, &ns)?,
        wrap_pyfunction!(_inline, &ns)?,
        wrap_pyfunction!(_volatile_suffix, &ns)?,
        wrap_pyfunction!(_first_difference, &ns)?,
        wrap_pyfunction!(diff_request_manifests, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
