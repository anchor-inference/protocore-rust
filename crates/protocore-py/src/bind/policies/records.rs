// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.usage`, `usage_ledger`, `lanes` and `telemetry`: the
//! slotted dataclasses the host builds and mutates (`TokenUsage`,
//! `UsageRow`, `Lane`, `Span`) and the functions over them.
//!
//! The classes are the pin's mutable dataclasses made native
//! (`mutable_dataclass!`): every field is the Python object it was given.
//! `TokenUsage` is written out by hand: the one an engine hands out as its
//! `total_usage` holds no fields of its own but the crate engine's counters.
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

/// The eight counters of `TokenUsage`, in the dataclass's field order.
const USAGE_FIELDS: usize = 8;

/// Where a `TokenUsage`'s counters are.
enum UsageStore {
    /// The object's own: each field the Python object it was given.
    Free(Vec<Py<PyAny>>),
    /// An engine's `total_usage`: the crate engine's own counters, read and
    /// written in place, so `engine.total_usage.add(...)` is what the next
    /// snapshot and the next turn see. One store, no copy.
    Engine(protocore::runtime::query_engine::QueryEngine),
}

/// `TokenUsage` (`runtime/usage.py`): the pin's slotted, mutable dataclass.
///
/// A free instance holds its fields as the Python objects it was given. The
/// one an engine hands out as `engine.total_usage` is bound to that engine
/// ([`PyTokenUsage::bound`]): its counters are the crate engine's, so a
/// change through either is the other's. When the engine stops being its
/// owner (a re-arm, another object assigned) it is detached and keeps the
/// counts it had, as the reference's object would.
#[pyclass(name = "TokenUsage", module = "protocore.runtime.usage", subclass)]
pub(crate) struct PyTokenUsage {
    store: UsageStore,
}

/// The objects of a free usage's fields (an engine's counters are native).
impl crate::gc::Trace for UsageStore {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        match self {
            UsageStore::Free(values) => crate::gc::Trace::trace(values, visit),
            UsageStore::Engine(_) => Ok(()),
        }
    }
}

crate::gc::gc_class!(PyTokenUsage { traverse: [store] });

fn usage_counts(usage: &protocore::runtime::usage::TokenUsage) -> [i64; USAGE_FIELDS] {
    [
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_read_tokens,
        usage.cache_creation_tokens,
        usage.this_turn_input,
        usage.this_turn_output,
        usage.this_turn_cache_read,
        usage.this_turn_cache_creation,
    ]
}

fn usage_field(usage: &mut protocore::runtime::usage::TokenUsage, slot: usize) -> &mut i64 {
    match slot {
        0 => &mut usage.input_tokens,
        1 => &mut usage.output_tokens,
        2 => &mut usage.cache_read_tokens,
        3 => &mut usage.cache_creation_tokens,
        4 => &mut usage.this_turn_input,
        5 => &mut usage.this_turn_output,
        6 => &mut usage.this_turn_cache_read,
        _ => &mut usage.this_turn_cache_creation,
    }
}

/// A value an engine's counter cannot hold, said as the gap it is.
fn not_a_count(name: &str, value: &Bound<'_, PyAny>) -> PyErr {
    crate::surface::unbuilt::UnbuiltError::new_err(format!(
        "{USAGE}.TokenUsage.{name} = {} on an engine's total_usage is not built yet: the native \
         engine keeps its counters as integers",
        value
            .get_type()
            .name()
            .map(|n| n.to_string())
            .unwrap_or_default()
    ))
}

impl PyTokenUsage {
    pub(crate) fn spec() -> &'static crate::types::dataclass::DataclassSpec {
        crate::types::dataclass::spec(USAGE, "TokenUsage")
            .expect("the catalog declares protocore.runtime.usage.TokenUsage")
    }

    /// The object an engine hands out as its `total_usage`.
    pub(crate) fn bound(engine: protocore::runtime::query_engine::QueryEngine) -> Self {
        Self {
            store: UsageStore::Engine(engine),
        }
    }

    /// The engine this object is the `total_usage` of, if any.
    pub(crate) fn engine(&self) -> Option<&protocore::runtime::query_engine::QueryEngine> {
        match &self.store {
            UsageStore::Engine(engine) => Some(engine),
            UsageStore::Free(_) => None,
        }
    }

    /// Stop being an engine's `total_usage`, keeping the counts it has now.
    pub(crate) fn detach(&mut self, py: Python<'_>) -> PyResult<()> {
        let values = self.values(py)?;
        self.store = UsageStore::Free(values);
        Ok(())
    }

    /// Become `engine`'s `total_usage`: its counters (integers) are written
    /// into the engine's, and the engine's are this object's from now on.
    pub(crate) fn attach(
        &mut self,
        py: Python<'_>,
        engine: protocore::runtime::query_engine::QueryEngine,
    ) -> PyResult<()> {
        let names = Self::spec().fields;
        let mut usage = protocore::runtime::usage::TokenUsage::default();
        for (slot, value) in self.values(py)?.iter().enumerate() {
            let value = value.bind(py);
            if !value.is_instance_of::<pyo3::types::PyInt>() {
                return Err(not_a_count(names[slot].name, value));
            }
            *usage_field(&mut usage, slot) = crate::engine::slot_attrs::engine_count(
                &format!("total_usage.{}", names[slot].name),
                value,
            )?;
        }
        engine.with_state_host(|s| s.total_usage = usage);
        self.store = UsageStore::Engine(engine);
        Ok(())
    }

    /// The eight fields as Python objects.
    fn values(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        match &self.store {
            UsageStore::Free(values) => Ok(values.iter().map(|v| v.clone_ref(py)).collect()),
            UsageStore::Engine(engine) => usage_counts(&engine.total_usage())
                .into_iter()
                .map(|count| Ok(count.into_pyobject(py)?.into_any().unbind()))
                .collect(),
        }
    }

    fn get(&self, py: Python<'_>, slot: usize) -> PyResult<Py<PyAny>> {
        match &self.store {
            UsageStore::Free(values) => Ok(values[slot].clone_ref(py)),
            UsageStore::Engine(engine) => {
                let count = engine.with_state_host(|s| *usage_field(&mut s.total_usage, slot));
                Ok(count.into_pyobject(py)?.into_any().unbind())
            }
        }
    }

    fn set(&mut self, slot: usize, value: Bound<'_, PyAny>) -> PyResult<()> {
        match &mut self.store {
            UsageStore::Free(values) => {
                values[slot] = value.unbind();
                Ok(())
            }
            UsageStore::Engine(engine) => {
                let name = Self::spec().fields[slot].name;
                if !value.is_instance_of::<pyo3::types::PyInt>() {
                    return Err(not_a_count(name, &value));
                }
                let count = crate::engine::slot_attrs::engine_count(
                    &format!("total_usage.{name}"),
                    &value,
                )?;
                engine.with_state_host(|s| *usage_field(&mut s.total_usage, slot) = count);
                Ok(())
            }
        }
    }
}

macro_rules! usage_fields {
    ($(($slot:expr, $getter:ident, $setter:ident)),* $(,)?) => {
        #[pymethods]
        impl PyTokenUsage {
            $(
                #[getter]
                fn $getter(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                    self.get(py, $slot)
                }

                #[setter]
                fn $setter(&mut self, value: Bound<'_, PyAny>) -> PyResult<()> {
                    self.set($slot, value)
                }
            )*
        }
    };
}

usage_fields!(
    (0, input_tokens, set_input_tokens),
    (1, output_tokens, set_output_tokens),
    (2, cache_read_tokens, set_cache_read_tokens),
    (3, cache_creation_tokens, set_cache_creation_tokens),
    (4, this_turn_input, set_this_turn_input),
    (5, this_turn_output, set_this_turn_output),
    (6, this_turn_cache_read, set_this_turn_cache_read),
    (7, this_turn_cache_creation, set_this_turn_cache_creation),
);

#[pymethods]
impl PyTokenUsage {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn __new__(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        Ok(Self {
            store: UsageStore::Free(crate::types::dataclass::bind_init(
                py,
                Self::spec(),
                args,
                kwargs,
            )?),
        })
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        let names: Vec<&str> = Self::spec()
            .fields
            .iter()
            .filter(|f| f.init && !f.kw_only)
            .map(|f| f.name)
            .collect();
        Ok(PyTuple::new(py, names)?.unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        crate::types::dataclass::repr_of(py, Self::spec(), &self.values(py)?)
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: pyo3::pyclass::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !matches!(
            op,
            pyo3::pyclass::CompareOp::Eq | pyo3::pyclass::CompareOp::Ne
        ) || !other.get_type().is(slf.get_type())
        {
            return Ok(py.NotImplemented());
        }
        let Ok(other) = other.cast::<Self>() else {
            return Ok(py.NotImplemented());
        };
        let spec = Self::spec();
        let mine = crate::types::dataclass::compared(py, spec, &slf.borrow().values(py)?)?;
        let theirs = crate::types::dataclass::compared(py, spec, &other.borrow().values(py)?)?;
        let equal = mine.eq(theirs)?;
        let answer = if matches!(op, pyo3::pyclass::CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(pyo3::types::PyBool::new(py, answer)
            .to_owned()
            .into_any()
            .unbind())
    }

    // Unhashable, as a dataclass with `eq` and without `frozen`.
    #[classattr]
    fn __hash__(py: Python<'_>) -> Py<PyAny> {
        py.None()
    }

    /// Pickled and copied by field: a copy is a free object.
    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        let py = slf.py();
        let args = PyTuple::new(py, slf.borrow().values(py)?)?;
        Ok((slf.get_type().into_any(), args))
    }

    /// Fold counts into the cumulative and the this-turn counters.
    ///
    /// The four counts are keyword-only and default to 0; an explicit `None`
    /// is a value like any other (and fails the addition), so the keywords are
    /// read by name.
    #[pyo3(signature = (*args, **kwargs))]
    fn add(
        &mut self,
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        const NAMES: [&str; 4] = [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_creation_tokens",
        ];
        let empty = PyDict::new(py);
        let given = kwargs.unwrap_or(&empty);
        crate::types::interpreter::check_method_call(
            py,
            "TokenUsage.add",
            "self, *, input_tokens=None, output_tokens=None, cache_read_tokens=None, \
             cache_creation_tokens=None",
            args,
            kwargs,
        )?;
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
        for (slot, count) in (0..USAGE_FIELDS).zip(counts.iter().cycle()) {
            let sum = self.get(py, slot)?.bind(py).add(count)?;
            self.set(slot, sum)?;
        }
        Ok(())
    }

    /// Zero the four this-turn counters; the cumulative ones stay.
    fn reset_turn(&mut self, py: Python<'_>) -> PyResult<()> {
        for slot in 4..USAGE_FIELDS {
            self.set(slot, 0i64.into_pyobject(py)?.into_any())?;
        }
        Ok(())
    }

    fn this_turn_total<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.get(py, 4)?.bind(py).add(self.get(py, 5)?.bind(py))
    }

    /// Cache hit rate in [0, 1] for this turn: `cache_read / input`,
    /// clamped to 1 (`min(..., 1.0)`).
    fn this_turn_cache_hit_rate<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let read = self.get(py, 6)?.into_bound(py);
        let input = self.get(py, 4)?.into_bound(py);
        if input.le(0)? {
            return Ok(pyo3::types::PyFloat::new(py, 0.0).into_any());
        }
        let rate = read.div(input)?;
        let one = pyo3::types::PyFloat::new(py, 1.0).into_any();
        if one.lt(&rate)? { Ok(one) } else { Ok(rate) }
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        let values = self.values(py)?;
        for (slot, field) in Self::spec().fields.iter().enumerate() {
            keyword(&out, field.name, values[slot].clone_ref(py))?;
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
