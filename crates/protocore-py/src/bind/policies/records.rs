// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.usage`, `usage_ledger`, `lanes` and `telemetry`: the
//! slotted dataclasses the host builds and mutates (`TokenUsage`,
//! `UsageRow`, `Lane`, `Span`) and the functions over them.
//!
//! The classes are the pin's mutable dataclasses made native
//! (`mutable_dataclass!`): every field is the Python object it was given.
//! The functions work on those objects the way the reference does (a lane is
//! changed in place and the same list or objects come back, a sum is a
//! Python sum), and ask the crate for what it decides: the refusals and
//! their texts, the span names, the label rule, the reviewer rule.

use protocore::runtime::lanes::{self as lane_rules, LaneError};
use protocore::runtime::telemetry as span_rules;
use protocore::runtime::usage_ledger as ledger_rules;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use crate::bind::contracts_core::dataclass::mutable_dataclass;
use crate::bind::leaves::add_function;
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const USAGE: &str = "protocore.runtime.usage";
const LEDGER: &str = "protocore.runtime.usage_ledger";
const LANES: &str = "protocore.runtime.lanes";
const TELEMETRY: &str = "protocore.runtime.telemetry";

mutable_dataclass!(
    PyTokenUsage, "TokenUsage", "protocore.runtime.usage", (slots);
    (0, input_tokens, set_input_tokens),
    (1, output_tokens, set_output_tokens),
    (2, cache_read_tokens, set_cache_read_tokens),
    (3, cache_creation_tokens, set_cache_creation_tokens),
    (4, this_turn_input, set_this_turn_input),
    (5, this_turn_output, set_this_turn_output),
    (6, this_turn_cache_read, set_this_turn_cache_read),
    (7, this_turn_cache_creation, set_this_turn_cache_creation),
);

mutable_dataclass!(
    PyUsageRow, "UsageRow", "protocore.runtime.usage_ledger", (slots);
    (0, seq, set_seq),
    (1, kind, set_kind),
    (2, run_id, set_run_id),
    (3, operation_id, set_operation_id),
    (4, input_tokens, set_input_tokens),
    (5, output_tokens, set_output_tokens),
    (6, success, set_success),
);

mutable_dataclass!(
    PyLane, "Lane", "protocore.runtime.lanes", (slots);
    (0, lane_id, set_lane_id),
    (1, cursor, set_cursor),
    (2, model, set_model),
    (3, toolset, set_toolset),
    (4, locked_by, set_locked_by),
    (5, diverged, set_diverged),
);

mutable_dataclass!(
    PySpan, "Span", "protocore.runtime.telemetry", (slots);
    (0, name, set_name),
    (1, attributes, set_attributes),
);

fn keyword(dict: &Bound<'_, PyDict>, key: &str, value: Py<PyAny>) -> PyResult<()> {
    dict.set_item(key, value)
}

// --- TokenUsage ---------------------------------------------------------------

#[pymethods]
impl PyTokenUsage {
    /// Fold counts into the cumulative and the this-turn counters.
    ///
    /// The four counts are keyword-only and default to 0; an explicit `None`
    /// is a value like any other (and fails the addition), so the keywords are
    /// read by name.
    #[pyo3(signature = (**kwargs))]
    fn add(&mut self, py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        const NAMES: [&str; 4] = [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_creation_tokens",
        ];
        let empty = PyDict::new(py);
        let given = kwargs.unwrap_or(&empty);
        for key in given.keys() {
            let name: String = key.extract()?;
            if !NAMES.contains(&name.as_str()) {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "TokenUsage.add() got an unexpected keyword argument '{name}'"
                )));
            }
        }
        let mut counts = Vec::with_capacity(4);
        for name in NAMES {
            counts.push(match given.get_item(name)? {
                Some(value) => value,
                None => 0i64.into_pyobject(py)?.into_any(),
            });
        }
        // `self.x += n` for the four cumulative counters, then the four of
        // this turn, in the reference's order; a failing add leaves the ones
        // before it added, as the statements do.
        for (slot, count) in (0..8).zip(counts.iter().cycle()) {
            let sum = self.values[slot].bind(py).add(count)?;
            self.values[slot] = sum.unbind();
        }
        Ok(())
    }

    /// Zero the four this-turn counters; the cumulative ones stay.
    fn reset_turn(&mut self, py: Python<'_>) {
        for slot in 4..8 {
            self.values[slot] = 0i64.into_pyobject(py).expect("an int").into_any().unbind();
        }
    }

    fn this_turn_total<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.values[4].bind(py).add(self.values[5].bind(py))
    }

    /// Cache hit rate in [0, 1] for this turn.
    fn this_turn_cache_hit_rate<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let total_input = self.values[4].bind(py).add(self.values[6].bind(py))?;
        if total_input.le(0)? {
            return Ok(pyo3::types::PyFloat::new(py, 0.0).into_any());
        }
        self.values[6].bind(py).div(total_input)
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (slot, field) in Self::spec().fields.iter().enumerate() {
            keyword(&out, field.name, self.values[slot].clone_ref(py))?;
        }
        Ok(out)
    }

    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        data: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let kwargs = PyDict::new(py);
        let int = py.get_type::<pyo3::types::PyInt>();
        for field in Self::spec().fields {
            let read = data.call_method1("get", (field.name, 0))?;
            kwargs.set_item(field.name, int.call1((read,))?)?;
        }
        cls.call((), Some(&kwargs))
    }
}

// --- usage ledger -------------------------------------------------------------

#[pymethods]
impl PyUsageRow {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (slot, field) in Self::spec().fields.iter().enumerate() {
            keyword(&out, field.name, self.values[slot].clone_ref(py))?;
        }
        Ok(out)
    }

    #[getter]
    fn total_tokens<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.values[4].bind(py).add(self.values[5].bind(py))
    }
}

/// The ledger with one more row, or the rows as they are while it is off.
#[pyfunction]
#[pyo3(signature = (rows, *, kind, run_id, input_tokens, output_tokens, success, rc, operation_id=None))]
#[allow(
    clippy::too_many_arguments,
    reason = "the keyword arguments of the reference's append_usage()"
)]
fn append_usage<'py>(
    py: Python<'py>,
    rows: &Bound<'py, PyAny>,
    kind: Py<PyAny>,
    run_id: Py<PyAny>,
    input_tokens: Py<PyAny>,
    output_tokens: Py<PyAny>,
    success: Py<PyAny>,
    rc: &Bound<'py, PyAny>,
    operation_id: Option<Py<PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let copy = PyList::new(py, rows.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
    if !snapshot_of(rc)?.usage_ledger_enabled {
        return Ok(copy);
    }
    let next = match copy.len() {
        0 => 1i64.into_pyobject(py)?.into_any(),
        n => copy.get_item(n - 1)?.getattr("seq")?.add(1)?,
    };
    let values = vec![
        next.unbind(),
        kind,
        run_id,
        operation_id.unwrap_or_else(|| py.None()),
        input_tokens,
        output_tokens,
        success,
    ];
    copy.append(Py::new(py, PyUsageRow::with_values(values))?)?;
    Ok(copy)
}

/// `sum(item.total_tokens for item in rows)`.
#[pyfunction]
fn session_total<'py>(py: Python<'py>, rows: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let mut total = 0i64.into_pyobject(py)?.into_any();
    for item in rows.try_iter()? {
        total = total.add(item?.getattr("total_tokens")?)?;
    }
    Ok(total)
}

/// The rows after `seq`.
#[pyfunction]
fn from_seq<'py>(
    py: Python<'py>,
    rows: &Bound<'py, PyAny>,
    seq: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let kept = PyList::empty(py);
    for item in rows.try_iter()? {
        let item = item?;
        if item.getattr("seq")?.gt(seq)? {
            kept.append(item)?;
        }
    }
    Ok(kept)
}

/// Refuse a ledger call while the ledger is off.
#[pyfunction]
fn refuse_ledger_when_disabled(enabled: &Bound<'_, PyAny>) -> PyResult<()> {
    ledger_rules::refuse_ledger_when_disabled(enabled.is_truthy()?)
        .map_err(|error| PyValueError::new_err(error.to_string()))
}

// --- lanes --------------------------------------------------------------------

#[pymethods]
impl PyLane {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (slot, field) in Self::spec().fields.iter().enumerate() {
            if field.name == "toolset" {
                let items = self.values[slot]
                    .bind(py)
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?;
                out.set_item(field.name, PyList::new(py, items)?)?;
            } else {
                keyword(&out, field.name, self.values[slot].clone_ref(py))?;
            }
        }
        Ok(out)
    }
}

fn lane_error(error: LaneError) -> PyErr {
    PyValueError::new_err(error.to_string())
}

fn is_main(item: &Bound<'_, PyAny>) -> PyResult<bool> {
    item.getattr("lane_id")?.eq(lane_rules::MAIN)
}

fn list_of<'py>(py: Python<'py>, items: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    PyList::new(py, items.try_iter()?.collect::<PyResult<Vec<_>>>()?)
}

fn new_lane(
    py: Python<'_>,
    lane_id: Py<PyAny>,
    cursor: Py<PyAny>,
    model: Py<PyAny>,
    toolset: Py<PyAny>,
) -> PyResult<Py<PyLane>> {
    Py::new(
        py,
        PyLane::with_values(vec![
            lane_id,
            cursor,
            model,
            toolset,
            py.None(),
            pyo3::types::PyBool::new(py, false)
                .to_owned()
                .into_any()
                .unbind(),
        ]),
    )
}

/// The lanes with `main` first, adding it when it is missing.
#[pyfunction]
#[pyo3(signature = (lanes, *, model=None, toolset=None))]
fn ensure_main<'py>(
    py: Python<'py>,
    lanes: &Bound<'py, PyAny>,
    model: Option<Py<PyAny>>,
    toolset: Option<Py<PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let current = list_of(py, lanes)?;
    for item in current.iter() {
        if is_main(&item)? {
            return Ok(current);
        }
    }
    let main = new_lane(
        py,
        lane_rules::MAIN.into_pyobject(py)?.into_any().unbind(),
        0i64.into_pyobject(py)?.into_any().unbind(),
        model.unwrap_or_else(|| "".into_pyobject(py).expect("a str").into_any().unbind()),
        toolset.unwrap_or_else(|| PyTuple::empty(py).into_any().unbind()),
    )?;
    current.insert(0, main)?;
    Ok(current)
}

/// Refuse a lane call while lanes are off.
#[pyfunction]
fn refuse_lanes_when_disabled(enabled: &Bound<'_, PyAny>) -> PyResult<()> {
    lane_rules::refuse_lanes_when_disabled(enabled.is_truthy()?).map_err(lane_error)
}

#[pyfunction]
#[pyo3(signature = (lanes, *, lane_id, cursor, model, toolset, rc))]
fn create_lane<'py>(
    py: Python<'py>,
    lanes: &Bound<'py, PyAny>,
    lane_id: Py<PyAny>,
    cursor: Py<PyAny>,
    model: Py<PyAny>,
    toolset: Py<PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let constants = snapshot_of(rc)?;
    lane_rules::refuse_lanes_when_disabled(constants.lanes_enabled).map_err(lane_error)?;
    let current = ensure_main(
        py,
        lanes,
        Some(model.clone_ref(py)),
        Some(toolset.clone_ref(py)),
    )?;
    for item in current.iter() {
        if item.getattr("lane_id")?.eq(lane_id.bind(py))? {
            return Err(lane_error(LaneError::Exists));
        }
    }
    if current.len() as i64 >= constants.lanes_max_per_session {
        return Err(lane_error(LaneError::Full));
    }
    current.append(new_lane(py, lane_id, cursor, model, toolset)?)?;
    Ok(current)
}

#[pyfunction]
fn acquire_lane<'py>(
    py: Python<'py>,
    lanes: &Bound<'py, PyAny>,
    lane_id: &Bound<'py, PyAny>,
    owner: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let out = PyList::empty(py);
    let mut found = false;
    for item in lanes.try_iter()? {
        let item = item?;
        if !item.getattr("lane_id")?.ne(lane_id)? {
            found = true;
            let holder = item.getattr("locked_by")?;
            if holder.is_truthy()? && holder.ne(owner)? {
                return Err(lane_error(LaneError::Locked));
            }
            item.setattr("locked_by", owner)?;
        }
        out.append(item)?;
    }
    if !found {
        return Err(lane_error(LaneError::Unknown));
    }
    Ok(out)
}

#[pyfunction]
fn release_lane<'py>(
    lanes: &Bound<'py, PyAny>,
    lane_id: &Bound<'py, PyAny>,
    owner: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    for item in lanes.try_iter()? {
        let item = item?;
        if item.getattr("lane_id")?.eq(lane_id)? && item.getattr("locked_by")?.eq(owner)? {
            item.setattr("locked_by", item.py().None())?;
        }
    }
    Ok(lanes.clone())
}

#[pyfunction]
fn mark_diverged<'py>(
    lanes: &Bound<'py, PyAny>,
    lane_id: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    for item in lanes.try_iter()? {
        let item = item?;
        if item.getattr("lane_id")?.eq(lane_id)? {
            item.setattr("diverged", true)?;
        }
    }
    Ok(lanes.clone())
}

/// A reviewer lane after diverge must not hold main's lock.
#[pyfunction]
fn reviewer_blocks_main(lanes: &Bound<'_, PyAny>) -> PyResult<bool> {
    let mut read = Vec::new();
    for item in lanes.try_iter()? {
        let item = item?;
        let holder = item.getattr("locked_by")?;
        let mut lane =
            lane_rules::Lane::new(&item.getattr("lane_id")?.extract::<String>()?, 0, "", &[]);
        // `locked_by` is read for its truth and its equality; a non-str
        // holder is compared by its text, which the reference's `==` does
        // for the str holders the lanes carry.
        lane.locked_by = if holder.is_none() {
            None
        } else {
            Some(holder.str()?.extract()?)
        };
        lane.diverged = item.getattr("diverged")?.is_truthy()?;
        read.push(lane);
    }
    Ok(lane_rules::reviewer_blocks_main(&read))
}

// --- telemetry ----------------------------------------------------------------

#[pymethods]
impl PySpan {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("name", self.values[0].clone_ref(py))?;
        let attributes = py.get_type::<PyDict>().call1((self.values[1].bind(py),))?;
        out.set_item("attributes", attributes)?;
        Ok(out)
    }
}

/// A span, or none while spans are off.
#[pyfunction]
#[pyo3(signature = (name, *, rc, **attributes))]
fn start_span(
    py: Python<'_>,
    name: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    attributes: Option<&Bound<'_, PyDict>>,
) -> PyResult<Option<Py<PySpan>>> {
    if !snapshot_of(rc)?.telemetry_spans_enabled {
        return Ok(None);
    }
    let known = match name.extract::<String>() {
        Ok(text) => span_rules::SPAN_NAMES.contains(&text.as_str()),
        Err(_) => false,
    };
    if !known {
        return Err(PyValueError::new_err(span_rules::UnknownSpan.to_string()));
    }
    let copy = match attributes {
        Some(given) => given.copy()?,
        None => PyDict::new(py),
    };
    Ok(Some(Py::new(
        py,
        PySpan::with_values(vec![name.clone().unbind(), copy.into_any().unbind()]),
    )?))
}

/// Mark the span as a recovery of `intent_id`; no span is none.
#[pyfunction]
#[pyo3(signature = (span, *, intent_id))]
fn mark_recovery<'py>(
    span: &Bound<'py, PyAny>,
    intent_id: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    if span.is_none() {
        return Ok(span.clone());
    }
    let attributes = span.getattr("attributes")?;
    attributes.set_item("recovery", true)?;
    attributes.set_item("intent_id", intent_id)?;
    Ok(span.clone())
}

#[pyfunction]
fn is_prometheus_safe_label(key: &Bound<'_, PyAny>) -> PyResult<bool> {
    match key.extract::<String>() {
        Ok(text) => Ok(span_rules::is_prometheus_safe_label(&text)),
        // A key that is no string is in none of the names.
        Err(_) => Ok(true),
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let usage = namespace::module(m, USAGE)?;
    usage.add_class::<PyTokenUsage>()?;

    let ledger = namespace::module(m, LEDGER)?;
    ledger.add_class::<PyUsageRow>()?;
    add_function(&ledger, LEDGER, wrap_pyfunction!(append_usage, &ledger)?)?;
    add_function(&ledger, LEDGER, wrap_pyfunction!(session_total, &ledger)?)?;
    add_function(&ledger, LEDGER, wrap_pyfunction!(from_seq, &ledger)?)?;
    add_function(
        &ledger,
        LEDGER,
        wrap_pyfunction!(refuse_ledger_when_disabled, &ledger)?,
    )?;

    let lanes = namespace::module(m, LANES)?;
    lanes.add("MAIN", lane_rules::MAIN)?;
    lanes.add_class::<PyLane>()?;
    add_function(&lanes, LANES, wrap_pyfunction!(ensure_main, &lanes)?)?;
    add_function(
        &lanes,
        LANES,
        wrap_pyfunction!(refuse_lanes_when_disabled, &lanes)?,
    )?;
    add_function(&lanes, LANES, wrap_pyfunction!(create_lane, &lanes)?)?;
    add_function(&lanes, LANES, wrap_pyfunction!(acquire_lane, &lanes)?)?;
    add_function(&lanes, LANES, wrap_pyfunction!(release_lane, &lanes)?)?;
    add_function(&lanes, LANES, wrap_pyfunction!(mark_diverged, &lanes)?)?;
    add_function(
        &lanes,
        LANES,
        wrap_pyfunction!(reviewer_blocks_main, &lanes)?,
    )?;

    let telemetry = namespace::module(m, TELEMETRY)?;
    telemetry.add("SPAN_NAMES", PyTuple::new(m.py(), span_rules::SPAN_NAMES)?)?;
    telemetry.add_class::<PySpan>()?;
    add_function(
        &telemetry,
        TELEMETRY,
        wrap_pyfunction!(start_span, &telemetry)?,
    )?;
    add_function(
        &telemetry,
        TELEMETRY,
        wrap_pyfunction!(mark_recovery, &telemetry)?,
    )?;
    add_function(
        &telemetry,
        TELEMETRY,
        wrap_pyfunction!(is_prometheus_safe_label, &telemetry)?,
    )?;
    Ok(())
}
