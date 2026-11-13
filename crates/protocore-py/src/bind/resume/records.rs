// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The run's continuity records as engine attributes: `active_rule_paths`,
//! `discovered_rules`, `session_grants`, `profile_audit`, `spans`,
//! `usage_rows` and `lanes` (`query_engine.py:1607-1617`).
//!
//! Each reads as a list-like view over the crate engine's own field (a
//! `MutableSequence`): an item read is a Python object made from the crate's
//! record (`RuleFile`, `CommandGrant`, `Span`, `UsageRow`, `Lane`, a `str` or
//! a `dict`), and a change through the view (`append`, `[i] = ...`, `del`)
//! writes the field. The view of a field is one object for the life of the
//! engine, so it survives a re-arm by identity as the reference's list does.
//! Assigning a list replaces the field. An item the crate's record cannot
//! hold (`engine.lanes.append("main")`) is refused with `UnbuiltError`
//! rather than kept where the turn and the snapshot would not see it.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use serde_json::{Map, Value};

use protocore::runtime::lanes::Lane;
use protocore::runtime::permission_widen::CommandGrant;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::rules_activation::RuleFile;
use protocore::runtime::telemetry::Span;
use protocore::runtime::usage_ledger::UsageRow;

use crate::bind::leaves::facade_attr;
use crate::engine::slot_attrs::{self, SlotAttr};
use crate::surface::unbuilt::UnbuiltError;
use crate::types::pydantic::{json_to_py, py_to_value};

const FIELDS: [&str; 7] = [
    "active_rule_paths",
    "discovered_rules",
    "session_grants",
    "profile_audit",
    "spans",
    "usage_rows",
    "lanes",
];

fn refuse(field: &str, item: &Bound<'_, PyAny>) -> PyErr {
    let kind = item
        .get_type()
        .qualname()
        .map(|n| n.to_string())
        .unwrap_or_default();
    UnbuiltError::new_err(format!(
        "protocore.runtime.query_engine.QueryEngine.{field} holding a {kind} is not built yet: \
         the native engine keeps the field as its typed records, and this item would not reach \
         the turn or the snapshot"
    ))
}

fn make<'py>(
    py: Python<'py>,
    module: &str,
    class: &str,
    kwargs: &Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, module, class)?.call((), Some(kwargs))
}

fn instance_of(item: &Bound<'_, PyAny>, module: &str, class: &str) -> PyResult<bool> {
    item.is_instance(&facade_attr(item.py(), module, class)?)
}

fn object_of(value: &Bound<'_, PyAny>, field: &str) -> PyResult<Map<String, Value>> {
    match py_to_value(value)? {
        Value::Object(map) => Ok(map),
        _ => Err(refuse(field, value)),
    }
}

/// The field's records as Python objects, in order.
fn items(engine: &QueryEngine, py: Python<'_>, field: &str) -> PyResult<Vec<Py<PyAny>>> {
    let mut out = Vec::new();
    match field {
        "active_rule_paths" => {
            for path in engine.with_state_host(|s| s.active_rule_paths.clone()) {
                out.push(path.into_pyobject(py)?.into_any().unbind());
            }
        }
        "discovered_rules" => {
            for rule in engine.with_state_host(|s| s.discovered_rules.clone()) {
                let kw = PyDict::new(py);
                kw.set_item("path", rule.path)?;
                kw.set_item("body", rule.body)?;
                kw.set_item("origin", rule.origin)?;
                out.push(make(py, "protocore.runtime.rules_activation", "RuleFile", &kw)?.unbind());
            }
        }
        "session_grants" => {
            for grant in engine.with_state_host(|s| s.session_grants.clone()) {
                let kw = PyDict::new(py);
                kw.set_item("kind", grant.kind)?;
                kw.set_item("value", grant.value)?;
                out.push(
                    make(
                        py,
                        "protocore.runtime.permission_widen",
                        "CommandGrant",
                        &kw,
                    )?
                    .unbind(),
                );
            }
        }
        "profile_audit" => {
            for row in engine.with_state_host(|s| s.profile_audit.clone()) {
                out.push(json_to_py(py, &Value::Object(row))?);
            }
        }
        "spans" => {
            for span in engine.with_state_host(|s| s.spans.clone()) {
                let kw = PyDict::new(py);
                kw.set_item("name", span.name)?;
                kw.set_item(
                    "attributes",
                    json_to_py(py, &Value::Object(span.attributes))?,
                )?;
                out.push(make(py, "protocore.runtime.telemetry", "Span", &kw)?.unbind());
            }
        }
        "usage_rows" => {
            for row in engine.with_state_host(|s| s.usage_rows.clone()) {
                let kw = PyDict::new(py);
                kw.set_item("seq", row.seq)?;
                kw.set_item("kind", row.kind)?;
                kw.set_item("run_id", row.run_id)?;
                kw.set_item("operation_id", row.operation_id)?;
                kw.set_item("input_tokens", row.input_tokens)?;
                kw.set_item("output_tokens", row.output_tokens)?;
                kw.set_item("success", row.success)?;
                out.push(make(py, "protocore.runtime.usage_ledger", "UsageRow", &kw)?.unbind());
            }
        }
        _ => {
            for lane in engine.with_state_host(|s| s.lanes.clone()) {
                let kw = PyDict::new(py);
                kw.set_item("lane_id", lane.lane_id)?;
                kw.set_item("cursor", lane.cursor)?;
                kw.set_item("model", lane.model)?;
                kw.set_item("toolset", pyo3::types::PyTuple::new(py, lane.toolset)?)?;
                kw.set_item("locked_by", lane.locked_by)?;
                kw.set_item("diverged", lane.diverged)?;
                out.push(make(py, "protocore.runtime.lanes", "Lane", &kw)?.unbind());
            }
        }
    }
    Ok(out)
}

/// Replace the field with `values`, every item read into the crate's record
/// before anything changes.
fn replace(engine: &QueryEngine, field: &str, values: &Bound<'_, PyAny>) -> PyResult<()> {
    let values: Vec<Bound<'_, PyAny>> = values.try_iter()?.collect::<PyResult<_>>()?;
    macro_rules! read_all {
        ($check:expr, $read:expr) => {{
            let mut out = Vec::with_capacity(values.len());
            for item in &values {
                if !$check(item)? {
                    return Err(refuse(field, item));
                }
                out.push($read(item)?);
            }
            out
        }};
    }
    match field {
        "active_rule_paths" => {
            let paths: Vec<String> = read_all!(
                |i: &Bound<'_, PyAny>| Ok::<_, PyErr>(i.is_instance_of::<pyo3::types::PyString>()),
                |i: &Bound<'_, PyAny>| i.extract::<String>()
            );
            engine.with_state_host(|s| s.active_rule_paths = paths);
        }
        "discovered_rules" => {
            let rules: Vec<RuleFile> = read_all!(
                |i: &Bound<'_, PyAny>| instance_of(
                    i,
                    "protocore.runtime.rules_activation",
                    "RuleFile"
                ),
                |i: &Bound<'_, PyAny>| -> PyResult<RuleFile> {
                    Ok(RuleFile {
                        path: i.getattr("path")?.extract()?,
                        body: i.getattr("body")?.extract()?,
                        origin: i.getattr("origin")?.extract()?,
                    })
                }
            );
            engine.with_state_host(|s| s.discovered_rules = rules);
        }
        "session_grants" => {
            let grants: Vec<CommandGrant> = read_all!(
                |i: &Bound<'_, PyAny>| instance_of(
                    i,
                    "protocore.runtime.permission_widen",
                    "CommandGrant"
                ),
                |i: &Bound<'_, PyAny>| -> PyResult<CommandGrant> {
                    Ok(CommandGrant::new(
                        i.getattr("kind")?.extract::<String>()?,
                        i.getattr("value")?.extract::<String>()?,
                    ))
                }
            );
            engine.with_state_host(|s| s.session_grants = grants);
        }
        "profile_audit" => {
            let rows: Vec<Map<String, Value>> = read_all!(
                |i: &Bound<'_, PyAny>| Ok::<_, PyErr>(i.is_instance_of::<PyDict>()),
                |i: &Bound<'_, PyAny>| object_of(i, field)
            );
            engine.with_state_host(|s| s.profile_audit = rows);
        }
        "spans" => {
            let spans: Vec<Span> = read_all!(
                |i: &Bound<'_, PyAny>| instance_of(i, "protocore.runtime.telemetry", "Span"),
                |i: &Bound<'_, PyAny>| -> PyResult<Span> {
                    Ok(Span {
                        name: i.getattr("name")?.extract()?,
                        attributes: object_of(&i.getattr("attributes")?, field)?,
                    })
                }
            );
            engine.with_state_host(|s| s.spans = spans);
        }
        "usage_rows" => {
            let rows: Vec<UsageRow> = read_all!(
                |i: &Bound<'_, PyAny>| instance_of(i, "protocore.runtime.usage_ledger", "UsageRow"),
                |i: &Bound<'_, PyAny>| -> PyResult<UsageRow> {
                    Ok(UsageRow {
                        seq: i.getattr("seq")?.extract()?,
                        kind: i.getattr("kind")?.extract()?,
                        run_id: i.getattr("run_id")?.extract()?,
                        operation_id: i.getattr("operation_id")?.extract()?,
                        input_tokens: i.getattr("input_tokens")?.extract()?,
                        output_tokens: i.getattr("output_tokens")?.extract()?,
                        success: i.getattr("success")?.extract()?,
                    })
                }
            );
            engine.with_state_host(|s| s.usage_rows = rows);
        }
        _ => {
            let lanes: Vec<Lane> = read_all!(
                |i: &Bound<'_, PyAny>| instance_of(i, "protocore.runtime.lanes", "Lane"),
                |i: &Bound<'_, PyAny>| -> PyResult<Lane> {
                    Ok(Lane {
                        lane_id: i.getattr("lane_id")?.extract()?,
                        cursor: i.getattr("cursor")?.extract()?,
                        model: i.getattr("model")?.extract()?,
                        toolset: i
                            .getattr("toolset")?
                            .try_iter()?
                            .map(|t| t?.extract::<String>())
                            .collect::<PyResult<_>>()?,
                        locked_by: i.getattr("locked_by")?.extract()?,
                        diverged: i.getattr("diverged")?.extract()?,
                    })
                }
            );
            engine.with_state_host(|s| s.lanes = lanes);
        }
    }
    Ok(())
}

const VIEWS: &std::ffi::CStr = cr#"
import collections.abc as _abc
import weakref as _weakref


class _EngineRecords(_abc.MutableSequence):
    """A continuity field of the engine, read and written in place."""

    __slots__ = ("_engine", "_field", "__weakref__")
    __hash__ = None

    def __init__(self, engine, field):
        self._engine = _weakref.ref(engine)
        self._field = field

    def _owner(self):
        engine = self._engine()
        if engine is None:
            raise ReferenceError("the engine of this record list is gone")
        return engine

    def _items(self):
        return _records_items(self._owner(), self._field)

    def _put(self, items):
        _records_replace(self._owner(), self._field, items)

    def __getitem__(self, index):
        return self._items()[index]

    def __setitem__(self, index, value):
        items = self._items()
        items[index] = value
        self._put(items)

    def __delitem__(self, index):
        items = self._items()
        del items[index]
        self._put(items)

    def __len__(self):
        return len(self._items())

    def insert(self, index, value):
        items = self._items()
        items.insert(index, value)
        self._put(items)

    def __eq__(self, other):
        if isinstance(other, (list, _EngineRecords)):
            return self._items() == list(other)
        return NotImplemented

    def __repr__(self):
        return repr(self._items())


_views = _weakref.WeakKeyDictionary()


_memos = _weakref.WeakKeyDictionary()


def memo_get(engine, name):
    return _memos.get(engine, {}).get(name)


def memo_put(engine, name, value):
    _memos.setdefault(engine, {})[name] = value


def view(engine, field):
    held = _views.setdefault(engine, {})
    found = held.get(field)
    if found is None:
        found = held[field] = _EngineRecords(engine, field)
    return found
"#;

fn views(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyModule>> = pyo3::sync::PyOnceLock::new();
    let module = CELL.get_or_try_init(py, || -> PyResult<Py<PyModule>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, VIEWS, &file, c"protocore._rs._engine_records")?;
        module.add_function(wrap_pyfunction!(records_items, &module)?)?;
        module.add_function(wrap_pyfunction!(records_replace, &module)?)?;
        Ok(module.unbind())
    })?;
    Ok(module.bind(py))
}

/// The object `engine.<name>` last answered for the engine, kept so a read
/// returns the same object while the engine's value is the one it stands
/// for (`engine.compaction_state is engine.compaction_state`, across a
/// re-arm too). `None` without a Python engine object.
pub(crate) fn memo_get<'py>(
    py: Python<'py>,
    engine: &QueryEngine,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(object) = crate::engine::host::python_engine(py, engine)? else {
        return Ok(None);
    };
    let held = views(py)?.getattr("memo_get")?.call1((object, name))?;
    Ok((!held.is_none()).then_some(held))
}

/// Keep `value` as what `engine.<name>` answers (see [`memo_get`]).
pub(crate) fn memo_put(
    py: Python<'_>,
    engine: &QueryEngine,
    name: &str,
    value: &Bound<'_, PyAny>,
) -> PyResult<()> {
    if let Some(object) = crate::engine::host::python_engine(py, engine)? {
        views(py)?
            .getattr("memo_put")?
            .call1((object, name, value))?;
    }
    Ok(())
}

fn native_of(engine: &Bound<'_, PyAny>) -> PyResult<QueryEngine> {
    let core = engine.cast::<crate::engine::core::QueryEngineCore>()?;
    Ok(core.get().engine("continuity records")?.clone())
}

#[pyfunction]
#[pyo3(name = "_records_items")]
fn records_items<'py>(engine: &Bound<'py, PyAny>, field: &str) -> PyResult<Bound<'py, PyList>> {
    let native = native_of(engine)?;
    PyList::new(engine.py(), items(&native, engine.py(), field)?)
}

#[pyfunction]
#[pyo3(name = "_records_replace")]
fn records_replace(
    engine: &Bound<'_, PyAny>,
    field: &str,
    values: &Bound<'_, PyAny>,
) -> PyResult<()> {
    replace(&native_of(engine)?, field, values)
}

macro_rules! record_slot {
    ($name:literal) => {{
        fn get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
            let Some(object) = crate::engine::host::python_engine(py, engine)? else {
                return Ok(PyList::new(py, items(engine, py, $name)?)?
                    .into_any()
                    .unbind());
            };
            Ok(views(py)?.getattr("view")?.call1((object, $name))?.unbind())
        }
        fn set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
            replace(engine, $name, value)
        }
        SlotAttr {
            name: $name,
            area: "resume",
            get,
            set,
            del: None,
        }
    }};
}

pub(super) fn register(py: Python<'_>) -> PyResult<()> {
    let _ = FIELDS;
    for slot in [
        record_slot!("active_rule_paths"),
        record_slot!("discovered_rules"),
        record_slot!("session_grants"),
        record_slot!("profile_audit"),
        record_slot!("spans"),
        record_slot!("usage_rows"),
        record_slot!("lanes"),
    ] {
        slot_attrs::register(py, slot)?;
    }
    Ok(())
}
