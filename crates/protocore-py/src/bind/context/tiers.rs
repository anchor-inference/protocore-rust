// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compaction tiers as coroutines of the host, and their state.
//!
//! `await run_tier2_summarisation(...)` is a native coroutine over the
//! bridge's trampoline (`rt::host_awaitable`): the tier runs on the runtime,
//! and every call it makes into the host's summariser, blob store, template
//! provider or request recorder goes through the compat adapters, in the
//! awaiting task. The arguments are read when the coroutine is first
//! stepped; the history list, the state and the ledger are written back
//! when the tier returns, the history in place (`history[:] = ...`) with the
//! caller's own objects for the messages the tier left alone.
//!
//! The result classes are the pin's dataclasses (`dataclass_python` in the
//! area's facade fragment); `CompactionState` is a native class whose
//! fields hold the Python objects assigned to them, as the slotted
//! dataclass does.

use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use futures::future::BoxFuture;
use pyo3::exceptions::{PyAttributeError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyBool, PyDict, PyFrozenSet, PyList, PySet, PyTuple};
use serde_json::Value;

use protocore::contracts::llm::{LLMObservabilityContext, LLMRequest};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::contracts::types::Message;
use protocore::exec::cancel::Detach;
use protocore::ports::drive::DriveScope;
use protocore::ports::llm::LlmProvider;
use protocore::ports::stores::BlobStore;
use protocore::ports::{CallCx, PortError, PortFuture, Ports};
use protocore::runtime::context::compaction::{
    self as cp, CompactionError, CompactionModel, CompactionState, CompactionStore, DeadlineFor,
    FloorOptions, FoldOptions, RequestRecorder, Tier1Options, Tier2Options,
};
use protocore::runtime::context::ledger::Ledger;
use protocore::runtime::query_engine::QueryEngine;

use super::ledger::PyLedger;
use super::models::{History, py_model, py_of};
use crate::bind::leaves::{add_function, facade_attr};
use crate::compat::detect;
use crate::compat::host::drive_of;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::host_error::port_error_from_py;
use crate::rt::py_clock::PyLoopTimer;
use crate::surface::namespace;
use crate::types::pydantic::{json_to_py, py_to_value};
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const COMPACTION: &str = "protocore.runtime.context.compaction";

const STATE_FIELDS: &[&str] = &[
    "retry_count",
    "reactive_retry_count",
    "summarised_turn_ids",
    "blob_refs_created",
    "failed_anchor_keys",
];

// ---- CompactionState ---------------------------------------------------------

/// Per-engine compaction state: counts retries, tracks summarised ids.
///
/// A state built in Python holds the objects assigned to its fields, as the
/// slotted dataclass does. The state `engine.compaction_state` answers is
/// the engine's own: it reads and writes the crate engine's state, and its
/// containers are views that change that state in place
/// (`engine.compaction_state.summarised_turn_ids.add(...)`), so there is one
/// state, the engine's, and no copy to keep in step.
#[pyclass(
    name = "CompactionState",
    module = "protocore.runtime.context.compaction"
)]
pub(crate) struct PyCompactionState {
    cell: StateCell,
}

/// The objects assigned to a free state's fields (an engine's state is
/// native).
impl crate::gc::Trace for StateCell {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        match self {
            StateCell::Values(values) => crate::gc::Trace::trace(values, visit),
            StateCell::Engine(_) => Ok(()),
        }
    }
}

crate::gc::gc_class!(PyCompactionState { traverse: [cell] });

/// Where a [`PyCompactionState`]'s fields live.
enum StateCell {
    /// The objects assigned to the fields.
    Values([Py<PyAny>; 5]),
    /// The crate engine's state.
    Engine(QueryEngine),
}

/// The field a view of an engine's state changes.
#[derive(Clone, Copy)]
enum ViewField {
    Ids,
    Refs,
    Failed,
}

impl ViewField {
    fn of(index: usize) -> Option<Self> {
        match index {
            2 => Some(Self::Ids),
            3 => Some(Self::Refs),
            4 => Some(Self::Failed),
            _ => None,
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Ids => "_EngineSummarisedIds",
            Self::Refs => "_EngineBlobRefs",
            Self::Failed => "_EngineFailedAnchors",
        }
    }
}

/// The view classes over an engine's compaction state: the abstract
/// collections of the standard library give them every method of a set, a
/// list and a dict over the few the state answers (`_view_op`).
fn view_classes(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyModule>> = pyo3::sync::PyOnceLock::new();
    let module = CELL.get_or_try_init(py, || -> PyResult<Py<PyModule>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file =
            std::ffi::CString::new(file).map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(PyModule::from_code(
            py,
            ENGINE_STATE_VIEWS,
            &file,
            c"protocore._rs._compaction_state_views",
        )?
        .unbind())
    })?;
    Ok(module.bind(py))
}

const ENGINE_STATE_VIEWS: &std::ffi::CStr = cr#"
import collections.abc as _abc


class _EngineSummarisedIds(_abc.MutableSet):
    """``summarised_turn_ids`` of an engine's compaction state, in place."""

    __slots__ = ("_state",)
    __hash__ = None

    def __init__(self, state):
        self._state = state

    def __contains__(self, item):
        return self._state._view_op("ids", "contains", item)

    def __iter__(self):
        return iter(self._state._view_op("ids", "items"))

    def __len__(self):
        return len(self._state._view_op("ids", "items"))

    def add(self, item):
        self._state._view_op("ids", "add", item)

    def discard(self, item):
        self._state._view_op("ids", "discard", item)

    def __repr__(self):
        return repr(set(self))

    # The pin's field is a `set`: so is this one to `isinstance` (which
    # reads `__class__`), every method of a `set` answers as one, and a copy
    # or a pickle is a plain `set`. `type(x)` stays this class, whose writes
    # reach the engine's state.
    @property
    def __class__(self):
        return set

    @classmethod
    def _from_iterable(cls, items):
        return set(items)

    # A `set`'s operators take sets only (`s | [x]` is a `TypeError`).
    def __or__(self, other):
        return set(self) | other if isinstance(other, (set, frozenset)) else NotImplemented

    def __ror__(self, other):
        return set(other) | set(self) if isinstance(other, (set, frozenset)) else NotImplemented

    def __and__(self, other):
        return set(self) & other if isinstance(other, (set, frozenset)) else NotImplemented

    def __rand__(self, other):
        return set(other) & set(self) if isinstance(other, (set, frozenset)) else NotImplemented

    def __sub__(self, other):
        return set(self) - other if isinstance(other, (set, frozenset)) else NotImplemented

    def __rsub__(self, other):
        return set(other) - set(self) if isinstance(other, (set, frozenset)) else NotImplemented

    def __xor__(self, other):
        return set(self) ^ other if isinstance(other, (set, frozenset)) else NotImplemented

    def __rxor__(self, other):
        return set(other) ^ set(self) if isinstance(other, (set, frozenset)) else NotImplemented

    def __ior__(self, other):
        if not isinstance(other, (set, frozenset)):
            return NotImplemented
        self.update(other)
        return self

    def __iand__(self, other):
        if not isinstance(other, (set, frozenset)):
            return NotImplemented
        self.intersection_update(other)
        return self

    def __isub__(self, other):
        if not isinstance(other, (set, frozenset)):
            return NotImplemented
        self.difference_update(other)
        return self

    def __ixor__(self, other):
        if not isinstance(other, (set, frozenset)):
            return NotImplemented
        self.symmetric_difference_update(other)
        return self

    def __reduce__(self):
        return (set, (list(self),))

    def copy(self):
        return set(self)

    def union(self, *others):
        return set(self).union(*others)

    def intersection(self, *others):
        return set(self).intersection(*others)

    def difference(self, *others):
        return set(self).difference(*others)

    def symmetric_difference(self, other):
        return set(self).symmetric_difference(other)

    def issubset(self, other):
        return set(self).issubset(other)

    def issuperset(self, other):
        return set(self).issuperset(other)

    def update(self, *others):
        for other in others:
            for item in other:
                self.add(item)

    def intersection_update(self, *others):
        kept = set(self).intersection(*others)
        for item in set(self) - kept:
            self.discard(item)

    def difference_update(self, *others):
        kept = set(self).difference(*others)
        for item in set(self) - kept:
            self.discard(item)

    def symmetric_difference_update(self, other):
        other = set(other)
        for item in other:
            if item in self:
                self.discard(item)
            else:
                self.add(item)


class _EngineBlobRefs(_abc.MutableSequence):
    """``blob_refs_created`` of an engine's compaction state, in place."""

    __slots__ = ("_state",)
    __hash__ = None

    def __init__(self, state):
        self._state = state

    def __getitem__(self, index):
        return self._state._view_op("refs", "items")[index]

    def __setitem__(self, index, value):
        items = self._state._view_op("refs", "items")
        items[index] = value
        self._state._view_op("refs", "replace", items)

    def __delitem__(self, index):
        items = self._state._view_op("refs", "items")
        del items[index]
        self._state._view_op("refs", "replace", items)

    def __len__(self):
        return len(self._state._view_op("refs", "items"))

    def insert(self, index, value):
        self._state._view_op("refs", "insert", index, value)

    def __eq__(self, other):
        if isinstance(other, list):
            return list(self) == list(other)
        return NotImplemented

    def __repr__(self):
        return repr(list(self))

    # The pin's field is a `list`: so is this one to `isinstance`, every
    # method and operator of a `list` answers as one, and a copy or a pickle
    # is a plain `list`. `type(x)` stays this class.
    @property
    def __class__(self):
        return list

    def __reduce__(self):
        return (list, (list(self),))

    def copy(self):
        return list(self)

    def sort(self, *, key=None, reverse=False):
        items = sorted(self, key=key, reverse=reverse)
        self._state._view_op("refs", "replace", items)

    def __add__(self, other):
        if not isinstance(other, list):
            return NotImplemented
        return list(self) + list(other)

    def __radd__(self, other):
        if not isinstance(other, list):
            return NotImplemented
        return list(other) + list(self)

    def __mul__(self, count):
        return list(self) * count

    __rmul__ = __mul__

    def __imul__(self, count):
        self._state._view_op("refs", "replace", list(self) * count)
        return self

    def __lt__(self, other):
        return list(self) < (list(other) if isinstance(other, list) else other)

    def __le__(self, other):
        return list(self) <= (list(other) if isinstance(other, list) else other)

    def __gt__(self, other):
        return list(self) > (list(other) if isinstance(other, list) else other)

    def __ge__(self, other):
        return list(self) >= (list(other) if isinstance(other, list) else other)


class _EngineFailedAnchors(_abc.MutableMapping):
    """``failed_anchor_keys`` of an engine's compaction state, in place."""

    __slots__ = ("_state",)
    __hash__ = None

    def __init__(self, state):
        self._state = state

    def __getitem__(self, key):
        return self._state._view_op("failed", "get", key)

    def __setitem__(self, key, value):
        self._state._view_op("failed", "set", key, value)

    def __delitem__(self, key):
        self._state._view_op("failed", "del", key)

    def __iter__(self):
        return iter([key for key, _ in self._state._view_op("failed", "items")])

    def __len__(self):
        return len(self._state._view_op("failed", "items"))

    def __repr__(self):
        return repr(dict(self))

    # The pin's field is a `dict`: so is this one to `isinstance`, every
    # method and operator of a `dict` answers as one, and a copy or a pickle
    # is a plain `dict`. `type(x)` stays this class.
    @property
    def __class__(self):
        return dict

    def __reduce__(self):
        return (dict, (dict(self),))

    def copy(self):
        return dict(self)

    def __reversed__(self):
        return reversed(list(self))

    def popitem(self):
        # A `dict` takes its last pair, not its first.
        keys = list(self)
        if not keys:
            raise KeyError("popitem(): dictionary is empty")
        key = keys[-1]
        value = self[key]
        del self[key]
        return key, value

    def __or__(self, other):
        if not isinstance(other, dict):
            return NotImplemented
        return dict(self) | dict(other)

    def __ror__(self, other):
        if not isinstance(other, dict):
            return NotImplemented
        return dict(other) | dict(self)

    def __ior__(self, other):
        self.update(other)
        return self
"#;

impl PyCompactionState {
    fn index(name: &str) -> Option<usize> {
        STATE_FIELDS.iter().position(|f| *f == name)
    }

    /// The state `engine.compaction_state` answers: the engine's own.
    pub(crate) fn of_engine(engine: QueryEngine) -> Self {
        Self {
            cell: StateCell::Engine(engine),
        }
    }

    /// The engine whose state this is, when it is one.
    pub(crate) fn engine(&self) -> Option<&QueryEngine> {
        match &self.cell {
            StateCell::Engine(engine) => Some(engine),
            StateCell::Values(_) => None,
        }
    }

    /// Make this object the engine's state: its values become the engine's
    /// and the object reads and writes them from now on, as the pin's
    /// engine holds the very object assigned to it.
    pub(crate) fn adopt_into(&mut self, py: Python<'_>, engine: &QueryEngine) -> PyResult<()> {
        let core = self.to_core(py)?;
        engine.with_state_host(|s| s.compaction_state = core);
        self.cell = StateCell::Engine(engine.clone());
        Ok(())
    }

    /// The crate's state read off the Python objects the fields hold, or
    /// the engine's.
    pub(crate) fn to_core(&self, py: Python<'_>) -> PyResult<CompactionState> {
        let values = match &self.cell {
            StateCell::Engine(engine) => {
                return Ok(engine.with_state_host(|s| s.compaction_state.clone()));
            }
            StateCell::Values(values) => values,
        };
        let mut state = CompactionState {
            retry_count: values[0].bind(py).extract()?,
            reactive_retry_count: values[1].bind(py).extract()?,
            ..CompactionState::default()
        };
        for id in values[2].bind(py).try_iter()? {
            state.summarised_turn_ids.insert(id?.extract()?);
        }
        for r in values[3].bind(py).try_iter()? {
            state.blob_refs_created.push(r?.extract()?);
        }
        let failed = values[4].bind(py).cast::<PyDict>()?.clone();
        for (k, v) in failed.iter() {
            state.failed_anchor_keys.insert(k.extract()?, v.extract()?);
        }
        Ok(state)
    }

    /// The field `index` as Python reads it.
    fn field(slf: &Bound<'_, Self>, index: usize) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let this = slf.borrow();
        match &this.cell {
            StateCell::Values(values) => Ok(values[index].clone_ref(py)),
            StateCell::Engine(engine) => match ViewField::of(index) {
                None => {
                    let count = engine.with_state_host(|s| {
                        if index == 0 {
                            s.compaction_state.retry_count
                        } else {
                            s.compaction_state.reactive_retry_count
                        }
                    });
                    Ok(count.into_pyobject(py)?.into_any().unbind())
                }
                Some(view) => Ok(view_classes(py)?
                    .getattr(view.class())?
                    .call1((slf,))?
                    .unbind()),
            },
        }
    }

    /// Assign the field `index`.
    fn set_field(&mut self, py: Python<'_>, index: usize, value: Py<PyAny>) -> PyResult<()> {
        match &mut self.cell {
            StateCell::Values(values) => {
                values[index] = value;
                Ok(())
            }
            StateCell::Engine(engine) => {
                let value = value.bind(py);
                match index {
                    0 | 1 => {
                        let name = if index == 0 {
                            "compaction_state.retry_count"
                        } else {
                            "compaction_state.reactive_retry_count"
                        };
                        let count = crate::engine::slot_attrs::engine_count(name, value)?;
                        engine.with_state_host(|s| {
                            if index == 0 {
                                s.compaction_state.retry_count = count;
                            } else {
                                s.compaction_state.reactive_retry_count = count;
                            }
                        });
                    }
                    2 => {
                        let mut ids = indexmap::IndexSet::new();
                        for id in value.try_iter()? {
                            ids.insert(id?.extract::<String>()?);
                        }
                        engine.with_state_host(|s| s.compaction_state.summarised_turn_ids = ids);
                    }
                    3 => {
                        let mut refs = Vec::new();
                        for r in value.try_iter()? {
                            refs.push(r?.extract::<String>()?);
                        }
                        engine.with_state_host(|s| s.compaction_state.blob_refs_created = refs);
                    }
                    _ => {
                        let mut failed = indexmap::IndexMap::new();
                        for (k, v) in value.cast::<PyDict>()?.iter() {
                            failed.insert(k.extract::<String>()?, v.extract::<i64>()?);
                        }
                        engine.with_state_host(|s| s.compaction_state.failed_anchor_keys = failed);
                    }
                }
                Ok(())
            }
        }
    }

    /// Add `ids` to the summarised turn ids, in place.
    fn add_ids(slf: &Bound<'_, Self>, ids: Vec<String>) -> PyResult<()> {
        let held = Self::field(slf, 2)?;
        let held = held.bind(slf.py());
        for id in ids {
            held.call_method1("add", (id,))?;
        }
        Ok(())
    }
}

#[pymethods]
impl PyCompactionState {
    #[new]
    #[pyo3(signature = (retry_count=None, reactive_retry_count=None, summarised_turn_ids=None, blob_refs_created=None, failed_anchor_keys=None))]
    fn new(
        py: Python<'_>,
        retry_count: Option<Py<PyAny>>,
        reactive_retry_count: Option<Py<PyAny>>,
        summarised_turn_ids: Option<Py<PyAny>>,
        blob_refs_created: Option<Py<PyAny>>,
        failed_anchor_keys: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let zero = || -> PyResult<Py<PyAny>> { Ok(0i64.into_pyobject(py)?.into_any().unbind()) };
        Ok(Self {
            cell: StateCell::Values([
                match retry_count {
                    Some(v) => v,
                    None => zero()?,
                },
                match reactive_retry_count {
                    Some(v) => v,
                    None => zero()?,
                },
                summarised_turn_ids.unwrap_or(PySet::empty(py)?.into_any().unbind()),
                blob_refs_created.unwrap_or(PyList::empty(py).into_any().unbind()),
                failed_anchor_keys.unwrap_or(PyDict::new(py).into_any().unbind()),
            ]),
        })
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, STATE_FIELDS)?.unbind())
    }

    /// The value of the field `name`, which the class's field descriptors
    /// read (`types::dataclass`): `CompactionState.retry_count` is the
    /// slot's descriptor, as on the pin's `slots=True` dataclass.
    fn __protocore_field__(slf: &Bound<'_, Self>, name: &str) -> PyResult<Py<PyAny>> {
        Self::__getattr__(slf, name)
    }

    fn __getattr__(slf: &Bound<'_, Self>, name: &str) -> PyResult<Py<PyAny>> {
        match Self::index(name) {
            Some(i) => Self::field(slf, i),
            None => Err(PyAttributeError::new_err(format!(
                "'CompactionState' object has no attribute '{name}'"
            ))),
        }
    }

    fn __setattr__(&mut self, py: Python<'_>, name: &str, value: Py<PyAny>) -> PyResult<()> {
        match Self::index(name) {
            Some(i) => self.set_field(py, i, value),
            None => Err(crate::types::interpreter::slots_setattr_error(
                py,
                "CompactionState",
                name,
                false,
            )),
        }
    }

    /// Clear both retry budgets.
    fn reset_retries(&mut self, py: Python<'_>) -> PyResult<()> {
        self.set_field(py, 0, 0i64.into_pyobject(py)?.into_any().unbind())?;
        self.set_field(py, 1, 0i64.into_pyobject(py)?.into_any().unbind())
    }

    /// One operation of a view over an engine's state (the view classes
    /// above): `field` is `ids`, `refs` or `failed`.
    #[pyo3(signature = (field, op, key=None, value=None))]
    fn _view_op(
        &self,
        py: Python<'_>,
        field: &str,
        op: &str,
        key: Option<&Bound<'_, PyAny>>,
        value: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let Some(engine) = self.engine() else {
            return Err(PyRuntimeError::new_err(
                "a view of a compaction state that is not an engine's",
            ));
        };
        let key =
            || key.ok_or_else(|| PyValueError::new_err(format!("{field}.{op} takes an argument")));
        let none = || py.None();
        match (field, op) {
            ("ids", "items") => {
                let ids: Vec<String> = engine.with_state_host(|s| {
                    s.compaction_state
                        .summarised_turn_ids
                        .iter()
                        .cloned()
                        .collect()
                });
                Ok(PyList::new(py, ids)?.into_any().unbind())
            }
            ("ids", "contains") => {
                // Only a string can be a summarised turn id; anything else
                // is not in the set, as a set of strings answers.
                let found = match key()?.extract::<String>() {
                    Ok(id) => engine
                        .with_state_host(|s| s.compaction_state.summarised_turn_ids.contains(&id)),
                    Err(_) => false,
                };
                Ok(PyBool::new(py, found).to_owned().into_any().unbind())
            }
            ("ids", "add") => {
                let id: String = key()?.extract()?;
                engine.with_state_host(|s| s.compaction_state.summarised_turn_ids.insert(id));
                Ok(none())
            }
            ("ids", "discard") => {
                if let Ok(id) = key()?.extract::<String>() {
                    engine.with_state_host(|s| {
                        s.compaction_state.summarised_turn_ids.shift_remove(&id)
                    });
                }
                Ok(none())
            }
            ("refs", "items") => {
                let refs = engine.with_state_host(|s| s.compaction_state.blob_refs_created.clone());
                Ok(PyList::new(py, refs)?.into_any().unbind())
            }
            ("refs", "replace") => {
                let mut refs = Vec::new();
                for r in key()?.try_iter()? {
                    refs.push(r?.extract::<String>()?);
                }
                engine.with_state_host(|s| s.compaction_state.blob_refs_created = refs);
                Ok(none())
            }
            ("refs", "insert") => {
                let index: isize = key()?.extract()?;
                let item: String = value
                    .ok_or_else(|| PyValueError::new_err("refs.insert takes a value"))?
                    .extract()?;
                engine.with_state_host(|s| {
                    let refs = &mut s.compaction_state.blob_refs_created;
                    // `list.insert`: a negative index counts from the end,
                    // and an index past either end is clamped to it.
                    let len = refs.len() as isize;
                    let at = if index < 0 {
                        (len + index).max(0)
                    } else {
                        index.min(len)
                    };
                    refs.insert(at as usize, item);
                });
                Ok(none())
            }
            ("failed", "items") => {
                let items: Vec<(String, i64)> = engine.with_state_host(|s| {
                    s.compaction_state
                        .failed_anchor_keys
                        .iter()
                        .map(|(k, v)| (k.clone(), *v))
                        .collect()
                });
                Ok(PyList::new(py, items)?.into_any().unbind())
            }
            ("failed", "get") => {
                let key = key()?;
                let found = match key.extract::<String>() {
                    Ok(k) => engine.with_state_host(|s| {
                        s.compaction_state.failed_anchor_keys.get(&k).copied()
                    }),
                    Err(_) => None,
                };
                match found {
                    Some(count) => Ok(count.into_pyobject(py)?.into_any().unbind()),
                    None => Err(pyo3::exceptions::PyKeyError::new_err(key.clone().unbind())),
                }
            }
            ("failed", "set") => {
                let k: String = key()?.extract()?;
                let v: i64 = value
                    .ok_or_else(|| PyValueError::new_err("failed.set takes a value"))?
                    .extract()?;
                engine.with_state_host(|s| s.compaction_state.failed_anchor_keys.insert(k, v));
                Ok(none())
            }
            ("failed", "del") => {
                let key = key()?;
                let removed = match key.extract::<String>() {
                    Ok(k) => engine.with_state_host(|s| {
                        s.compaction_state.failed_anchor_keys.shift_remove(&k)
                    }),
                    Err(_) => None,
                };
                match removed {
                    Some(_) => Ok(none()),
                    None => Err(pyo3::exceptions::PyKeyError::new_err(key.clone().unbind())),
                }
            }
            _ => Err(PyValueError::new_err(format!(
                "no view operation {field}.{op}"
            ))),
        }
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
        let fields = |state: &Bound<'_, Self>| -> PyResult<Vec<Py<PyAny>>> {
            (0..STATE_FIELDS.len())
                .map(|i| Self::field(state, i))
                .collect()
        };
        let mine = PyTuple::new(py, fields(slf)?)?;
        let theirs = PyTuple::new(py, fields(other)?)?;
        let equal = mine.eq(theirs)?;
        let answer = if matches!(op, CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    #[classattr]
    #[allow(non_upper_case_globals)]
    const __hash__: Option<Py<PyAny>> = None;

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let parts = STATE_FIELDS
            .iter()
            .enumerate()
            .map(|(i, name)| {
                Ok(format!(
                    "{name}={}",
                    Self::field(slf, i)?.bind(slf.py()).repr()?
                ))
            })
            .collect::<PyResult<Vec<_>>>()?;
        Ok(format!("CompactionState({})", parts.join(", ")))
    }
}

// ---- results -----------------------------------------------------------------

fn counts<'py>(
    py: Python<'py>,
    map: &indexmap::IndexMap<String, i64>,
) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    for (k, v) in map {
        out.set_item(k, v)?;
    }
    Ok(out)
}

fn result_class<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, COMPACTION, name)
}

enum Outcome {
    /// Tier 1 met a seed's masked form the model refuses: the history keeps
    /// what the re-mask replaced before it, and the model's error is raised.
    MaskedForm(cp::MaskedFormError),
    Tier1(cp::Tier1Result),
    Tier2(cp::Tier2Result),
    Tier3(cp::Tier3Result),
    Floor(cp::FloorResult),
}

impl Outcome {
    fn to_py(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        let class = match self {
            Outcome::MaskedForm(error) => return Err(masked_form_raise(py, error)),
            Outcome::Tier1(r) => {
                kwargs.set_item("tokens_freed", r.tokens_freed)?;
                kwargs.set_item("blob_refs_created", PyTuple::new(py, &r.blob_refs_created)?)?;
                kwargs.set_item("messages_modified", r.messages_modified)?;
                kwargs.set_item("masked_by_age", r.masked_by_age)?;
                "Tier1Result"
            }
            Outcome::Tier2(r) => {
                kwargs.set_item("turns_summarised", r.turns_summarised)?;
                kwargs.set_item("tokens_freed", r.tokens_freed)?;
                kwargs.set_item("units_attempted", r.units_attempted)?;
                kwargs.set_item("failures", counts(py, &r.failures)?)?;
                kwargs.set_item("recovered", counts(py, &r.recovered)?)?;
                "Tier2Result"
            }
            Outcome::Tier3(r) => {
                kwargs.set_item("spans_folded", r.spans_folded)?;
                kwargs.set_item("messages_folded", r.messages_folded)?;
                kwargs.set_item("tokens_freed", r.tokens_freed)?;
                kwargs.set_item("spans_attempted", r.spans_attempted)?;
                kwargs.set_item("failures", counts(py, &r.failures)?)?;
                "Tier3Result"
            }
            Outcome::Floor(r) => {
                kwargs.set_item("messages_dropped", r.messages_dropped)?;
                kwargs.set_item("tokens_freed", r.tokens_freed)?;
                kwargs.set_item("reached", r.reached)?;
                "FloorResult"
            }
        };
        Ok(result_class(py, class)?.call((), Some(&kwargs))?.unbind())
    }
}

/// How a tier's state goes back into the Python object.
enum StateWrite {
    None,
    /// Tier 2: new `summarised_turn_ids` and `failed_anchor_keys` objects.
    Replace(CompactionState),
    /// The fold: ids added to the set the state holds.
    AddIds(Vec<String>),
}

/// Everything a tier hands back, made Python objects on the loop's thread.
struct Done {
    history: Py<PyAny>,
    originals: Vec<(Arc<Message>, Py<PyAny>)>,
    view: Vec<Arc<Message>>,
    state: Option<Py<PyCompactionState>>,
    write: StateWrite,
    ledger: Option<(Py<PyLedger>, Ledger)>,
    outcome: Outcome,
}

impl IntoPy for Done {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let at: HashMap<*const Message, &Py<PyAny>> = self
            .originals
            .iter()
            .map(|(m, o)| (Arc::as_ptr(m), o))
            .collect();
        let items = self
            .view
            .iter()
            .map(|m| match at.get(&Arc::as_ptr(m)) {
                Some(obj) => Ok((*obj).clone_ref(py)),
                None => py_model(py, "protocore.contracts.types", "Message", m.as_ref()),
            })
            .collect::<PyResult<Vec<_>>>()?;
        let changed = self.view.len() != self.originals.len()
            || self
                .view
                .iter()
                .zip(&self.originals)
                .any(|(a, (b, _))| !Arc::ptr_eq(a, b));
        if changed {
            let slice = pyo3::types::PySlice::full(py);
            self.history
                .bind(py)
                .set_item(slice, PyList::new(py, items)?)?;
        }
        if let Some(state) = &self.state {
            let state = state.bind(py);
            match self.write {
                StateWrite::None => {}
                StateWrite::Replace(core) => {
                    let ids = PySet::new(py, &core.summarised_turn_ids)?;
                    let failed = counts(py, &core.failed_anchor_keys)?;
                    let mut state = state.borrow_mut();
                    state.set_field(py, 2, ids.into_any().unbind())?;
                    state.set_field(py, 4, failed.into_any().unbind())?;
                }
                StateWrite::AddIds(ids) => PyCompactionState::add_ids(state, ids)?,
            }
        }
        if let Some((obj, ledger)) = self.ledger {
            obj.bind(py).borrow_mut().inner = ledger;
        }
        self.outcome.to_py(py)
    }
}

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err("a compaction tier emits no events"))
}

/// Where the calls of a batch go when one of them raised: on the runtime,
/// to their end.
struct OnRuntime;

impl Detach for OnRuntime {
    fn detach(&self, work: BoxFuture<'static, ()>) {
        let _ = crate::rt::runtime::spawn(work);
    }
}

pub(crate) fn tier_error(error: CompactionError) -> TurnFailure {
    match error {
        CompactionError::Port(e) => match cp::MaskedFormError::of(&e).cloned() {
            Some(error) => TurnFailure::Raise(Box::new(move |py| masked_form_raise(py, &error))),
            None => TurnFailure::Port(e),
        },
        CompactionError::Value(message) => {
            TurnFailure::Raise(Box::new(move |_py| PyValueError::new_err(message)))
        }
        CompactionError::Pattern { message, .. } => {
            TurnFailure::Raise(Box::new(move |py| {
                match py
                    .import("re")
                    .and_then(|re| re.getattr("error"))
                    .and_then(|e| e.call1((message.clone(),)))
                {
                    Ok(error) => PyErr::from_value(error),
                    Err(error) => error,
                }
            }))
        }
        CompactionError::Exhausted(message) => TurnFailure::Raise(Box::new(move |py| {
            match facade_attr(py, COMPACTION, "CompactionExhaustedError")
                .and_then(|c| c.call1((message.clone(),)))
            {
                Ok(error) => PyErr::from_value(error),
                Err(error) => error,
            }
        })),
    }
}

/// A placeholder for the ports a tier never calls.
fn unused_ports(py: Python<'_>, llm: Arc<dyn LlmProvider>, blobs: Arc<dyn BlobStore>) -> Ports {
    let none = py.None().into_bound(py);
    Ports::new(
        llm,
        detect::tool_registry(&none),
        detect::event_stream(&none),
        detect::hook_manager(&none),
        detect::skill_store(&none),
        blobs,
    )
}

fn cx_of(drive: &Drive, ports: Ports, tenant: &str) -> CallCx {
    let scope: Arc<dyn DriveScope> = drive.clone();
    CallCx::new(
        scope,
        Arc::new(ArcSwap::from_pointee(ports)),
        drive.id(),
        "",
        tenant,
    )
}

/// The host's `record_request` as the crate's recorder.
fn recorder(callable: Arc<Py<PyAny>>) -> RequestRecorder {
    Arc::new(
        move |cx: &CallCx, request: LLMRequest| -> PortFuture<'static, ()> {
            let Some(drive) = drive_of(cx) else {
                return protocore::ports::ready(Err(PortError::exception(
                    [
                        "builtins.RuntimeError",
                        "builtins.Exception",
                        "builtins.BaseException",
                    ],
                    "record_request is awaited only in a drive of the binding",
                )));
            };
            let callable = callable.clone();
            Box::pin(drive.inline(
                move |py| {
                    let request = py_model(py, "protocore.contracts.llm", "LLMRequest", &request)?;
                    Ok(callable.bind(py).call1((request,))?.unbind())
                },
                |_py, _value| Ok(()),
            ))
        },
    )
}

/// `compaction_llm.deadline_for(seconds)`, a sync call into the host.
fn deadline_for(method: Arc<Py<PyAny>>, drive: Drive) -> DeadlineFor {
    Arc::new(move |seconds: f64| {
        let method = method.clone();
        drive.inline_blocking(
            move |py| Ok(method.bind(py).call1((seconds,))?.unbind()),
            |py, value| {
                py.import("builtins")
                    .and_then(|b| b.getattr("float"))
                    .and_then(|float| float.call1((value,)))
                    .and_then(|v| v.extract::<f64>())
                    .map_err(|e| port_error_from_py(py, e))
            },
        )
    })
}

// ---- the coroutine body ------------------------------------------------------

/// The keyword arguments of a tier, as the host passed them.
struct Args {
    history: Py<PyAny>,
    rc: Py<PyAny>,
    llm: Option<Py<PyAny>>,
    state: Option<Py<PyCompactionState>>,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
    ledger: Option<Py<PyLedger>>,
    roles: ToolRoleMap,
    model_name: String,
    observability: Option<Py<PyAny>>,
    record_request: Option<Py<PyAny>>,
    prompts: Option<Py<PyAny>>,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    free_target_tokens: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
    retry_failed_units: bool,
    truncation_threshold_tokens: i64,
    mask_by_age: bool,
}

#[derive(Clone, Copy)]
enum Tier {
    One,
    Two,
    Fold,
    Floor,
}

/// What `admit` read, for the runtime.
struct Read {
    originals: Vec<(Arc<Message>, Py<PyAny>)>,
    /// The names a replaced `tool_names_by_call_id` gave (tier 1).
    names: Option<HashMap<String, String>>,
    rc: Arc<LoopConstants>,
    state: CompactionState,
    ledger: Option<Ledger>,
    llm: Arc<dyn LlmProvider>,
    deadline: Option<Arc<Py<PyAny>>>,
    recorder: Option<Arc<Py<PyAny>>>,
    ports: Ports,
    blobs: Option<Arc<dyn BlobStore>>,
    observability: Option<LLMObservabilityContext>,
    prompts: Option<Arc<dyn protocore::ports::prompts::PromptTemplateProvider>>,
}

struct TierCall {
    tier: Tier,
    args: Args,
    read: Option<Read>,
}

impl TurnBody for TierCall {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let a = &self.args;
        let history = History::read(a.history.bind(py))?;
        let originals = history
            .messages
            .iter()
            .cloned()
            .zip(history.objects.iter().map(|o| o.clone().unbind()))
            .collect();
        let state = match &a.state {
            Some(s) => s.bind(py).borrow().to_core(py)?,
            None => CompactionState::default(),
        };
        let observability = match &a.observability {
            Some(o) if !o.bind(py).is_none() => Some(
                serde_json::from_value(py_dump(o.bind(py))?)
                    .map_err(|e| PyValueError::new_err(e.to_string()))?,
            ),
            _ => None,
        };
        let none = py.None().into_bound(py);
        let llm_obj = a.llm.as_ref().map(|o| o.bind(py).clone());
        let llm = detect::llm_provider(llm_obj.as_ref().unwrap_or(&none));
        let deadline = match &llm_obj {
            Some(obj) => match obj.getattr("deadline_for") {
                Ok(method) if method.is_callable() => Some(Arc::new(method.unbind())),
                _ => None,
            },
            None => None,
        };
        let blobs = a
            .blob_store
            .as_ref()
            .filter(|b| !b.bind(py).is_none())
            .map(|b| detect::blob_store(b.bind(py)));
        let names = if matches!(self.tier, Tier::One) {
            super::replaced_tool_names(py, super::COMPACTION, a.history.bind(py))?
        } else {
            None
        };
        self.read = Some(Read {
            originals,
            names,
            rc: snapshot_of(a.rc.bind(py))?,
            state,
            ledger: a.ledger.as_ref().map(|l| l.bind(py).borrow().inner.clone()),
            llm: llm.clone(),
            deadline,
            recorder: a
                .record_request
                .as_ref()
                .filter(|r| !r.bind(py).is_none())
                .map(|r| Arc::new(r.clone_ref(py))),
            ports: unused_ports(
                py,
                llm,
                blobs
                    .clone()
                    .unwrap_or_else(|| detect::blob_store(&py.None().into_bound(py))),
            ),
            blobs,
            observability,
            prompts: a
                .prompts
                .as_ref()
                .filter(|p| !p.bind(py).is_none())
                .map(|p| detect::prompt_provider(p.bind(py)).0),
        });
        Ok(())
    }

    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let TierCall { tier, args, read } = *self;
        // Everything of the host was read in `admit`, on the loop's thread.
        let read = read.expect("admitted");
        Box::pin(async move {
            let ports = read.ports.clone();
            let cx = cx_of(&drive, ports, &args.tenant_id);
            let store = CompactionStore {
                blob_store: read.blobs.clone(),
                tenant_id: args.tenant_id.clone(),
            };
            let model = CompactionModel {
                llm: read.llm.clone(),
                deadline_for: read
                    .deadline
                    .clone()
                    .map(|m| deadline_for(m, drive.clone())),
                model_name: args.model_name.clone(),
                observability: read.observability.clone(),
                record_request: read.recorder.clone().map(recorder),
                prompts: read.prompts.clone(),
                timer: Arc::new(PyLoopTimer::new(drive.clone())),
                detach: Arc::new(OnRuntime),
            };
            let mut history: Vec<Arc<Message>> =
                read.originals.iter().map(|(m, _)| m.clone()).collect();
            let mut state = read.state.clone();
            let mut ledger = read.ledger.clone();
            let rc = read.rc.clone();
            let (outcome, write) = match tier {
                Tier::One => {
                    let blobs = read.blobs.clone().expect("tier 1 takes a blob store");
                    let r = cp::run_tier1_named(
                        &cx,
                        &mut history,
                        blobs.as_ref(),
                        &args.tenant_id,
                        &rc,
                        args.truncation_threshold_tokens,
                        &Tier1Options {
                            keep_recent_turns: args.keep_recent_turns,
                            protect_tail_from_index: args.protect_tail_from_index,
                            mask_by_age: args.mask_by_age,
                            free_target_tokens: args.free_target_tokens,
                        },
                        ledger.as_mut(),
                        read.names.clone(),
                    )
                    .await;
                    match r {
                        Ok(r) => (Outcome::Tier1(r), StateWrite::None),
                        // The pin's re-mask rewrites the list in place before
                        // the model raises: the history goes back as it is.
                        Err(CompactionError::Port(error))
                            if cp::MaskedFormError::of(&error).is_some() =>
                        {
                            let masked = cp::MaskedFormError::of(&error).cloned().expect("checked");
                            (Outcome::MaskedForm(masked), StateWrite::None)
                        }
                        Err(error) => return Err(tier_error(error)),
                    }
                }
                Tier::Two => {
                    let r = cp::run_tier2_summarisation(
                        &cx,
                        &mut history,
                        &model,
                        &mut state,
                        &rc,
                        &Tier2Options {
                            keep_recent_turns: args.keep_recent_turns,
                            protect_tail_from_index: args.protect_tail_from_index,
                            free_target_tokens: args.free_target_tokens,
                            compact_seeded_history: args.compact_seeded_history,
                            seeds_first_keep_turns: args.seeds_first_keep_turns,
                            seeded_answers_budget_tokens: args.seeded_answers_budget_tokens,
                            retry_failed_units: args.retry_failed_units,
                        },
                        &store,
                        ledger.as_mut(),
                        &args.roles,
                    )
                    .await
                    .map_err(tier_error)?;
                    (Outcome::Tier2(r), StateWrite::Replace(state.clone()))
                }
                Tier::Fold => {
                    let before = state.summarised_turn_ids.clone();
                    let r = cp::run_tier3_fold(
                        &cx,
                        &mut history,
                        &model,
                        &mut state,
                        &rc,
                        &FoldOptions {
                            keep_recent_turns: args.keep_recent_turns,
                            protect_tail_from_index: args.protect_tail_from_index,
                            compact_seeded_history: args.compact_seeded_history,
                            seeds_first_keep_turns: args.seeds_first_keep_turns,
                        },
                        &store,
                        ledger.as_mut(),
                        &args.roles,
                    )
                    .await
                    .map_err(tier_error)?;
                    let added = state
                        .summarised_turn_ids
                        .iter()
                        .filter(|id| !before.contains(*id))
                        .cloned()
                        .collect();
                    (Outcome::Tier3(r), StateWrite::AddIds(added))
                }
                Tier::Floor => {
                    let r = cp::run_floor(
                        &cx,
                        &mut history,
                        &rc,
                        args.free_target_tokens.unwrap_or(0),
                        &FloorOptions {
                            keep_recent_turns: args.keep_recent_turns,
                            protect_tail_from_index: args.protect_tail_from_index,
                            compact_seeded_history: args.compact_seeded_history,
                            seeds_first_keep_turns: args.seeds_first_keep_turns,
                            seeded_answers_budget_tokens: args.seeded_answers_budget_tokens,
                        },
                        ledger.as_mut(),
                        &args.roles,
                        &store,
                    )
                    .await
                    .map_err(tier_error)?;
                    (Outcome::Floor(r), StateWrite::None)
                }
            };
            Ok(Some(Box::new(Done {
                history: args.history,
                originals: read.originals,
                view: history,
                state: args.state,
                write,
                ledger: args.ledger.zip(ledger),
                outcome,
            }) as Box<dyn IntoPy>))
        })
    }
}

fn py_dump(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    let kwargs = PyDict::new(obj.py());
    kwargs.set_item("mode", "json")?;
    py_to_value(&obj.call_method("model_dump", (), Some(&kwargs))?)
}

fn awaitable(py: Python<'_>, tier: Tier, args: Args) -> PyResult<Py<PyAny>> {
    Ok(host_awaitable(
        py,
        Box::new(TierCall {
            tier,
            args,
            read: None,
        }),
    )?
    .into_any())
}

fn roles(roles: Option<PyRef<'_, PyToolRoleMap>>) -> ToolRoleMap {
    roles.map(|r| r.inner.clone()).unwrap_or_default()
}

fn defaults(history: Py<PyAny>, rc: Py<PyAny>) -> Args {
    Args {
        history,
        rc,
        llm: None,
        state: None,
        blob_store: None,
        tenant_id: String::new(),
        ledger: None,
        roles: ToolRoleMap::default(),
        model_name: String::new(),
        observability: None,
        record_request: None,
        prompts: None,
        keep_recent_turns: None,
        protect_tail_from_index: None,
        free_target_tokens: None,
        compact_seeded_history: false,
        seeds_first_keep_turns: None,
        seeded_answers_budget_tokens: None,
        retry_failed_units: false,
        truncation_threshold_tokens: 0,
        mask_by_age: false,
    }
}

/// `await run_tier1_truncation(history, blob_store, tenant_id, rc, truncation_threshold_tokens, ...)`.
#[pyfunction]
#[pyo3(signature = (history, blob_store, tenant_id, rc, truncation_threshold_tokens, *, keep_recent_turns=None, protect_tail_from_index=None, mask_by_age=false, free_target_tokens=None, ledger=None))]
#[allow(clippy::too_many_arguments)]
fn run_tier1_truncation(
    py: Python<'_>,
    history: Py<PyAny>,
    blob_store: Py<PyAny>,
    tenant_id: String,
    rc: Py<PyAny>,
    truncation_threshold_tokens: i64,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    mask_by_age: bool,
    free_target_tokens: Option<i64>,
    ledger: Option<Py<PyLedger>>,
) -> PyResult<Py<PyAny>> {
    let mut args = defaults(history, rc);
    args.blob_store = Some(blob_store);
    args.tenant_id = tenant_id;
    args.truncation_threshold_tokens = truncation_threshold_tokens;
    args.keep_recent_turns = keep_recent_turns;
    args.protect_tail_from_index = protect_tail_from_index;
    args.mask_by_age = mask_by_age;
    args.free_target_tokens = free_target_tokens;
    args.ledger = ledger;
    awaitable(py, Tier::One, args)
}

/// `await run_tier2_summarisation(history, compaction_llm, state, rc, *, model_name, ...)`.
#[pyfunction]
#[pyo3(signature = (history, compaction_llm, state, rc, *, model_name, observability=None, protect_tail_from_index=None, free_target_tokens=None, record_request=None, prompts=None, keep_recent_turns=None, compact_seeded_history=false, seeds_first_keep_turns=None, seeded_answers_budget_tokens=None, retry_failed_units=false, blob_store=None, tenant_id=String::new(), ledger=None, roles=None))]
#[allow(clippy::too_many_arguments)]
fn run_tier2_summarisation(
    py: Python<'_>,
    history: Py<PyAny>,
    compaction_llm: Py<PyAny>,
    state: Py<PyCompactionState>,
    rc: Py<PyAny>,
    model_name: String,
    observability: Option<Py<PyAny>>,
    protect_tail_from_index: Option<i64>,
    free_target_tokens: Option<i64>,
    record_request: Option<Py<PyAny>>,
    prompts: Option<Py<PyAny>>,
    keep_recent_turns: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
    retry_failed_units: bool,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
    ledger: Option<Py<PyLedger>>,
    roles: Option<PyRef<'_, PyToolRoleMap>>,
) -> PyResult<Py<PyAny>> {
    let mut args = defaults(history, rc);
    args.llm = Some(compaction_llm);
    args.state = Some(state);
    args.model_name = model_name;
    args.observability = observability;
    args.protect_tail_from_index = protect_tail_from_index;
    args.free_target_tokens = free_target_tokens;
    args.record_request = record_request;
    args.prompts = prompts;
    args.keep_recent_turns = keep_recent_turns;
    args.compact_seeded_history = compact_seeded_history;
    args.seeds_first_keep_turns = seeds_first_keep_turns;
    args.seeded_answers_budget_tokens = seeded_answers_budget_tokens;
    args.retry_failed_units = retry_failed_units;
    args.blob_store = blob_store;
    args.tenant_id = tenant_id;
    args.ledger = ledger;
    args.roles = self::roles(roles);
    awaitable(py, Tier::Two, args)
}

/// `await run_tier3_fold(history, compaction_llm, state, rc, *, model_name, ...)`.
#[pyfunction]
#[pyo3(signature = (history, compaction_llm, state, rc, *, model_name, observability=None, protect_tail_from_index=None, record_request=None, prompts=None, keep_recent_turns=None, compact_seeded_history=false, seeds_first_keep_turns=None, blob_store=None, tenant_id=String::new(), ledger=None, roles=None))]
#[allow(clippy::too_many_arguments)]
fn run_tier3_fold(
    py: Python<'_>,
    history: Py<PyAny>,
    compaction_llm: Py<PyAny>,
    state: Py<PyCompactionState>,
    rc: Py<PyAny>,
    model_name: String,
    observability: Option<Py<PyAny>>,
    protect_tail_from_index: Option<i64>,
    record_request: Option<Py<PyAny>>,
    prompts: Option<Py<PyAny>>,
    keep_recent_turns: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
    ledger: Option<Py<PyLedger>>,
    roles: Option<PyRef<'_, PyToolRoleMap>>,
) -> PyResult<Py<PyAny>> {
    let mut args = defaults(history, rc);
    args.llm = Some(compaction_llm);
    args.state = Some(state);
    args.model_name = model_name;
    args.observability = observability;
    args.protect_tail_from_index = protect_tail_from_index;
    args.record_request = record_request;
    args.prompts = prompts;
    args.keep_recent_turns = keep_recent_turns;
    args.compact_seeded_history = compact_seeded_history;
    args.seeds_first_keep_turns = seeds_first_keep_turns;
    args.blob_store = blob_store;
    args.tenant_id = tenant_id;
    args.ledger = ledger;
    args.roles = self::roles(roles);
    awaitable(py, Tier::Fold, args)
}

/// `await run_floor(history, rc, *, free_target_tokens, ...)`.
#[pyfunction]
#[pyo3(signature = (history, rc, *, free_target_tokens, keep_recent_turns=None, protect_tail_from_index=None, compact_seeded_history=false, seeds_first_keep_turns=None, seeded_answers_budget_tokens=None, ledger=None, roles=None, blob_store=None, tenant_id=String::new()))]
#[allow(clippy::too_many_arguments)]
fn run_floor(
    py: Python<'_>,
    history: Py<PyAny>,
    rc: Py<PyAny>,
    free_target_tokens: i64,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
    ledger: Option<Py<PyLedger>>,
    roles: Option<PyRef<'_, PyToolRoleMap>>,
    blob_store: Option<Py<PyAny>>,
    tenant_id: String,
) -> PyResult<Py<PyAny>> {
    let mut args = defaults(history, rc);
    args.free_target_tokens = Some(free_target_tokens);
    args.keep_recent_turns = keep_recent_turns;
    args.protect_tail_from_index = protect_tail_from_index;
    args.compact_seeded_history = compact_seeded_history;
    args.seeds_first_keep_turns = seeds_first_keep_turns;
    args.seeded_answers_budget_tokens = seeded_answers_budget_tokens;
    args.ledger = ledger;
    args.roles = self::roles(roles);
    args.blob_store = blob_store;
    args.tenant_id = tenant_id;
    awaitable(py, Tier::Floor, args)
}

// ---- the sync tier helpers ---------------------------------------------------

fn messages(history: &Bound<'_, PyAny>) -> PyResult<Vec<Arc<Message>>> {
    Ok(History::read(history)?.messages)
}

/// `tier1_has_work(history, rc, truncation_threshold_tokens, *, ...)`.
#[pyfunction]
#[pyo3(signature = (history, rc, truncation_threshold_tokens, *, keep_recent_turns=None, protect_tail_from_index=None, mask_by_age=false))]
fn tier1_has_work(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    truncation_threshold_tokens: i64,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    mask_by_age: bool,
) -> PyResult<bool> {
    let rc = snapshot_of(rc)?;
    cp::tier1_has_work(
        &messages(history)?,
        &rc,
        truncation_threshold_tokens,
        keep_recent_turns,
        protect_tail_from_index,
        mask_by_age,
    )
    .map_err(|e| match tier_error(e) {
        TurnFailure::Raise(make) => make(py),
        TurnFailure::Port(e) => crate::rt::host_error::port_error_into_py(py, &e),
        _ => PyRuntimeError::new_err("tier 1 failed"),
    })
}

/// `tier2_has_work(history, state, rc, *, ...)`.
#[pyfunction]
#[pyo3(signature = (history, state, rc, *, keep_recent_turns=None, protect_tail_from_index=None, compact_seeded_history=false, seeds_first_keep_turns=None, seeded_answers_budget_tokens=None, retry_failed_units=false))]
#[allow(clippy::too_many_arguments)]
fn tier2_has_work(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    state: PyRef<'_, PyCompactionState>,
    rc: &Bound<'_, PyAny>,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
    retry_failed_units: bool,
) -> PyResult<bool> {
    let rc = snapshot_of(rc)?;
    Ok(cp::tier2_has_work(
        &messages(history)?,
        &state.to_core(py)?,
        &rc,
        &Tier2Options {
            keep_recent_turns,
            protect_tail_from_index,
            free_target_tokens: None,
            compact_seeded_history,
            seeds_first_keep_turns,
            seeded_answers_budget_tokens,
            retry_failed_units,
        },
    ))
}

/// `tier3_has_work(history, rc, *, ...)`.
#[pyfunction]
#[pyo3(signature = (history, rc, *, protect_tail_from_index=None, keep_recent_turns=None, compact_seeded_history=false, seeds_first_keep_turns=None))]
fn tier3_has_work(
    history: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    protect_tail_from_index: Option<i64>,
    keep_recent_turns: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
) -> PyResult<bool> {
    let rc = snapshot_of(rc)?;
    Ok(cp::tier3_has_work(
        &messages(history)?,
        &rc,
        &FoldOptions {
            keep_recent_turns,
            protect_tail_from_index,
            compact_seeded_history,
            seeds_first_keep_turns,
        },
    ))
}

fn floor_options(
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
) -> FloorOptions {
    FloorOptions {
        keep_recent_turns,
        protect_tail_from_index,
        compact_seeded_history,
        seeds_first_keep_turns,
        seeded_answers_budget_tokens,
    }
}

/// `floor_has_work(history, rc, *, ...)`.
#[pyfunction]
#[pyo3(signature = (history, rc, *, keep_recent_turns=None, protect_tail_from_index=None, compact_seeded_history=false, seeds_first_keep_turns=None, seeded_answers_budget_tokens=None))]
fn floor_has_work(
    history: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
) -> PyResult<bool> {
    let rc = snapshot_of(rc)?;
    Ok(cp::floor_has_work(
        &messages(history)?,
        &rc,
        &floor_options(
            keep_recent_turns,
            protect_tail_from_index,
            compact_seeded_history,
            seeds_first_keep_turns,
            seeded_answers_budget_tokens,
        ),
    ))
}

/// `removable_indices(history, rc, *, ...)`.
#[pyfunction]
#[pyo3(signature = (history, rc, *, keep_recent_turns=None, protect_tail_from_index=None, compact_seeded_history=false, seeds_first_keep_turns=None, seeded_answers_budget_tokens=None))]
#[allow(
    clippy::too_many_arguments,
    reason = "the pin's keyword-only signature, keyword for keyword"
)]
fn removable_indices<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
    seeded_answers_budget_tokens: Option<i64>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let rc = snapshot_of(rc)?;
    PyFrozenSet::new(
        py,
        cp::removable_indices(
            &messages(history)?,
            &rc,
            &floor_options(
                keep_recent_turns,
                protect_tail_from_index,
                compact_seeded_history,
                seeds_first_keep_turns,
                seeded_answers_budget_tokens,
            ),
        ),
    )
}

/// `place_ledger(history, ledger, rc, *, protect_tail_from_index=None)`.
#[pyfunction]
#[pyo3(signature = (history, ledger, rc, *, protect_tail_from_index=None))]
fn place_ledger(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    ledger: PyRef<'_, PyLedger>,
    rc: &Bound<'_, PyAny>,
    protect_tail_from_index: Option<i64>,
) -> PyResult<i64> {
    let rc = snapshot_of(rc)?;
    let read = History::read(history)?;
    let mut view = read.messages.clone();
    let tokens = cp::place_ledger(&mut view, &ledger.inner, &rc, protect_tail_from_index);
    let changed = view.len() != read.messages.len()
        || view
            .iter()
            .zip(&read.messages)
            .any(|(a, b)| !Arc::ptr_eq(a, b));
    if changed {
        let items = read.answer(py, &view)?;
        history.set_item(pyo3::types::PySlice::full(py), PyList::new(py, items)?)?;
    }
    Ok(tokens)
}

// ---- the seeded-turn re-mask -------------------------------------------------

/// What `Message.model_validate` raises for a masked form the crate refused:
/// the facade's own error, or a `ValueError` with the crate's text if the
/// facade's model takes the form after all.
pub(crate) fn masked_form_raise(py: Python<'_>, error: &cp::MaskedFormError) -> PyErr {
    let raised = facade_attr(py, "protocore.contracts.types", "Message").and_then(|class| {
        let document = json_to_py(py, &error.document)?;
        class.call_method1("model_validate", (document,))
    });
    match raised {
        Err(raised) => raised,
        Ok(_) => PyValueError::new_err(error.message.clone()),
    }
}

/// The message of a single facade `Message` object: a native message's own
/// allocation, without a copy; any other model through its dump.
fn one_message(message: &Bound<'_, PyAny>) -> PyResult<Arc<Message>> {
    match crate::types::contracts::types::shared_message(message) {
        Some(shared) => Ok(shared),
        None => super::models::core_of::<Message>(message, "Message").map(Arc::new),
    }
}

/// `is_seeded_full(message)`.
#[pyfunction]
fn is_seeded_full(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    let message = one_message(message)?;
    Ok(cp::is_seeded_full(&message))
}

/// `_masked_form(message)`: the form a seed tagged `message` with, `None`
/// when that form leaves it out.
#[pyfunction]
fn _masked_form(py: Python<'_>, message: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let message = one_message(message)?;
    match cp::masked_form(&message) {
        Ok(Some(masked)) => py_of(py, "Message", &masked),
        Ok(None) => Ok(py.None()),
        Err(error) => Err(masked_form_raise(py, &error)),
    }
}

/// `remask_surplus_tokens(history, rc)`.
#[pyfunction]
fn remask_surplus_tokens(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<i64> {
    let rc = snapshot_of(rc)?;
    cp::remask_surplus_tokens(&messages(history)?, &rc).map_err(|e| masked_form_raise(py, &e))
}

/// `remask_seeded_turns(history, rc, *, free_target_tokens=None)`: the
/// history list is rewritten in place, the caller's own objects kept for the
/// messages left alone. A form that does not validate raises after the
/// messages before it were replaced, as the reference's loop leaves them.
#[pyfunction]
#[pyo3(signature = (history, rc, *, free_target_tokens=None))]
fn remask_seeded_turns(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    free_target_tokens: Option<i64>,
) -> PyResult<Py<PyAny>> {
    let rc = snapshot_of(rc)?;
    let read = History::read(history)?;
    let mut view = read.messages.clone();
    let outcome = cp::remask_seeded_turns(&mut view, &rc, free_target_tokens);
    let changed = view.len() != read.messages.len()
        || view
            .iter()
            .zip(&read.messages)
            .any(|(a, b)| !Arc::ptr_eq(a, b));
    if changed {
        let items = read.answer(py, &view)?;
        history.set_item(pyo3::types::PySlice::full(py), PyList::new(py, items)?)?;
    }
    let result = outcome.map_err(|e| masked_form_raise(py, &e))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tokens_freed", result.tokens_freed)?;
    kwargs.set_item("messages_removed", result.messages_removed)?;
    kwargs.set_item("tagged_left", result.tagged_left)?;
    kwargs.set_item("messages_modified", result.messages_modified)?;
    Ok(result_class(py, "RemaskResult")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// `current_tool_batch_protect_index(history)`.
#[pyfunction]
fn current_tool_batch_protect_index(history: &Bound<'_, PyAny>) -> PyResult<Option<usize>> {
    Ok(cp::current_tool_batch_protect_index(&messages(history)?))
}

/// `_SummarisationUnit`: one tool-pairing component of the eligible region,
/// a slotted dataclass of the pin (`anchor_idx`, `indices` as a tuple).
#[pyclass(
    name = "_SummarisationUnit",
    module = "protocore.runtime.context.compaction"
)]
pub(crate) struct PySummarisationUnit {
    #[pyo3(get, set)]
    anchor_idx: Py<PyAny>,
    #[pyo3(get, set)]
    indices: Py<PyAny>,
}

crate::gc::gc_class!(PySummarisationUnit {
    traverse: [anchor_idx, indices]
});

impl PySummarisationUnit {
    /// A unit of the two values its fields hold.
    pub(crate) fn of(anchor_idx: Py<PyAny>, indices: Py<PyAny>) -> Self {
        Self {
            anchor_idx,
            indices,
        }
    }
}

#[pymethods]
impl PySummarisationUnit {
    #[new]
    fn new(anchor_idx: Py<PyAny>, indices: Py<PyAny>) -> Self {
        Self {
            anchor_idx,
            indices,
        }
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, ["anchor_idx", "indices"])?.unbind())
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
        let (mine, theirs) = (slf.borrow(), other.borrow());
        let mine = PyTuple::new(py, [mine.anchor_idx.bind(py), mine.indices.bind(py)])?;
        let theirs = PyTuple::new(py, [theirs.anchor_idx.bind(py), theirs.indices.bind(py)])?;
        let equal = mine.eq(theirs)?;
        Ok(PyBool::new(py, equal == matches!(op, CompareOp::Eq))
            .to_owned()
            .into_any()
            .unbind())
    }

    #[classattr]
    #[allow(non_upper_case_globals)]
    const __hash__: Option<Py<PyAny>> = None;

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "_SummarisationUnit(anchor_idx={}, indices={})",
            self.anchor_idx.bind(py).repr()?,
            self.indices.bind(py).repr()?
        ))
    }
}

/// `_build_summarisation_units(history, eligible_upper, *, protected_indices=frozenset())`.
#[pyfunction]
#[pyo3(name = "_build_summarisation_units", signature = (history, eligible_upper, *, protected_indices=None))]
fn build_summarisation_units(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    eligible_upper: i64,
    protected_indices: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<Py<PySummarisationUnit>>> {
    let mut protected = std::collections::HashSet::new();
    if let Some(indices) = protected_indices {
        for index in indices.try_iter()? {
            // A negative position names no message the region can hold.
            if let Ok(index) = usize::try_from(index?.extract::<i64>()?) {
                protected.insert(index);
            }
        }
    }
    let upper = usize::try_from(eligible_upper.max(0)).unwrap_or(usize::MAX);
    cp::build_summarisation_units(&messages(history)?, upper, &protected)
        .into_iter()
        .map(|unit| {
            Py::new(
                py,
                PySummarisationUnit {
                    anchor_idx: unit.anchor_idx.into_pyobject(py)?.into_any().unbind(),
                    indices: PyTuple::new(py, unit.indices)?.into_any().unbind(),
                },
            )
        })
        .collect()
}

/// `_is_compaction_summary(message)`.
#[pyfunction]
#[pyo3(name = "_is_compaction_summary")]
fn is_compaction_summary(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::is_compaction_summary(
        &super::models::core_of::<Message>(message, "Message")?,
    ))
}

/// `_first_user_turn_index(history)`.
#[pyfunction]
#[pyo3(name = "_first_user_turn_index")]
fn first_user_turn_index(history: &Bound<'_, PyAny>) -> PyResult<Option<usize>> {
    Ok(cp::first_user_turn_index(&messages(history)?))
}

/// `_session_history_seed_indices(history)`.
#[pyfunction]
#[pyo3(name = "_session_history_seed_indices")]
fn session_history_seed_indices<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    PyFrozenSet::new(py, cp::session_history_seed_indices(&messages(history)?))
}

/// `_foldable_indices(history, eligible_upper, rc, *, compact_seeded_history=False, seeds_first_keep_turns=None)`:
/// a negative `eligible_upper` selects nothing, as `range()` of it does.
#[pyfunction]
#[pyo3(name = "_foldable_indices", signature = (history, eligible_upper, rc, *, compact_seeded_history=false, seeds_first_keep_turns=None))]
fn foldable_indices<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    eligible_upper: i64,
    rc: &Bound<'py, PyAny>,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let rc = snapshot_of(rc)?;
    let upper = usize::try_from(eligible_upper.max(0)).unwrap_or(usize::MAX);
    PyFrozenSet::new(
        py,
        cp::foldable_indices(
            &messages(history)?,
            upper,
            &rc,
            compact_seeded_history,
            seeds_first_keep_turns,
        ),
    )
}

/// `compaction_event_payload(attempt, *, reason)`: the attempt read by
/// attribute, as the reference reads it.
#[pyfunction]
#[pyo3(signature = (attempt, *, reason))]
fn compaction_event_payload(
    py: Python<'_>,
    attempt: &Bound<'_, PyAny>,
    reason: &str,
) -> PyResult<Py<PyAny>> {
    let int = |name: &str| -> PyResult<i64> { attempt.getattr(name)?.extract() };
    let part = |name: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
        let v = attempt.getattr(name)?;
        Ok((!v.is_none()).then_some(v))
    };
    let dict_counts =
        |obj: &Bound<'_, PyAny>, name: &str| -> PyResult<indexmap::IndexMap<String, i64>> {
            let mut out = indexmap::IndexMap::new();
            for (k, v) in obj.getattr(name)?.cast::<PyDict>()?.iter() {
                out.insert(k.extract()?, v.extract()?);
            }
            Ok(out)
        };
    let mut core = cp::CompactionAttempt {
        tokens_before: int("tokens_before")?,
        tokens_after: int("tokens_after")?,
        prompt_before: int("prompt_before")?,
        prompt_after: int("prompt_after")?,
        trigger_tokens: int("trigger_tokens")?,
        configured_trigger_tokens: int("configured_trigger_tokens")?,
        trigger_limited_by: attempt.getattr("trigger_limited_by")?.extract()?,
        target_tokens: int("target_tokens")?,
        fixed_tokens: int("fixed_tokens")?,
        ledger_tokens: int("ledger_tokens")?,
        outcome: attempt.getattr("outcome")?.extract()?,
        ..cp::CompactionAttempt::default()
    };
    if let Some(t) = part("tier1")? {
        core.tier1 = Some(cp::Tier1Result {
            tokens_freed: t.getattr("tokens_freed")?.extract()?,
            blob_refs_created: t.getattr("blob_refs_created")?.extract()?,
            messages_modified: t.getattr("messages_modified")?.extract()?,
            masked_by_age: t.getattr("masked_by_age")?.extract()?,
        });
    }
    if let Some(t) = part("tier2")? {
        core.tier2 = Some(cp::Tier2Result {
            turns_summarised: t.getattr("turns_summarised")?.extract()?,
            tokens_freed: t.getattr("tokens_freed")?.extract()?,
            units_attempted: t.getattr("units_attempted")?.extract()?,
            failures: dict_counts(&t, "failures")?,
            recovered: dict_counts(&t, "recovered")?,
        });
    }
    if let Some(t) = part("tier3")? {
        core.tier3 = Some(cp::Tier3Result {
            spans_folded: t.getattr("spans_folded")?.extract()?,
            messages_folded: t.getattr("messages_folded")?.extract()?,
            tokens_freed: t.getattr("tokens_freed")?.extract()?,
            spans_attempted: t.getattr("spans_attempted")?.extract()?,
            failures: dict_counts(&t, "failures")?,
        });
    }
    if let Some(f) = part("floor")? {
        core.floor = Some(cp::FloorResult {
            messages_dropped: f.getattr("messages_dropped")?.extract()?,
            tokens_freed: f.getattr("tokens_freed")?.extract()?,
            reached: f.getattr("reached")?.extract()?,
        });
    }
    json_to_py(
        py,
        &Value::Object(cp::compaction_event_payload(&core, reason)),
    )
}

/// `engine.compaction_state`: the engine's own state (see
/// [`PyCompactionState`]); a new object is a view of the same state.
fn get_engine_state(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    // A view of the engine's state: the engine remembers the object it
    // answered (`QueryEngineCore::remembered`), so a read is the same one.
    Ok(Py::new(py, PyCompactionState::of_engine(engine.clone()))?.into_any())
}

/// `engine.compaction_state = state`: the engine takes the object's values
/// and the object becomes the engine's state, read and written in place, as
/// the pin's engine holds the object assigned to it. A state that is
/// another engine's is copied: two engines never share one native state.
fn set_engine_state(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = value.py();
    let Ok(state) = value.cast::<PyCompactionState>() else {
        return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
            "protocore.runtime.query_engine.QueryEngine.compaction_state = {} is not built yet: the native engine \
             keeps a CompactionState, and another object would not reach the turn",
            value.get_type().qualname()?
        )));
    };
    let mut held = state.borrow_mut();
    match held.engine() {
        Some(own) if own.same(engine) => Ok(()),
        Some(_) => {
            let core = held.to_core(py)?;
            engine.with_state_host(|s| s.compaction_state = core);
            Ok(())
        }
        None => held.adopt_into(py, engine),
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, COMPACTION)?;
    crate::engine::slot_attrs::register(
        m.py(),
        crate::engine::slot_attrs::SlotAttr {
            name: "compaction_state",
            area: "context",
            get: get_engine_state,
            set: set_engine_state,
            del: None,
        },
    )?;
    ns.add_class::<PyCompactionState>()?;
    ns.add_class::<PySummarisationUnit>()?;
    for f in [
        wrap_pyfunction!(run_tier1_truncation, &ns)?,
        wrap_pyfunction!(run_tier2_summarisation, &ns)?,
        wrap_pyfunction!(run_tier3_fold, &ns)?,
        wrap_pyfunction!(run_floor, &ns)?,
        wrap_pyfunction!(tier1_has_work, &ns)?,
        wrap_pyfunction!(tier2_has_work, &ns)?,
        wrap_pyfunction!(tier3_has_work, &ns)?,
        wrap_pyfunction!(floor_has_work, &ns)?,
        wrap_pyfunction!(removable_indices, &ns)?,
        wrap_pyfunction!(place_ledger, &ns)?,
        wrap_pyfunction!(current_tool_batch_protect_index, &ns)?,
        wrap_pyfunction!(is_seeded_full, &ns)?,
        wrap_pyfunction!(_masked_form, &ns)?,
        wrap_pyfunction!(remask_surplus_tokens, &ns)?,
        wrap_pyfunction!(remask_seeded_turns, &ns)?,
        wrap_pyfunction!(compaction_event_payload, &ns)?,
        wrap_pyfunction!(is_compaction_summary, &ns)?,
        wrap_pyfunction!(first_user_turn_index, &ns)?,
        wrap_pyfunction!(session_history_seed_indices, &ns)?,
        wrap_pyfunction!(foldable_indices, &ns)?,
        wrap_pyfunction!(build_summarisation_units, &ns)?,
    ] {
        add_function(&ns, COMPACTION, f)?;
    }
    Ok(())
}
