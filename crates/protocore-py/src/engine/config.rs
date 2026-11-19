// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `QueryEngineConfig`: the pin's frozen dataclass as a native class (and
//! the one-method Python subclass that makes it frozen, `wrapper.py`).
//!
//! The constructor binds arguments as the dataclass `__init__` does (the
//! catalog's fields, defaults and factories), then runs the pin's
//! `__post_init__` checks and normalisations. An ordinary assignment raises
//! `FrozenInstanceError`; `object.__setattr__(cfg, name, value)` - which the
//! pin's own `__post_init__` and its tests use - reaches the field's setter
//! and changes the value. `cfg.__dict__` is a dict of the fields, as for a
//! dataclass without slots. `dataclasses` sees the class through the
//! declarations the types area writes onto it at import.
//!
//! The values are held as the Python objects given; the native turn reads
//! them through the crate's config once that type lands.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyString, PyTuple};

use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::query_engine::config::{EXECUTION_PROFILES, REASONING_EFFORTS, RUN_MODES};

use crate::types::dataclass::{self, DataclassSpec};

use super::MODULE;

pub(crate) fn run_modes(py: Python<'_>) -> PyResult<Bound<'_, PyTuple>> {
    PyTuple::new(py, RUN_MODES)
}

pub(crate) fn reasoning_efforts(py: Python<'_>) -> PyResult<Bound<'_, PyTuple>> {
    PyTuple::new(py, REASONING_EFFORTS)
}

/// The native base of `QueryEngineConfig`. The class the facade binds is a
/// Python subclass made in `wrapper.py` whose only body is the frozen
/// dataclass's `__setattr__`/`__delattr__`: a native `tp_setattro` would make
/// CPython refuse `object.__setattr__(cfg, ...)` ("can't apply this
/// __setattr__"), which the pin's `__post_init__` and tests rely on, while a
/// Python-level one is skipped by that check, as for the pin's dataclass.
#[pyclass(
    frozen,
    weakref,
    subclass,
    module = "protocore._rs",
    name = "QueryEngineConfigCore"
)]
pub(crate) struct QueryEngineConfig {
    values: LevelLock<Vec<Py<PyAny>>>,
}

crate::gc::gc_class!(QueryEngineConfig {
    traverse: [values],
    clear_shared: [values]
});

fn spec() -> &'static DataclassSpec {
    dataclass::spec(MODULE, "QueryEngineConfig").expect("the catalog declares QueryEngineConfig")
}

fn index_of(name: &str) -> usize {
    spec()
        .fields
        .iter()
        .position(|f| f.name == name)
        .expect("a field of QueryEngineConfig")
}

impl QueryEngineConfig {
    pub(crate) fn value(&self, py: Python<'_>, index: usize) -> Py<PyAny> {
        self.values.with(|v| v[index].clone_ref(py))
    }

    pub(crate) fn replace(&self, index: usize, value: Py<PyAny>) {
        // The previous value is released after the lock: its finaliser must
        // not find the lock held.
        let previous = self
            .values
            .with(|v| std::mem::replace(&mut v[index], value));
        drop(previous);
    }

    /// The value of field `name`.
    pub(crate) fn field<'py>(&self, py: Python<'py>, name: &str) -> Bound<'py, PyAny> {
        self.value(py, index_of(name)).into_bound(py)
    }

    fn set(&self, name: &str, value: Py<PyAny>) {
        self.replace(index_of(name), value);
    }

    fn snapshot(&self, py: Python<'_>) -> Vec<Py<PyAny>> {
        self.values
            .with(|v| v.iter().map(|x| x.clone_ref(py)).collect())
    }
}

/// `not s or s.strip() != s` of the pin.
fn padded_or_empty(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    if !value.is_truthy()? {
        return Ok(true);
    }
    Ok(!value.call_method0("strip")?.eq(value)?)
}

fn in_tuple(value: &Bound<'_, PyAny>, allowed: &[&str]) -> PyResult<bool> {
    Ok(match value.cast::<PyString>() {
        Ok(s) => allowed.contains(&s.to_str()?),
        Err(_) => false,
    })
}

/// The pin's `QueryEngineConfig.__post_init__`.
fn post_init(py: Python<'_>, cfg: &QueryEngineConfig) -> PyResult<()> {
    let run_id = cfg.field(py, "run_id");
    if padded_or_empty(&run_id)? {
        return Err(PyValueError::new_err(
            "run_id must be a non-padded, non-empty identifier",
        ));
    }
    let cache_key = cfg.field(py, "cache_key");
    if !cache_key.is_none() && padded_or_empty(&cache_key)? {
        return Err(PyValueError::new_err(
            "cache_key must be None or a non-padded, non-empty identifier",
        ));
    }
    let parent = cfg.field(py, "parent_run_id");
    let subagent = cfg.field(py, "subagent_id");
    let root = cfg.field(py, "root_run_id");
    if !root.is_truthy()? {
        if !parent.is_none() || !subagent.is_none() {
            return Err(PyValueError::new_err(
                "child run config requires root_run_id",
            ));
        }
        cfg.set("root_run_id", run_id.clone().unbind());
    } else if !root.call_method0("strip")?.eq(&root)? {
        return Err(PyValueError::new_err(
            "root_run_id must be a non-padded, non-empty identifier",
        ));
    }
    let root = cfg.field(py, "root_run_id");
    let has_parent = !parent.is_none();
    let has_subagent = !subagent.is_none();
    if has_parent != has_subagent {
        return Err(PyValueError::new_err(
            "parent_run_id and subagent_id must either both be set or both be absent",
        ));
    }
    let is_root = root.eq(&run_id)?;
    if is_root {
        if has_parent {
            return Err(PyValueError::new_err(
                "root run config must not declare parent_run_id or subagent_id",
            ));
        }
    } else if !has_parent {
        return Err(PyValueError::new_err(
            "child run config requires both parent_run_id and subagent_id",
        ));
    } else if padded_or_empty(&parent)? || padded_or_empty(&subagent)? {
        return Err(PyValueError::new_err(
            "child run config requires non-padded, non-empty parent_run_id and subagent_id",
        ));
    } else if parent.eq(&run_id)? {
        return Err(PyValueError::new_err(
            "child run config must not declare itself as parent_run_id",
        ));
    }
    let depth = cfg.field(py, "run_depth");
    if depth.lt(0)? {
        return Err(PyValueError::new_err("run_depth must not be negative"));
    }
    if is_root {
        if !depth.eq(0)? {
            return Err(PyValueError::new_err(
                "root run config must declare run_depth 0",
            ));
        }
    } else if depth.eq(0)? {
        return Err(PyValueError::new_err(
            "child run config must declare a run_depth below the root",
        ));
    }
    let profile = cfg.field(py, "execution_profile");
    if !in_tuple(&profile, EXECUTION_PROFILES)? {
        return Err(PyValueError::new_err(format!(
            "execution_profile must be 'default' or 'plan', got {}",
            profile.repr()?
        )));
    }
    let mode = cfg.field(py, "run_mode");
    if !in_tuple(&mode, RUN_MODES)? {
        return Err(PyValueError::new_err(format!(
            "run_mode must be one of {}, got {}",
            run_modes(py)?.repr()?,
            mode.repr()?
        )));
    }
    let effort = cfg.field(py, "reasoning_effort");
    if !in_tuple(&effort, REASONING_EFFORTS)? {
        return Err(PyValueError::new_err(format!(
            "reasoning_effort must be one of {}, got {}",
            reasoning_efforts(py)?.repr()?,
            effort.repr()?
        )));
    }
    let loads = cfg.field(py, "tool_group_loads");
    let items: Vec<(Bound<'_, PyAny>, Bound<'_, PyAny>)> = loads
        .call_method0("items")?
        .try_iter()?
        .map(|item| item.and_then(|i| i.extract()))
        .collect::<PyResult<_>>()?;
    if !items.is_empty() {
        // Read only when there is something to check, as the pin's loop.
        let allowed = py
            .import("protocore.contracts.tool_registry")?
            .getattr("TOOL_GROUP_LOADS")?;
        for (group, load) in items {
            if !allowed.contains(&load)? {
                return Err(PyValueError::new_err(format!(
                    "tool_group_loads[{}] must be one of {}, got {}",
                    group.repr()?,
                    allowed.repr()?,
                    load.repr()?
                )));
            }
        }
    }
    let builtins = py.import("builtins")?;
    let tuple = builtins.getattr("tuple")?;
    let dict = builtins.getattr("dict")?;
    for name in ["loaded_tool_groups", "trimmed_tool_result_ids"] {
        let value = tuple.call1((cfg.field(py, name),))?;
        cfg.set(name, value.unbind());
    }
    let proxy = py
        .import("types")?
        .getattr("MappingProxyType")?
        .call1((dict.call1((loads,))?,))?;
    cfg.set("tool_group_loads", proxy.unbind());
    let rc = cfg.field(py, "rc");
    let preconditions = cfg.field(py, "tool_preconditions");
    let max_entries = rc.getattr("run_tool_precondition_max_entries")?;
    let count = preconditions.len()?;
    if max_entries.lt(count)? {
        return Err(PyValueError::new_err(format!(
            "tool_preconditions carries {count} entries, which exceeds \
             run_tool_precondition_max_entries ({max_entries})"
        )));
    }
    let max_calls = rc.getattr("run_tool_precondition_max_calls")?;
    for entry in preconditions.try_iter()? {
        let entry = entry?;
        let tool = entry.getattr("tool")?;
        if !tool.is_truthy()? {
            return Err(PyValueError::new_err(
                "tool_preconditions entry has an empty tool name",
            ));
        }
        let calls = entry.getattr("calls")?;
        if calls.gt(&max_calls)? {
            return Err(PyValueError::new_err(format!(
                "tool_preconditions entry {} asks for {calls} calls, which exceeds \
                 run_tool_precondition_max_calls ({max_calls})",
                tool.repr()?
            )));
        }
    }
    Ok(())
}

#[pymethods]
impl QueryEngineConfig {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn __new__(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let values = dataclass::bind_init(py, spec(), args, kwargs)?;
        let cfg = Self {
            values: LevelLock::new(Level::Cell, values),
        };
        post_init(py, &cfg)?;
        Ok(cfg)
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(
            py,
            spec()
                .fields
                .iter()
                .filter(|f| f.init && !f.kw_only)
                .map(|f| f.name)
                .collect::<Vec<_>>(),
        )?
        .unbind())
    }

    /// The fields by name, as a dataclass instance's `__dict__` holds them.
    #[getter(__dict__)]
    fn dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (field, value) in spec().fields.iter().zip(self.snapshot(py)) {
            out.set_item(field.name, value)?;
        }
        Ok(out)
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
        let mine = dataclass::compared(py, spec(), &slf.get().snapshot(py))?;
        let theirs = dataclass::compared(py, spec(), &other.get().snapshot(py))?;
        let equal = mine.eq(theirs)?;
        let answer = if matches!(op, CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        dataclass::compared(py, spec(), &self.snapshot(py))?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        dataclass::repr_of(py, spec(), &self.snapshot(py))
    }

    /// `copy.replace` (3.13+): a new config with `changes`, checked again.
    #[pyo3(signature = (**changes))]
    fn __replace__(
        slf: &Bound<'_, Self>,
        changes: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let kwargs = PyDict::new(py);
        for (field, value) in spec().fields.iter().zip(slf.get().snapshot(py)) {
            if field.init {
                kwargs.set_item(field.name, value)?;
            }
        }
        if let Some(changes) = changes {
            kwargs.update(changes.as_mapping())?;
        }
        Ok(slf.get_type().call((), Some(&kwargs))?.unbind())
    }

    /// Pickling and copying: `_rebuild_query_engine_config(cls, fields)`.
    /// The fields travel as arguments, so a deep copy copies them (and,
    /// as on the pin, fails on the `mappingproxy` of `tool_group_loads`).
    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        let py = slf.py();
        let fields = PyDict::new(py);
        for (field, value) in spec().fields.iter().zip(slf.get().snapshot(py)) {
            if field.init {
                fields.set_item(field.name, value)?;
            }
        }
        // The function `register` put on `protocore._rs`, which pickle
        // finds again by its module and name; a function made here would
        // carry no module, and pickle would refuse it before it reached the
        // fields, with a message the pin never gives.
        static REBUILD: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
        let rebuild = REBUILD
            .get_or_try_init(py, || {
                py.import("protocore._rs")?
                    .getattr("_rebuild_query_engine_config")
                    .map(Bound::unbind)
            })?
            .bind(py)
            .clone();
        Ok((
            rebuild,
            PyTuple::new(py, [slf.get_type().into_any(), fields.into_any()])?,
        ))
    }
}

/// What a pickled or copied config is rebuilt with: the class called with
/// its fields.
#[pyfunction]
pub(crate) fn _rebuild_query_engine_config(
    class: &Bound<'_, PyAny>,
    fields: &Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    Ok(class.call((), Some(fields))?.unbind())
}
