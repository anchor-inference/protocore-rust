// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's private attributes of the terminal area as slots over the
//! crate's state (`crate::engine::slot_attrs`).
//!
//! * `_terminal_call_forced*`: the engine state's per-turn fields;
//! * `_soft_stop_cause` / `_soft_stop_stage`: the wind-down's slot;
//!   `_run_cause`: the engine state's `run_cause`;
//! * `_pre_terminal_self_verify_used` / `_self_verify_extra_turns_used`:
//!   the self-verify turn's slot (`query::terminal::SelfVerifyState`);
//! * `_pending_read*`: the read-back gate's slot;
//! * `_longfile_*`: the convergence driver's slot, and
//!   `_turns_since_last_byte_adding_mutation` / `_longfile_turn_added_bytes`
//!   of the engine state.
//!
//! A list or dict attribute reads as a new `list` / `dict` of the state (the
//! pin's tests read them; a write is an assignment). The two sets a caller
//! adds to in place (`engine._longfile_truncated_paths.add(p)`) read as a
//! live set ([`PyStateSet`]) whose `add` / `discard` write the state; it
//! compares equal to a `set` of the same strings. The three attributes the
//! pin's module sets with `setattr` only (`_longfile_roles_warned`,
//! `_longfile_force_next_tool`) are absent - `AttributeError` - until set;
//! a non-string hint reads back as `None`.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use protocore::contracts::outcome::RunCause;
use protocore::runtime::longfile_convergence::{ForceHint, LongfileState};
use protocore::runtime::pending_reads::PendingReadsState;
use protocore::runtime::query::dispatch::RoundState;
use protocore::runtime::query::terminal::SelfVerifyState;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::soft_stop::SoftStopState;
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyAttributeError, PyKeyError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySet, PyString};

use crate::bind::leaves::facade_attr;
use crate::engine::slot_attrs::{SlotAttr, register};

use super::common::model;

const AREA: &str = "terminal";

fn longfile<R>(engine: &QueryEngine, f: impl FnOnce(&mut LongfileState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

fn pending<R>(engine: &QueryEngine, f: impl FnOnce(&mut PendingReadsState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

fn soft<R>(engine: &QueryEngine, f: impl FnOnce(&mut SoftStopState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

fn round<R>(engine: &QueryEngine, f: impl FnOnce(&mut RoundState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

fn strings(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    value.try_iter()?.map(|item| item?.extract()).collect()
}

fn optional_string(value: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if value.is_none() {
        Ok(None)
    } else {
        value.extract().map(Some)
    }
}

/// Which set of the state a [`PyStateSet`] is.
#[derive(Clone, Copy)]
enum SetField {
    TruncatedPaths,
    Satisfied,
    Abandoned,
    MidChunked,
    CircuitBroken,
    BreakerNotified,
    RefusedCallIds,
}

impl SetField {
    fn read(self, engine: &QueryEngine) -> BTreeSet<String> {
        match self {
            SetField::TruncatedPaths => longfile(engine, |s| s.truncated_paths.clone()),
            SetField::Satisfied => pending(engine, |s| s.satisfied.clone()),
            SetField::Abandoned => pending(engine, |s| s.abandoned.clone()),
            SetField::MidChunked => round(engine, |s| s.mid_chunked_write_paths.clone()),
            SetField::CircuitBroken => engine.with_state_host(|s| s.circuit_broken_tools.clone()),
            SetField::BreakerNotified => {
                round(engine, |s| s.circuit_breaker_notified_tools.clone())
            }
            SetField::RefusedCallIds => engine.with_state_host(|s| s.refused_tool_call_ids.clone()),
        }
    }

    fn update(self, engine: &QueryEngine, f: impl FnOnce(&mut BTreeSet<String>)) {
        match self {
            SetField::TruncatedPaths => longfile(engine, |s| f(&mut s.truncated_paths)),
            SetField::Satisfied => pending(engine, |s| f(&mut s.satisfied)),
            SetField::Abandoned => pending(engine, |s| f(&mut s.abandoned)),
            SetField::MidChunked => round(engine, |s| f(&mut s.mid_chunked_write_paths)),
            SetField::CircuitBroken => engine.with_state_host(|s| f(&mut s.circuit_broken_tools)),
            SetField::BreakerNotified => {
                round(engine, |s| f(&mut s.circuit_breaker_notified_tools))
            }
            SetField::RefusedCallIds => engine.with_state_host(|s| f(&mut s.refused_tool_call_ids)),
        }
    }
}

/// A set of strings of the engine's state, read and written in place.
#[pyclass(frozen, module = "protocore._rs", name = "_EngineStateSet")]
pub(crate) struct PyStateSet {
    engine: QueryEngine,
    field: SetField,
}

impl PyStateSet {
    fn as_set<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PySet>> {
        PySet::new(py, self.field.read(&self.engine))
    }
}

#[pymethods]
impl PyStateSet {
    fn add(&self, item: String) {
        self.field.update(&self.engine, |set| {
            set.insert(item);
        });
    }

    fn discard(&self, item: String) {
        self.field.update(&self.engine, |set| {
            set.remove(&item);
        });
    }

    fn remove(&self, item: String) -> PyResult<()> {
        let mut found = false;
        self.field
            .update(&self.engine, |set| found = set.remove(&item));
        if found {
            Ok(())
        } else {
            Err(PyKeyError::new_err(item))
        }
    }

    fn update(&self, items: &Bound<'_, PyAny>) -> PyResult<()> {
        let items = strings(items)?;
        self.field.update(&self.engine, |set| set.extend(items));
        Ok(())
    }

    fn clear(&self) {
        self.field.update(&self.engine, BTreeSet::clear);
    }

    fn __contains__(&self, item: &Bound<'_, PyAny>) -> bool {
        item.extract::<String>()
            .is_ok_and(|item| self.field.read(&self.engine).contains(&item))
    }

    fn __len__(&self) -> usize {
        self.field.read(&self.engine).len()
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.as_set(py)?.as_any().try_iter()?.into_any())
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let mine = self.as_set(other.py())?;
        mine.eq(other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.as_set(py)?.repr()?.to_string())
    }

    /// The pin's attribute is a `set`, and so is this one to `isinstance`
    /// (which reads `__class__`): a host that asks `isinstance(x, set)`,
    /// or dispatches on it, takes the live set for one. `type(x)` stays the
    /// extension's class, as it must for the writes to reach the state.
    #[getter]
    fn __class__<'py>(&self, py: Python<'py>) -> Bound<'py, pyo3::types::PyType> {
        py.get_type::<PySet>()
    }

    /// A copy (`copy.copy`, pickle) is a plain `set` of the strings, as a
    /// copy of the pin's set is.
    fn __reduce__<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<(Bound<'py, PyAny>, (Bound<'py, PyList>,))> {
        let items = PyList::new(py, self.field.read(&self.engine))?;
        Ok((py.get_type::<PySet>().into_any(), (items,)))
    }

    fn copy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PySet>> {
        self.as_set(py)
    }

    fn pop(&self) -> PyResult<String> {
        let mut taken = None;
        self.field
            .update(&self.engine, |set| taken = set.pop_first());
        taken.ok_or_else(|| PyKeyError::new_err("pop from an empty set"))
    }

    /// The set operations, as a `set` answers them: a new plain `set`
    /// (`|`, `&`, `-`, `^` and their methods, either side), a comparison
    /// (`<=`, `<`, `>=`, `>`, `isdisjoint`, ...), or the state written
    /// (`|=`, `&=`, `-=`, `^=` and the `*_update` methods).
    #[pyo3(signature = (*others))]
    fn union<'py>(
        &self,
        py: Python<'py>,
        others: &Bound<'py, pyo3::types::PyTuple>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?.call_method1("union", others)
    }

    #[pyo3(signature = (*others))]
    fn intersection<'py>(
        &self,
        py: Python<'py>,
        others: &Bound<'py, pyo3::types::PyTuple>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?.call_method1("intersection", others)
    }

    #[pyo3(signature = (*others))]
    fn difference<'py>(
        &self,
        py: Python<'py>,
        others: &Bound<'py, pyo3::types::PyTuple>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?.call_method1("difference", others)
    }

    fn symmetric_difference<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?
            .call_method1("symmetric_difference", (other,))
    }

    fn issubset(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.as_set(py)?
            .call_method1("issubset", (other,))?
            .extract()
    }

    fn issuperset(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.as_set(py)?
            .call_method1("issuperset", (other,))?
            .extract()
    }

    fn isdisjoint(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.as_set(py)?
            .call_method1("isdisjoint", (other,))?
            .extract()
    }

    #[pyo3(signature = (*others))]
    fn intersection_update(
        &self,
        py: Python<'_>,
        others: &Bound<'_, pyo3::types::PyTuple>,
    ) -> PyResult<()> {
        let kept = strings(&self.as_set(py)?.call_method1("intersection", others)?)?;
        self.field
            .update(&self.engine, |set| *set = kept.into_iter().collect());
        Ok(())
    }

    #[pyo3(signature = (*others))]
    fn difference_update(
        &self,
        py: Python<'_>,
        others: &Bound<'_, pyo3::types::PyTuple>,
    ) -> PyResult<()> {
        let kept = strings(&self.as_set(py)?.call_method1("difference", others)?)?;
        self.field
            .update(&self.engine, |set| *set = kept.into_iter().collect());
        Ok(())
    }

    fn symmetric_difference_update(
        &self,
        py: Python<'_>,
        other: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let kept = strings(
            &self
                .as_set(py)?
                .call_method1("symmetric_difference", (other,))?,
        )?;
        self.field
            .update(&self.engine, |set| *set = kept.into_iter().collect());
        Ok(())
    }

    fn __or__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?.as_any().bitor(as_operand(other)?)
    }

    fn __ror__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        as_operand(other)?.bitor(self.as_set(py)?)
    }

    fn __and__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?.as_any().bitand(as_operand(other)?)
    }

    fn __rand__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        as_operand(other)?.bitand(self.as_set(py)?)
    }

    fn __sub__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?.as_any().sub(as_operand(other)?)
    }

    fn __rsub__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        as_operand(other)?.sub(self.as_set(py)?)
    }

    fn __xor__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.as_set(py)?.as_any().bitxor(as_operand(other)?)
    }

    fn __rxor__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        as_operand(other)?.bitxor(self.as_set(py)?)
    }

    fn __ior__(&self, other: &Bound<'_, PyAny>) -> PyResult<()> {
        let made = strings(
            &self
                .as_set(other.py())?
                .as_any()
                .bitor(as_operand(other)?)?,
        )?;
        self.field
            .update(&self.engine, |set| *set = made.into_iter().collect());
        Ok(())
    }

    fn __iand__(&self, other: &Bound<'_, PyAny>) -> PyResult<()> {
        let made = strings(
            &self
                .as_set(other.py())?
                .as_any()
                .bitand(as_operand(other)?)?,
        )?;
        self.field
            .update(&self.engine, |set| *set = made.into_iter().collect());
        Ok(())
    }

    fn __isub__(&self, other: &Bound<'_, PyAny>) -> PyResult<()> {
        let made = strings(&self.as_set(other.py())?.as_any().sub(as_operand(other)?)?)?;
        self.field
            .update(&self.engine, |set| *set = made.into_iter().collect());
        Ok(())
    }

    fn __ixor__(&self, other: &Bound<'_, PyAny>) -> PyResult<()> {
        let made = strings(
            &self
                .as_set(other.py())?
                .as_any()
                .bitxor(as_operand(other)?)?,
        )?;
        self.field
            .update(&self.engine, |set| *set = made.into_iter().collect());
        Ok(())
    }

    fn __le__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.as_set(py)?.as_any().le(as_operand(other)?)
    }

    fn __lt__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.as_set(py)?.as_any().lt(as_operand(other)?)
    }

    fn __ge__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.as_set(py)?.as_any().ge(as_operand(other)?)
    }

    fn __gt__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.as_set(py)?.as_any().gt(as_operand(other)?)
    }
}

/// The other side of a set operation: another live set as the plain `set`
/// it stands for, anything else as it is (a `set` refuses what is not one).
fn as_operand<'py>(other: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    match other.cast::<PyStateSet>() {
        Ok(live) => Ok(live.get().as_set(other.py())?.into_any()),
        Err(_) => Ok(other.clone()),
    }
}

fn live_set(engine: &QueryEngine, py: Python<'_>, field: SetField) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyStateSet {
            engine: engine.clone(),
            field,
        },
    )?
    .into_any())
}

macro_rules! slot {
    ($py:expr, $name:literal, $get:expr, $set:expr) => {{
        fn get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
            #[allow(
                clippy::redundant_closure_call,
                reason = "the slot's body, given inline"
            )]
            ($get)(engine, py)
        }
        fn set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
            #[allow(
                clippy::redundant_closure_call,
                reason = "the slot's body, given inline"
            )]
            ($set)(engine, value)
        }
        register(
            $py,
            SlotAttr {
                name: $name,
                area: AREA,
                get,
                set,
                del: None,
            },
        )?;
    }};
}

/// A slot whose deletion puts the attribute back where the pin has none.
macro_rules! absent_slot {
    ($py:expr, $name:literal, $get:expr, $set:expr, $del:expr) => {{
        fn get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
            #[allow(
                clippy::redundant_closure_call,
                reason = "the slot's body, given inline"
            )]
            ($get)(engine, py)
        }
        fn set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
            #[allow(
                clippy::redundant_closure_call,
                reason = "the slot's body, given inline"
            )]
            ($set)(engine, value)
        }
        fn del(engine: &QueryEngine) -> PyResult<()> {
            #[allow(
                clippy::redundant_closure_call,
                reason = "the slot's body, given inline"
            )]
            ($del)(engine)
        }
        register(
            $py,
            SlotAttr {
                name: $name,
                area: AREA,
                get,
                set,
                del: Some(del),
            },
        )?;
    }};
}

fn forced_terminal(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_terminal_call_forced",
        |e: &QueryEngine, py| e
            .with_state_host(|s| s.per_turn.terminal_call_forced)
            .into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = v.is_truthy()?;
            e.with_state_host(|s| s.per_turn.terminal_call_forced = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_terminal_call_forced_attempts",
        |e: &QueryEngine, py| e
            .with_state_host(|s| s.per_turn.terminal_call_forced_attempts)
            .into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v: i64 = v.extract()?;
            e.with_state_host(|s| s.per_turn.terminal_call_forced_attempts = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_terminal_call_forced_mode",
        |e: &QueryEngine, py| e
            .with_state_host(|s| s.per_turn.terminal_call_forced_mode.clone())
            .into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = optional_string(v)?;
            e.with_state_host(|s| s.per_turn.terminal_call_forced_mode = v);
            Ok(())
        }
    );
    Ok(())
}

fn soft_stop(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_soft_stop_cause",
        |e: &QueryEngine, py| soft(e, |s| s.cause.clone()).into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = optional_string(v)?;
            soft(e, |s| s.cause = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_soft_stop_stage",
        |e: &QueryEngine, py| soft(e, |s| s.stage.clone()).into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v: String = v.extract()?;
            soft(e, |s| s.stage = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_run_cause",
        |e: &QueryEngine, py: Python<'_>| {
            match e.with_state_host(|s| s.run_cause.clone()) {
                None => Ok(py.None()),
                Some(cause) => {
                    let json = protocore::json_utils::marker::to_string(&cause)
                        .map_err(|err| pyo3::exceptions::PyValueError::new_err(err.to_string()))?;
                    Ok(facade_attr(py, "protocore.contracts.outcome", "RunCause")?
                        .call_method1("model_validate_json", (json,))?
                        .unbind())
                }
            }
        },
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let cause: Option<RunCause> = if v.is_none() { None } else { Some(model(v)?) };
            e.with_state_host(|s| s.run_cause = cause);
            Ok(())
        }
    );
    Ok(())
}

fn pending_reads(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_pending_read_paths",
        |e: &QueryEngine, py| Ok(PyList::new(py, pending(e, |s| s.paths.clone()))?
            .into_any()
            .unbind()),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?;
            pending(e, |s| s.paths = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_pending_reads_satisfied",
        |e: &QueryEngine, py| live_set(e, py, SetField::Satisfied),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?.into_iter().collect();
            pending(e, |s| s.satisfied = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_pending_reads_abandoned",
        |e: &QueryEngine, py| live_set(e, py, SetField::Abandoned),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?.into_iter().collect();
            pending(e, |s| s.abandoned = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_pending_reads_forced_attempts",
        |e: &QueryEngine, py| pending(e, |s| s.forced_attempts).into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v: i64 = v.extract()?;
            pending(e, |s| s.forced_attempts = v);
            Ok(())
        }
    );
    Ok(())
}

macro_rules! longfile_scalar {
    ($py:expr, $name:literal, $field:ident, $ty:ty) => {
        slot!(
            $py,
            $name,
            |e: &QueryEngine, py| longfile(e, |s| s.$field.clone()).into_py_any(py),
            |e: &QueryEngine, v: &Bound<'_, PyAny>| {
                let v: $ty = v.extract()?;
                longfile(e, |s| s.$field = v);
                Ok(())
            }
        );
    };
}

macro_rules! longfile_flag {
    ($py:expr, $name:literal, $field:ident) => {
        slot!(
            $py,
            $name,
            |e: &QueryEngine, py| longfile(e, |s| s.$field).into_py_any(py),
            |e: &QueryEngine, v: &Bound<'_, PyAny>| {
                let v = v.is_truthy()?;
                longfile(e, |s| s.$field = v);
                Ok(())
            }
        );
    };
}

fn longfile_convergence(py: Python<'_>) -> PyResult<()> {
    longfile_scalar!(py, "_longfile_forced_appends", forced_appends, i64);
    longfile_scalar!(py, "_longfile_forced_finalizes", forced_finalizes, i64);
    longfile_scalar!(py, "_longfile_active_path", active_path, Option<String>);
    longfile_scalar!(py, "_longfile_active_file_bytes", active_file_bytes, i64);
    longfile_scalar!(py, "_longfile_active_file_lines", active_file_lines, i64);
    longfile_scalar!(py, "_longfile_mutation_deltas", mutation_deltas, Vec<i64>);
    longfile_scalar!(py, "_longfile_salvage_seq", salvage_seq, i64);
    longfile_flag!(
        py,
        "_longfile_last_mutation_truncated",
        last_mutation_truncated
    );
    longfile_flag!(py, "_longfile_finalized", finalized);
    longfile_flag!(py, "_longfile_voluntary_seal_used", voluntary_seal_used);
    slot!(
        py,
        "_longfile_truncated_paths",
        |e: &QueryEngine, py| live_set(e, py, SetField::TruncatedPaths),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?.into_iter().collect();
            longfile(e, |s| s.truncated_paths = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_longfile_appends_per_path",
        |e: &QueryEngine, py| {
            let dict = PyDict::new(py);
            for (path, count) in longfile(e, |s| s.appends_per_path.clone()) {
                dict.set_item(path, count)?;
            }
            Ok(dict.into_any().unbind())
        },
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let dict = v.cast::<PyDict>()?;
            let mut map = IndexMap::new();
            for (path, count) in dict.iter() {
                map.insert(path.extract::<String>()?, count.extract::<i64>()?);
            }
            longfile(e, |s| s.appends_per_path = map);
            Ok(())
        }
    );
    absent_slot!(
        py,
        "_longfile_roles_warned",
        |e: &QueryEngine, py: Python<'_>| {
            if longfile(e, |s| s.roles_warned) {
                true.into_py_any(py)
            } else {
                Err(PyAttributeError::new_err("_longfile_roles_warned"))
            }
        },
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = v.is_truthy()?;
            longfile(e, |s| s.roles_warned = v);
            Ok(())
        },
        |e: &QueryEngine| {
            longfile(e, |s| s.roles_warned = false);
            Ok(())
        }
    );
    absent_slot!(
        py,
        "_longfile_force_next_tool",
        |e: &QueryEngine, py: Python<'_>| match longfile(e, |s| s.force_next_tool.clone()) {
            ForceHint::Unset => Err(PyAttributeError::new_err("_longfile_force_next_tool")),
            ForceHint::Name(name) => name.into_py_any(py),
            ForceHint::Other => Ok(py.None()),
        },
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let hint = if v.is_none() {
                ForceHint::Unset
            } else if v.is_instance_of::<PyString>() {
                ForceHint::Name(v.extract()?)
            } else {
                ForceHint::Other
            };
            longfile(e, |s| s.force_next_tool = hint);
            Ok(())
        },
        |e: &QueryEngine| {
            longfile(e, |s| s.force_next_tool = ForceHint::Unset);
            Ok(())
        }
    );
    slot!(
        py,
        "_longfile_turn_added_bytes",
        |e: &QueryEngine, py| e
            .with_state_host(|s| s.longfile_turn_added_bytes)
            .into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = v.is_truthy()?;
            e.with_state_host(|s| s.longfile_turn_added_bytes = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_turns_since_last_byte_adding_mutation",
        |e: &QueryEngine, py| e
            .with_state_host(|s| s.turns_since_last_byte_adding_mutation)
            .into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v: i64 = v.extract()?;
            e.with_state_host(|s| s.turns_since_last_byte_adding_mutation = v);
            Ok(())
        }
    );
    Ok(())
}

fn self_verify<R>(engine: &QueryEngine, f: impl FnOnce(&mut SelfVerifyState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

fn self_verify_slots(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_pre_terminal_self_verify_used",
        |e: &QueryEngine, py| self_verify(e, |s| s.used).into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = v.is_truthy()?;
            self_verify(e, |s| s.used = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_self_verify_extra_turns_used",
        |e: &QueryEngine, py| self_verify(e, |s| s.extra_turns_used).into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v: i64 = v.extract()?;
            self_verify(e, |s| s.extra_turns_used = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_pre_dispatch_terminal_verify_used",
        |e: &QueryEngine, py| self_verify(e, |s| s.pre_dispatch_used).into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = v.is_truthy()?;
            self_verify(e, |s| s.pre_dispatch_used = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_terminal_candidate_reveto_used",
        |e: &QueryEngine, py| self_verify(e, |s| s.candidate_reveto_used).into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = v.is_truthy()?;
            self_verify(e, |s| s.candidate_reveto_used = v);
            Ok(())
        }
    );
    // `_terminal_candidate`: `None` or the preserved draft's dict (a copy:
    // the reference only ever assigns it whole).
    slot!(
        py,
        "_terminal_candidate",
        |e: &QueryEngine, py: Python<'_>| match self_verify(e, |s| s.candidate.clone()) {
            None => Ok(py.None()),
            Some(candidate) =>
                crate::types::pydantic::json_to_py(py, &serde_json::Value::Object(candidate),),
        },
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = if v.is_none() {
                None
            } else {
                match crate::types::pydantic::json_from_py(v)? {
                    serde_json::Value::Object(candidate) => Some(candidate),
                    _ => {
                        return Err(pyo3::exceptions::PyTypeError::new_err(
                            "_terminal_candidate is a dict or None",
                        ));
                    }
                }
            };
            self_verify(e, |s| s.candidate = v);
            Ok(())
        }
    );
    Ok(())
}

/// `_mid_chunked_write_paths` (`query_engine.py:1393`): the paths a chunked
/// write already began, a live set over the round's slot.
fn chunked_writes(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_mid_chunked_write_paths",
        |e: &QueryEngine, py| live_set(e, py, SetField::MidChunked),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?.into_iter().collect();
            round(e, |s| s.mid_chunked_write_paths = v);
            Ok(())
        }
    );
    Ok(())
}

/// `_live_thinking_enabled` (`query_engine.py:1550`): the live control's
/// thinking choice, the engine state's field the request reads through
/// `effective_thinking_enabled`. A value other than `None` is held as its
/// truth value.
fn live_thinking(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_live_thinking_enabled",
        |e: &QueryEngine, py| e
            .with_state_host(|s| s.live_thinking_enabled)
            .into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = if v.is_none() {
                None
            } else {
                Some(v.is_truthy()?)
            };
            e.with_state_host(|s| s.live_thinking_enabled = v);
            Ok(())
        }
    );
    Ok(())
}

/// `_circuit_broken_tools` (`query_engine.py:1651`): the tools the breaker
/// took off the surface, a live set over the engine state's field.
fn circuit_broken(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_circuit_broken_tools",
        |e: &QueryEngine, py| live_set(e, py, SetField::CircuitBroken),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?.into_iter().collect();
            e.with_state_host(|s| s.circuit_broken_tools = v);
            Ok(())
        }
    );
    Ok(())
}

/// `_circuit_breaker_trip_caps` (`query_engine.py:1666`): the streak length
/// that tripped the breaker for each tool, a live `dict[str, int]` over the
/// engine state's field (it iterates in the order of the names).
#[pyclass(frozen, module = "protocore._rs", name = "_EngineStateCaps")]
pub(crate) struct PyStateCaps {
    engine: QueryEngine,
}

impl PyStateCaps {
    fn read(&self) -> std::collections::BTreeMap<String, i64> {
        self.engine
            .with_state_host(|s| s.circuit_breaker_trip_caps.clone())
    }

    fn as_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let dict = PyDict::new(py);
        for (name, cap) in self.read() {
            dict.set_item(name, cap)?;
        }
        Ok(dict)
    }

    fn cap(value: &Bound<'_, PyAny>) -> PyResult<i64> {
        if value.is_instance_of::<pyo3::types::PyBool>() {
            return Err(pyo3::exceptions::PyTypeError::new_err("a bool, not an int"));
        }
        value.extract()
    }
}

#[pymethods]
impl PyStateCaps {
    fn __getitem__(&self, name: &str) -> PyResult<i64> {
        self.read()
            .get(name)
            .copied()
            .ok_or_else(|| PyKeyError::new_err(name.to_owned()))
    }

    fn __setitem__(&self, name: String, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let cap = Self::cap(value)?;
        self.engine
            .with_state_host(|s| s.circuit_breaker_trip_caps.insert(name, cap));
        Ok(())
    }

    fn __delitem__(&self, name: &str) -> PyResult<()> {
        match self
            .engine
            .with_state_host(|s| s.circuit_breaker_trip_caps.remove(name))
        {
            Some(_) => Ok(()),
            None => Err(PyKeyError::new_err(name.to_owned())),
        }
    }

    fn __contains__(&self, name: &Bound<'_, PyAny>) -> bool {
        name.extract::<String>()
            .is_ok_and(|name| self.read().contains_key(&name))
    }

    fn __len__(&self) -> usize {
        self.read().len()
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(PyList::new(py, self.read().into_keys())?
            .as_any()
            .try_iter()?
            .into_any())
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let mine = self.as_dict(other.py())?;
        match other.cast::<PyStateCaps>() {
            Ok(live) => mine.eq(live.get().as_dict(other.py())?),
            Err(_) => mine.eq(other),
        }
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.as_dict(py)?.repr()?.to_string())
    }

    /// `isinstance(x, dict)` is true of the pin's attribute; `type(x)` stays
    /// the extension's class, as the writes must reach the state.
    #[getter]
    fn __class__<'py>(&self, py: Python<'py>) -> Bound<'py, pyo3::types::PyType> {
        py.get_type::<PyDict>()
    }

    fn __reduce__<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<(Bound<'py, PyAny>, (Bound<'py, PyDict>,))> {
        Ok((py.get_type::<PyDict>().into_any(), (self.as_dict(py)?,)))
    }

    fn copy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        self.as_dict(py)
    }

    fn keys<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.as_dict(py)?.call_method0("keys")
    }

    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.as_dict(py)?.call_method0("values")
    }

    fn items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.as_dict(py)?.call_method0("items")
    }

    #[pyo3(signature = (name, default=None))]
    fn get(&self, py: Python<'_>, name: &str, default: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
        match self.read().get(name) {
            Some(cap) => cap.into_py_any(py),
            None => Ok(default.unwrap_or_else(|| py.None())),
        }
    }

    #[pyo3(signature = (name, *default))]
    fn pop(
        &self,
        py: Python<'_>,
        name: &str,
        default: &Bound<'_, pyo3::types::PyTuple>,
    ) -> PyResult<Py<PyAny>> {
        match self
            .engine
            .with_state_host(|s| s.circuit_breaker_trip_caps.remove(name))
        {
            Some(cap) => cap.into_py_any(py),
            None => match default.get_item(0) {
                Ok(default) => Ok(default.unbind()),
                Err(_) => Err(PyKeyError::new_err(name.to_owned())),
            },
        }
    }

    #[pyo3(signature = (name, default=None))]
    fn setdefault(
        &self,
        py: Python<'_>,
        name: String,
        default: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if let Some(cap) = self.read().get(&name) {
            return cap.into_py_any(py);
        }
        let Some(default) = default.filter(|d| !d.is_none()) else {
            return Err(pyo3::exceptions::PyTypeError::new_err("not an int"));
        };
        self.__setitem__(name, default)?;
        Ok(default.clone().unbind())
    }

    #[pyo3(signature = (other=None, **kwargs))]
    fn update(
        &self,
        py: Python<'_>,
        other: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let made = PyDict::new(py);
        if let Some(other) = other {
            let other = other
                .cast::<PyDict>()
                .map_err(|_| pyo3::exceptions::PyTypeError::new_err("not a dict"))?;
            made.update(other.as_mapping())?;
        }
        if let Some(kwargs) = kwargs {
            made.update(kwargs.as_mapping())?;
        }
        let mut pairs = Vec::new();
        for (name, value) in made.iter() {
            pairs.push((name.extract::<String>()?, Self::cap(&value)?));
        }
        self.engine
            .with_state_host(|s| s.circuit_breaker_trip_caps.extend(pairs));
        Ok(())
    }

    fn clear(&self) {
        self.engine
            .with_state_host(|s| s.circuit_breaker_trip_caps.clear());
    }
}

/// `_circuit_breaker_trip_caps` and the refused-call tally of the wind-down
/// (`query_engine.py:1666-1679`): `_refused_tool_call_ids`, a live set;
/// `_refused_calls_unreported`, the count not yet handed to the host.
fn refusal_tally(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_circuit_breaker_trip_caps",
        |e: &QueryEngine, py| Ok(Py::new(py, PyStateCaps { engine: e.clone() })?.into_any()),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let dict = v
                .cast::<PyDict>()
                .map_err(|_| pyo3::exceptions::PyTypeError::new_err("not a dict"))?;
            let mut caps = std::collections::BTreeMap::new();
            for (name, cap) in dict.iter() {
                caps.insert(name.extract::<String>()?, PyStateCaps::cap(&cap)?);
            }
            e.with_state_host(|s| s.circuit_breaker_trip_caps = caps);
            Ok(())
        }
    );
    slot!(
        py,
        "_refused_tool_call_ids",
        |e: &QueryEngine, py| live_set(e, py, SetField::RefusedCallIds),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?.into_iter().collect();
            e.with_state_host(|s| s.refused_tool_call_ids = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_refused_calls_unreported",
        |e: &QueryEngine, py: Python<'_>| e
            .with_state_host(|s| s.refused_calls_unreported)
            .into_py_any(py),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = crate::engine::slot_attrs::engine_count("_refused_calls_unreported", v)?;
            e.with_state_host(|s| s.refused_calls_unreported = v);
            Ok(())
        }
    );
    Ok(())
}

/// The repeated-error breaker's per-run state (`query_engine.py:1652-1653`),
/// the round slot's fields: `_circuit_breaker_notified_tools`, the
/// at-most-once latch, a live set; `_circuit_breaker_streak`, the in-flight
/// streak, `None` or a new `dict` of the state (a write is an assignment).
fn circuit_breaker(py: Python<'_>) -> PyResult<()> {
    slot!(
        py,
        "_circuit_breaker_notified_tools",
        |e: &QueryEngine, py| live_set(e, py, SetField::BreakerNotified),
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = strings(v)?.into_iter().collect();
            round(e, |s| s.circuit_breaker_notified_tools = v);
            Ok(())
        }
    );
    slot!(
        py,
        "_circuit_breaker_streak",
        |e: &QueryEngine, py: Python<'_>| -> PyResult<Py<PyAny>> {
            match round(e, |s| s.circuit_breaker_streak.clone()) {
                None => Ok(py.None()),
                Some(streak) => Ok(crate::types::pydantic::to_py(py, &streak)?.unbind()),
            }
        },
        |e: &QueryEngine, v: &Bound<'_, PyAny>| {
            let v = if v.is_none() {
                None
            } else {
                v.cast::<PyDict>()?;
                Some(crate::types::pydantic::depythonize::<
                    serde_json::Map<String, serde_json::Value>,
                >(v)?)
            };
            round(e, |s| s.circuit_breaker_streak = v);
            Ok(())
        }
    );
    Ok(())
}

pub(super) fn register_all(py: Python<'_>) -> PyResult<()> {
    chunked_writes(py)?;
    circuit_broken(py)?;
    circuit_breaker(py)?;
    refusal_tally(py)?;
    live_thinking(py)?;
    self_verify_slots(py)?;
    forced_terminal(py)?;
    soft_stop(py)?;
    pending_reads(py)?;
    longfile_convergence(py)?;
    Ok(())
}
