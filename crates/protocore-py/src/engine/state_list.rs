// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A list attribute of the pin's engine (`self.open_intents: list[Any] =
//! []`) as a live sequence over the crate engine's state.
//!
//! The crate keeps the list as typed values (`EngineState::open_intents`),
//! and that list is the only one: the sequence holds no items of its own.
//! A read builds the facade's objects of the state as it is now
//! (`engine.open_intents[0]`, `find_intent(engine.open_intents, id)`); a
//! write (`append`, `extend`, `remove`, `engine.open_intents[i] = x`, …)
//! applies the list operation to those objects and puts the result back into
//! the state, converted item by item. The put-back is a compare-and-swap on
//! the state: when the turn changed the list between the read and the
//! put-back, the operation is applied again to what the turn left, so a
//! write from the host never drops one of the turn's. No lock is held while
//! Python runs.
//!
//! An item stays the object it was put in or first read as, and a field
//! changed on it is the state's (see [`OpenIntents`]). What differs from the
//! pin's list: an item the state cannot hold (an object that is not the
//! facade's record, or one whose fields are not of their declared types) is
//! refused with `UnbuiltError`, and the list stays as it was.
//!
//! The sequence is bound to the engine, not to one list: `h =
//! engine.open_intents; engine.open_intents = []` leaves `h` reading the
//! engine's new list, and `engine.open_intents is engine.open_intents`.

use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyDict, PyList, PyString};

use std::sync::Arc;

use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::intent::IntentRecord;
use protocore::runtime::query_engine::QueryEngine;
use pyo3::IntoPyObjectExt;

use super::core::EngineCell;
use super::held::Held;
use crate::bind::leaves::facade_attr;
use crate::surface::unbuilt::UnbuiltError;

/// One list of the state: how it is read, put back, and converted.
pub(crate) trait ListSpec {
    type Item: Clone + PartialEq;
    fn load(engine: &QueryEngine) -> Vec<Self::Item>;
    /// Put `new` in place of the list when the list is still `seen`;
    /// whether it was put.
    fn store_if(engine: &QueryEngine, seen: &[Self::Item], new: Vec<Self::Item>) -> bool;
    fn store(engine: &QueryEngine, new: Vec<Self::Item>);
    /// The facade's object of `item` of `engine`'s list.
    fn to_host<'py>(
        py: Python<'py>,
        engine: &QueryEngine,
        item: &Self::Item,
    ) -> PyResult<Bound<'py, PyAny>>;
    fn from_host(item: &Bound<'_, PyAny>) -> PyResult<Self::Item>;
    /// `objects` are now the list, `items` what the state holds of them.
    fn stored(engine: &QueryEngine, objects: &[Bound<'_, PyAny>], items: &[Self::Item]);
}

/// The lists the sequence can stand for.
#[derive(Clone, Copy)]
pub(crate) enum ListField {
    OpenIntents,
    ActiveRulePaths,
    DiscoveredRules,
    SessionGrants,
    ProfileAudit,
    UsageRows,
    Lanes,
    Spans,
    SteerQueue,
    FollowUpQueue,
}

impl ListField {
    /// The continuity record (`held::SNAPSHOT_ONLY`) named `name`.
    pub(crate) fn of_record(name: &str) -> Option<Self> {
        Some(match name {
            "active_rule_paths" => ListField::ActiveRulePaths,
            "discovered_rules" => ListField::DiscoveredRules,
            "session_grants" => ListField::SessionGrants,
            "profile_audit" => ListField::ProfileAudit,
            "usage_rows" => ListField::UsageRows,
            "lanes" => ListField::Lanes,
            "spans" => ListField::Spans,
            _ => return None,
        })
    }

    /// The engine attribute the list is.
    pub(crate) fn name(self) -> &'static str {
        match self {
            ListField::OpenIntents => "open_intents",
            ListField::ActiveRulePaths => "active_rule_paths",
            ListField::DiscoveredRules => "discovered_rules",
            ListField::SessionGrants => "session_grants",
            ListField::ProfileAudit => "profile_audit",
            ListField::UsageRows => "usage_rows",
            ListField::Lanes => "lanes",
            ListField::Spans => "spans",
            ListField::SteerQueue => "_steer_queue",
            ListField::FollowUpQueue => "_follow_up_queue",
        }
    }
}

/// `$body` with `$spec` the [`ListSpec`] of `$field`.
macro_rules! with_spec {
    ($field:expr, $spec:ident => $body:expr) => {
        match $field {
            ListField::OpenIntents => {
                type $spec = OpenIntents;
                $body
            }
            ListField::ActiveRulePaths => {
                type $spec = ActiveRulePaths;
                $body
            }
            ListField::DiscoveredRules => {
                type $spec = DiscoveredRules;
                $body
            }
            ListField::SessionGrants => {
                type $spec = SessionGrants;
                $body
            }
            ListField::ProfileAudit => {
                type $spec = ProfileAudit;
                $body
            }
            ListField::UsageRows => {
                type $spec = UsageRows;
                $body
            }
            ListField::Lanes => {
                type $spec = Lanes;
                $body
            }
            ListField::Spans => {
                type $spec = Spans;
                $body
            }
            ListField::SteerQueue => {
                type $spec = SteerQueue;
                $body
            }
            ListField::FollowUpQueue => {
                type $spec = FollowUpQueue;
                $body
            }
        }
    };
}

/// The facade's objects of the list as it is now, as a new `list`.
fn host_list<'py, S: ListSpec>(
    engine: &QueryEngine,
    py: Python<'py>,
) -> PyResult<Bound<'py, PyList>> {
    host_list_of::<S>(py, engine, &S::load(engine))
}

fn host_list_of<'py, S: ListSpec>(
    py: Python<'py>,
    engine: &QueryEngine,
    items: &[S::Item],
) -> PyResult<Bound<'py, PyList>> {
    let objects = items
        .iter()
        .map(|item| S::to_host(py, engine, item))
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, objects)
}

/// The objects of `value` and the state's items of them.
#[allow(
    clippy::type_complexity,
    reason = "the pair the two callers take apart"
)]
fn items_of<'py, S: ListSpec>(
    value: &Bound<'py, PyAny>,
) -> PyResult<(Vec<Bound<'py, PyAny>>, Vec<S::Item>)> {
    let objects: Vec<Bound<'py, PyAny>> = value.try_iter()?.collect::<PyResult<_>>()?;
    let items = objects
        .iter()
        .map(|object| S::from_host(object))
        .collect::<PyResult<_>>()?;
    Ok((objects, items))
}

/// What a write to the list came to.
enum Written<'py, R> {
    /// The state is the list now.
    Stored(R),
    /// The list holds an item the state cannot hold: the list as the host
    /// made it, to be held as the attribute's value.
    Foreign(R, Bound<'py, PyList>),
}

/// Whether `error` says the state cannot hold an item (as opposed to an
/// error of the operation itself, which is the host's).
fn cannot_hold_item(py: Python<'_>, error: &PyErr) -> bool {
    error.is_instance_of::<UnbuiltError>(py)
}

/// Apply `op` to the list as a Python `list` and put the result back, again
/// on what the turn left when the turn changed the list meanwhile.
fn mutate<'py, S: ListSpec, R>(
    engine: &QueryEngine,
    py: Python<'py>,
    op: &dyn Fn(&Bound<'py, PyList>) -> PyResult<R>,
) -> PyResult<Written<'py, R>> {
    loop {
        let seen = S::load(engine);
        let list = host_list_of::<S>(py, engine, &seen)?;
        let out = op(&list)?;
        let (objects, new) = match items_of::<S>(list.as_any()) {
            Ok(read) => read,
            Err(error) if cannot_hold_item(py, &error) => return Ok(Written::Foreign(out, list)),
            Err(error) => return Err(error),
        };
        if S::store_if(engine, &seen, new.clone()) {
            S::stored(engine, &objects, &new);
            return Ok(Written::Stored(out));
        }
    }
}

/// `engine.<list> = value`: the items of `value`, converted, become the
/// list; `Ok(false)` when an item is one the state cannot hold (the caller
/// holds `value` itself).
pub(crate) fn assign(
    engine: &QueryEngine,
    field: ListField,
    value: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    with_spec!(field, S => {
        let (objects, items) = match items_of::<S>(value) {
            Ok(read) => read,
            Err(error) if cannot_hold_item(value.py(), &error) => return Ok(false),
            Err(error) => return Err(error),
        };
        S::store(engine, items.clone());
        S::stored(engine, &objects, &items);
        Ok(true)
    })
}

/// Whether the state's list `field` holds anything.
pub(crate) fn has_items(engine: &QueryEngine, field: ListField) -> bool {
    with_spec!(field, S => !S::load(engine).is_empty())
}

/// A list of the engine's state, read and written in place.
#[pyclass(
    frozen,
    sequence,
    module = "protocore.runtime.query_engine",
    name = "_EngineStateList"
)]
pub(crate) struct EngineStateList {
    engine: QueryEngine,
    field: ListField,
    /// The engine object's held values and its record of the continuity
    /// lists the snapshot cannot carry yet.
    held: Arc<Held>,
    cell: Arc<EngineCell>,
}

impl EngineStateList {
    pub(crate) fn new(
        engine: QueryEngine,
        field: ListField,
        held: Arc<Held>,
        cell: Arc<EngineCell>,
    ) -> Self {
        Self {
            engine,
            field,
            held,
            cell,
        }
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        if let Some(held) = self.held.value(py, self.field.name())? {
            return held
                .into_bound(py)
                .cast_into::<PyList>()
                .map_err(|_| self.held.refusal(py, self.field.name()));
        }
        with_spec!(self.field, S => host_list::<S>(&self.engine, py))
    }

    /// Apply `op`: to the held list when the attribute holds one, else to
    /// the state's list; a result the state cannot hold is held.
    fn apply<'py, R>(
        &self,
        py: Python<'py>,
        op: &dyn Fn(&Bound<'py, PyList>) -> PyResult<R>,
    ) -> PyResult<R> {
        let name = self.field.name();
        if let Some(held) = self.held.value(py, name)? {
            return match held.bind(py).cast::<PyList>() {
                Ok(list) => op(list),
                Err(_) => Err(self.held.refusal(py, name)),
            };
        }
        let written = with_spec!(self.field, S => mutate::<S, R>(&self.engine, py, op))?;
        match written {
            Written::Stored(out) => {
                self.cell
                    .note_record_state(name, has_items(&self.engine, self.field));
                Ok(out)
            }
            Written::Foreign(out, list) => {
                self.held.hold(py, name, list.as_any())?;
                self.cell.note_record_state(name, true);
                Ok(out)
            }
        }
    }
}

#[pymethods]
impl EngineStateList {
    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        if self.held.holds(py, self.field.name())? {
            return Ok(self.list(py)?.len());
        }
        Ok(with_spec!(self.field, S => S::load(&self.engine).len()))
    }

    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.as_any().get_item(key)
    }

    fn __setitem__<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
        value: &Bound<'py, PyAny>,
    ) -> PyResult<()> {
        self.apply(py, &|list| list.as_any().set_item(key, value))
    }

    fn __delitem__<'py>(&self, py: Python<'py>, key: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, &|list| list.as_any().del_item(key))
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.list(py)?.as_any().try_iter()?.into_any())
    }

    fn __reversed__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.call_method0("__reversed__")
    }

    fn __contains__<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<bool> {
        self.list(py)?.contains(item)
    }

    fn __richcmp__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
        op: CompareOp,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mine = self.list(py)?;
        // Another live list compares as the list it reads.
        let other = match other.cast::<EngineStateList>() {
            Ok(view) => view.get().list(py)?.into_any(),
            Err(_) => other.clone(),
        };
        mine.as_any().rich_compare(other, op)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.list(py)?.repr()?.to_string())
    }

    fn __add__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.as_any().add(other)
    }

    fn __iadd__<'py>(&self, py: Python<'py>, other: &Bound<'py, PyAny>) -> PyResult<()> {
        let items: Vec<Bound<'py, PyAny>> = other.try_iter()?.collect::<PyResult<_>>()?;
        self.apply(py, &|list| {
            for item in &items {
                list.append(item)?;
            }
            Ok(())
        })
    }

    fn append<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, &|list| list.append(item))
    }

    fn extend<'py>(&self, py: Python<'py>, items: &Bound<'py, PyAny>) -> PyResult<()> {
        let items: Vec<Bound<'py, PyAny>> = items.try_iter()?.collect::<PyResult<_>>()?;
        self.apply(py, &|list| {
            for item in &items {
                list.append(item)?;
            }
            Ok(())
        })
    }

    fn insert<'py>(&self, py: Python<'py>, index: isize, item: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, &|list| {
            list.call_method1("insert", (index, item))?;
            Ok(())
        })
    }

    fn remove<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, &|list| {
            list.call_method1("remove", (item,))?;
            Ok(())
        })
    }

    #[pyo3(signature = (index = -1))]
    fn pop<'py>(&self, py: Python<'py>, index: isize) -> PyResult<Py<PyAny>> {
        self.apply(py, &|list| Ok(list.call_method1("pop", (index,))?.unbind()))
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        self.apply(py, &|list| {
            list.call_method0("clear")?;
            Ok(())
        })
    }

    #[pyo3(signature = (*args))]
    fn index<'py>(
        &self,
        py: Python<'py>,
        args: &Bound<'py, pyo3::types::PyTuple>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.call_method1("index", args)
    }

    fn count<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.call_method1("count", (item,))
    }

    fn copy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.list(py)
    }

    fn reverse(&self, py: Python<'_>) -> PyResult<()> {
        self.apply(py, &|list| list.reverse())
    }

    #[pyo3(signature = (**kwargs))]
    fn sort<'py>(&self, py: Python<'py>, kwargs: Option<&Bound<'py, PyDict>>) -> PyResult<()> {
        self.apply(py, &|list| {
            list.call_method("sort", (), kwargs)?;
            Ok(())
        })
    }
}

// --- open_intents ------------------------------------------------------------

const INTENT_MODULE: &str = "protocore.runtime.intent";

/// `engine.open_intents` (`query_engine.py:1614`): the durable tool intent
/// records, `EngineState::open_intents`.
///
/// **One record, one object.** The pin's list holds the very records the
/// host made (`record = commit_intent(...); engine.open_intents.append(record);
/// settle_intent(record, result=...)` settles the engine's record) and the
/// turn changes them in place (`mark_dispatched(intent)`), which the host's
/// object then shows. Here the state holds the record, and a facade object
/// that was put into the list or read out of it is *attached* to it
/// ([`ATTACHED`]): the object's field reads take in the state's record first,
/// and an assignment to a field writes the record back into the state
/// (`mutable::Hooks`, installed on `IntentRecord` by the dispatch area). A
/// record is found by its operation and call id, which no lifecycle step
/// changes. A record the list no longer holds lets its object go: the object
/// keeps what it last showed, as the pin's record keeps what it was when it
/// left the list. Reading the list hands out the attached object again, so
/// `engine.open_intents[0] is record` holds.
///
/// What is not taken in: a change made inside a field's own value
/// (`record.reserved_result_ids.append(id)`), which no assignment reports.
pub(crate) struct OpenIntents;

/// An object standing for a record of an engine's list.
struct Attached {
    object: Py<PyAny>,
    engine: QueryEngine,
    /// `(operation_id, tool_call_id)` of the record.
    key: (String, String),
}

/// Every attached object. Held strongly; an object nothing else holds any
/// more cannot be told apart from a new one and is let go
/// ([`prune`]). The lock is never held while Python runs or the engine's
/// state is locked.
static ATTACHED: LevelLock<Vec<Attached>> = LevelLock::new(Level::Cell, Vec::new());

fn key_of(record: &IntentRecord) -> (String, String) {
    (record.operation_id.clone(), record.tool_call_id.clone())
}

/// Let go of the objects only the table holds; the caller drops what is
/// returned after the lock.
fn prune(_py: Python<'_>, all: &mut Vec<Attached>) -> Vec<Attached> {
    // SAFETY: the caller holds the GIL (`_py`), and the object is alive
    // (the table holds a reference).
    let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(all)
        .into_iter()
        .partition(|a| unsafe { pyo3::ffi::Py_REFCNT(a.object.as_ptr()) } <= 1);
    *all = kept;
    gone
}

fn attach(py: Python<'_>, engine: &QueryEngine, object: &Bound<'_, PyAny>, key: (String, String)) {
    let ptr = object.as_ptr();
    let gone = ATTACHED.with(|all| {
        let mut gone = prune(py, all);
        if let Some(at) = all.iter().position(|a| a.object.as_ptr() == ptr) {
            gone.push(all.remove(at));
        }
        all.push(Attached {
            object: object.clone().unbind(),
            engine: engine.clone(),
            key,
        });
        gone
    });
    drop(gone);
}

fn detach(object: &Bound<'_, PyAny>) {
    let ptr = object.as_ptr();
    let gone = ATTACHED.with(|all| {
        all.iter()
            .position(|a| a.object.as_ptr() == ptr)
            .map(|at| all.remove(at))
    });
    drop(gone);
}

/// The engine and key `object` is attached to.
fn attachment_of(object: &Bound<'_, PyAny>) -> Option<(QueryEngine, (String, String))> {
    let ptr = object.as_ptr();
    ATTACHED.with(|all| {
        all.iter()
            .find(|a| a.object.as_ptr() == ptr)
            .map(|a| (a.engine.clone(), a.key.clone()))
    })
}

/// The object attached to the record `key` of `engine`'s list.
fn attached_object<'py>(
    py: Python<'py>,
    engine: &QueryEngine,
    key: &(String, String),
) -> Option<Bound<'py, PyAny>> {
    ATTACHED.with(|all| {
        all.iter()
            .find(|a| a.engine.same(engine) && &a.key == key)
            .map(|a| a.object.bind(py).clone())
    })
}

fn find_record(engine: &QueryEngine, key: &(String, String)) -> Option<IntentRecord> {
    engine.with_state_host(|s| {
        s.open_intents
            .iter()
            .find(|r| r.operation_id == key.0 && r.tool_call_id == key.1)
            .cloned()
    })
}

/// `mutable::Hooks::refresh` of `IntentRecord`: the fields of the engine's
/// record the object stands for (the ones a lifecycle step changes are all
/// of them but `reserved_result_ids`, which no step changes and which keeps
/// its own object).
fn refresh_intent(object: &Bound<'_, PyAny>) -> crate::bind::contracts_stores::mutable::Refreshed {
    let Some((engine, key)) = attachment_of(object) else {
        return Ok(None);
    };
    let Some(record) = find_record(&engine, &key) else {
        detach(object);
        return Ok(None);
    };
    let py = object.py();
    let mut values: Vec<(String, Py<PyAny>)> = Vec::with_capacity(12);
    let mut put =
        |name: &str, value: Bound<'_, PyAny>| values.push((name.to_owned(), value.unbind()));
    put(
        "operation_id",
        PyString::new(py, &record.operation_id).into_any(),
    );
    put("tool_name", PyString::new(py, &record.tool_name).into_any());
    put(
        "tool_call_id",
        PyString::new(py, &record.tool_call_id).into_any(),
    );
    put("replay", PyString::new(py, &record.replay).into_any());
    put("repeat_safe", record.repeat_safe.into_bound_py_any(py)?);
    put("state", PyString::new(py, &record.state).into_any());
    put("outcome", PyString::new(py, &record.outcome).into_any());
    put("result", record.result.clone().into_bound_py_any(py)?);
    put(
        "arguments_fingerprint",
        PyString::new(py, &record.arguments_fingerprint).into_any(),
    );
    put(
        "pause_fingerprint",
        record.pause_fingerprint.clone().into_bound_py_any(py)?,
    );
    put("reported", record.reported.into_bound_py_any(py)?);
    put("_key", PyString::new(py, &record.key).into_any());
    Ok(Some(values))
}

/// `mutable::Hooks::written` of `IntentRecord`: the record the object
/// stands for becomes what the object holds now.
fn written_intent(
    object: &Bound<'_, PyAny>,
    values: crate::bind::contracts_stores::mutable::FieldValues<'_>,
) -> PyResult<()> {
    let Some((engine, key)) = attachment_of(object) else {
        return Ok(());
    };
    let py = object.py();
    let fields = PyDict::new(py);
    for (name, value) in values {
        match value {
            Some(value) => fields.set_item(name, value)?,
            None => {
                detach(object);
                return Err(refused(format!("an IntentRecord whose {name} was deleted")));
            }
        }
    }
    let record = match record_of_fields(&fields) {
        Ok(record) => record,
        Err(error) => {
            detach(object);
            return Err(error);
        }
    };
    let new_key = key_of(&record);
    let replaced = engine.with_state_host(|s| {
        match s
            .open_intents
            .iter_mut()
            .find(|r| r.operation_id == key.0 && r.tool_call_id == key.1)
        {
            Some(held) => {
                *held = record;
                true
            }
            None => false,
        }
    });
    if replaced {
        attach(py, &engine, object, new_key);
    } else {
        detach(object);
    }
    Ok(())
}

/// The hooks `IntentRecord` takes (`bind::dispatch::intent`).
pub(crate) const INTENT_HOOKS: crate::bind::contracts_stores::mutable::Hooks =
    crate::bind::contracts_stores::mutable::Hooks {
        refresh: refresh_intent,
        written: written_intent,
    };

fn refused(what: String) -> PyErr {
    UnbuiltError::new_err(format!(
        "{}.QueryEngine.open_intents cannot hold {what}: the native engine keeps the records \
         as typed state",
        super::MODULE
    ))
}

fn text(fields: &Bound<'_, PyDict>, name: &str) -> PyResult<String> {
    let value = field(fields, name)?;
    match value.cast::<PyString>() {
        Ok(text) => Ok(text.to_str()?.to_owned()),
        Err(_) => Err(refused(format!(
            "an IntentRecord whose {name} is a {}",
            value.get_type().name()?
        ))),
    }
}

fn field<'py>(fields: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    fields
        .get_item(name)?
        .ok_or_else(|| refused(format!("an IntentRecord without {name}")))
}

fn optional_text(fields: &Bound<'_, PyDict>, name: &str) -> PyResult<Option<String>> {
    if field(fields, name)?.is_none() {
        Ok(None)
    } else {
        text(fields, name).map(Some)
    }
}

fn flag(fields: &Bound<'_, PyDict>, name: &str) -> PyResult<bool> {
    let value = field(fields, name)?;
    value.extract::<bool>().map_err(|_| {
        refused(format!(
            "an IntentRecord whose {name} is a {}",
            value
                .get_type()
                .name()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ))
    })
}

/// The record of a facade record's fields, each of its declared type.
fn record_of_fields(fields: &Bound<'_, PyDict>) -> PyResult<IntentRecord> {
    let reserved_value = field(fields, "reserved_result_ids")?;
    let reserved = match reserved_value.cast::<PyList>() {
        Ok(list) => list
            .iter()
            .map(|id| match id.cast::<PyString>() {
                Ok(id) => Ok(id.to_str()?.to_owned()),
                Err(_) => Err(refused(format!(
                    "an IntentRecord whose reserved_result_ids hold a {}",
                    id.get_type().name()?
                ))),
            })
            .collect::<PyResult<Vec<_>>>()?,
        Err(_) => {
            return Err(refused(format!(
                "an IntentRecord whose reserved_result_ids is a {}",
                reserved_value.get_type().name()?
            )));
        }
    };
    Ok(IntentRecord {
        operation_id: text(fields, "operation_id")?,
        tool_name: text(fields, "tool_name")?,
        tool_call_id: text(fields, "tool_call_id")?,
        reserved_result_ids: reserved,
        replay: text(fields, "replay")?,
        repeat_safe: flag(fields, "repeat_safe")?,
        state: text(fields, "state")?,
        outcome: text(fields, "outcome")?,
        result: optional_text(fields, "result")?,
        arguments_fingerprint: text(fields, "arguments_fingerprint")?,
        pause_fingerprint: optional_text(fields, "pause_fingerprint")?,
        reported: flag(fields, "reported")?,
        key: text(fields, "_key")?,
    })
}

/// The names of the record's fields, in the pin's order.
const INTENT_FIELDS: [&str; 13] = [
    "operation_id",
    "tool_name",
    "tool_call_id",
    "reserved_result_ids",
    "replay",
    "repeat_safe",
    "state",
    "outcome",
    "result",
    "arguments_fingerprint",
    "pause_fingerprint",
    "reported",
    "_key",
];

impl ListSpec for OpenIntents {
    type Item = IntentRecord;

    fn load(engine: &QueryEngine) -> Vec<IntentRecord> {
        engine.with_state_host(|s| s.open_intents.clone())
    }

    fn store_if(engine: &QueryEngine, seen: &[IntentRecord], new: Vec<IntentRecord>) -> bool {
        engine.with_state_host(|s| {
            if s.open_intents.as_slice() == seen {
                s.open_intents = new;
                true
            } else {
                false
            }
        })
    }

    fn store(engine: &QueryEngine, new: Vec<IntentRecord>) {
        engine.with_state_host(|s| s.open_intents = new);
    }

    /// The object attached to the record, else a new facade `IntentRecord`
    /// with the record's fields, attached.
    fn to_host<'py>(
        py: Python<'py>,
        engine: &QueryEngine,
        record: &IntentRecord,
    ) -> PyResult<Bound<'py, PyAny>> {
        let key = key_of(record);
        if let Some(object) = attached_object(py, engine, &key) {
            return Ok(object);
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("operation_id", &record.operation_id)?;
        kwargs.set_item("tool_name", &record.tool_name)?;
        kwargs.set_item("tool_call_id", &record.tool_call_id)?;
        kwargs.set_item(
            "reserved_result_ids",
            PyList::new(py, &record.reserved_result_ids)?,
        )?;
        kwargs.set_item("replay", &record.replay)?;
        kwargs.set_item("repeat_safe", record.repeat_safe)?;
        kwargs.set_item("state", &record.state)?;
        kwargs.set_item("outcome", &record.outcome)?;
        kwargs.set_item("result", &record.result)?;
        kwargs.set_item("arguments_fingerprint", &record.arguments_fingerprint)?;
        kwargs.set_item("pause_fingerprint", &record.pause_fingerprint)?;
        kwargs.set_item("reported", record.reported)?;
        let made = facade_attr(py, INTENT_MODULE, "IntentRecord")?.call((), Some(&kwargs))?;
        if !record.key.is_empty() {
            made.setattr("_key", &record.key)?;
        }
        attach(py, engine, &made, key);
        Ok(made)
    }

    /// The record of a facade `IntentRecord`, field by field.
    fn from_host(item: &Bound<'_, PyAny>) -> PyResult<IntentRecord> {
        let py = item.py();
        let class = facade_attr(py, INTENT_MODULE, "IntentRecord")?;
        if !item.is_instance(&class)? {
            return Err(refused(format!("a {}", item.get_type().name()?)));
        }
        let fields = PyDict::new(py);
        for name in INTENT_FIELDS {
            fields.set_item(name, item.getattr(name)?)?;
        }
        record_of_fields(&fields)
    }

    fn stored(engine: &QueryEngine, objects: &[Bound<'_, PyAny>], items: &[IntentRecord]) {
        for (object, record) in objects.iter().zip(items) {
            attach(object.py(), engine, object, key_of(record));
        }
    }
}

// --- the run's continuity records --------------------------------------------
//
// `active_rule_paths`, `discovered_rules`, `session_grants`, `profile_audit`,
// `usage_rows`, `lanes` and `spans` (`query_engine.py:1607-1617`): records
// the caller owns and reads back, the engine state's fields of the same
// names. The pin's code only assigns these lists and appends to them
// (`correctness_bind.py:35`, `:116`; `query.py:1405`, `:1431`); an item read
// out of one is a new object of the state's record, so a change made inside
// an item read (`engine.spans[0].attributes[k] = v`) does not reach the
// state - an item is changed by putting it back. An item of another type than
// the record's is refused with `UnbuiltError`.

/// What a continuity list says when it cannot hold an item.
fn cannot_hold(list: &str, item: &Bound<'_, PyAny>, why: &str) -> PyErr {
    UnbuiltError::new_err(format!(
        "{}.QueryEngine.{list} cannot hold a {} ({why}): the native engine keeps the list as \
         typed state",
        super::MODULE,
        item.get_type()
            .name()
            .map(|n| n.to_string())
            .unwrap_or_default()
    ))
}

/// `item` as an instance of the facade's `module.class`, or the refusal.
fn instance_of(list: &str, item: &Bound<'_, PyAny>, module: &str, class: &str) -> PyResult<()> {
    if item.is_instance(&facade_attr(item.py(), module, class)?)? {
        Ok(())
    } else {
        Err(cannot_hold(list, item, &format!("not a {class}")))
    }
}

fn attr_str(list: &str, item: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    let value = item.getattr(name)?;
    match value.cast::<PyString>() {
        Ok(text) => Ok(text.to_str()?.to_owned()),
        Err(_) => Err(cannot_hold(list, item, &format!("{name} is not a str"))),
    }
}

fn attr_opt_str(list: &str, item: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<String>> {
    if item.getattr(name)?.is_none() {
        Ok(None)
    } else {
        attr_str(list, item, name).map(Some)
    }
}

fn attr_int(list: &str, item: &Bound<'_, PyAny>, name: &str) -> PyResult<i64> {
    let value = item.getattr(name)?;
    if value.is_instance_of::<pyo3::types::PyBool>() {
        return Err(cannot_hold(list, item, &format!("{name} is a bool")));
    }
    value
        .extract::<i64>()
        .map_err(|_| cannot_hold(list, item, &format!("{name} is not an int")))
}

fn attr_bool(list: &str, item: &Bound<'_, PyAny>, name: &str) -> PyResult<bool> {
    item.getattr(name)?
        .extract::<bool>()
        .map_err(|_| cannot_hold(list, item, &format!("{name} is not a bool")))
}

fn json_map(
    list: &str,
    item: &Bound<'_, PyAny>,
    value: &Bound<'_, PyAny>,
) -> PyResult<serde_json::Map<String, serde_json::Value>> {
    if !value.is_instance_of::<PyDict>() {
        return Err(cannot_hold(list, item, "not a dict"));
    }
    pythonize::depythonize(value).map_err(|e| cannot_hold(list, item, &e.to_string()))
}

/// A spec whose list is the engine state's field `$field` of `$item`s.
macro_rules! state_field_spec {
    ($spec:ident, $item:ty, $field:ident) => {
        pub(crate) struct $spec;

        impl $spec {
            fn load_field(engine: &QueryEngine) -> Vec<$item> {
                engine.with_state_host(|s| s.$field.clone())
            }
            fn store_if_field(engine: &QueryEngine, seen: &[$item], new: Vec<$item>) -> bool {
                engine.with_state_host(|s| {
                    if s.$field.as_slice() == seen {
                        s.$field = new;
                        true
                    } else {
                        false
                    }
                })
            }
            fn store_field(engine: &QueryEngine, new: Vec<$item>) {
                engine.with_state_host(|s| s.$field = new);
            }
        }
    };
}

/// The [`ListSpec`] of a `state_field_spec!` with its two conversions.
macro_rules! state_list_spec {
    ($spec:ident, $item:ty, $to:expr, $from:expr) => {
        impl ListSpec for $spec {
            type Item = $item;

            fn load(engine: &QueryEngine) -> Vec<$item> {
                Self::load_field(engine)
            }
            fn store_if(engine: &QueryEngine, seen: &[$item], new: Vec<$item>) -> bool {
                Self::store_if_field(engine, seen, new)
            }
            fn store(engine: &QueryEngine, new: Vec<$item>) {
                Self::store_field(engine, new)
            }
            fn to_host<'py>(
                py: Python<'py>,
                _engine: &QueryEngine,
                item: &$item,
            ) -> PyResult<Bound<'py, PyAny>> {
                #[allow(
                    clippy::redundant_closure_call,
                    reason = "the conversion, given inline"
                )]
                ($to)(py, item)
            }
            fn from_host(item: &Bound<'_, PyAny>) -> PyResult<$item> {
                #[allow(
                    clippy::redundant_closure_call,
                    reason = "the conversion, given inline"
                )]
                ($from)(item)
            }
            fn stored(_: &QueryEngine, _: &[Bound<'_, PyAny>], _: &[$item]) {}
        }
    };
}

/// A facade record of `module.class` made with `kwargs`.
fn made<'py>(
    py: Python<'py>,
    module: &str,
    class: &str,
    kwargs: &Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, module, class)?.call((), Some(kwargs))
}

use protocore::runtime::lanes::Lane;
use protocore::runtime::permission_widen::CommandGrant;
use protocore::runtime::rules_activation::RuleFile;
use protocore::runtime::telemetry::Span;
use protocore::runtime::usage_ledger::UsageRow;

const RULES_MODULE: &str = "protocore.runtime.rules_activation";
const WIDEN_MODULE: &str = "protocore.runtime.permission_widen";
const LEDGER_MODULE: &str = "protocore.runtime.usage_ledger";
const LANES_MODULE: &str = "protocore.runtime.lanes";
const TELEMETRY_MODULE: &str = "protocore.runtime.telemetry";

state_field_spec!(ActiveRulePaths, String, active_rule_paths);
state_list_spec!(
    ActiveRulePaths,
    String,
    |py: Python<'py>, path: &String| -> PyResult<Bound<'py, PyAny>> {
        Ok(PyString::new(py, path).into_any())
    },
    |item: &Bound<'_, PyAny>| -> PyResult<String> {
        match item.cast::<PyString>() {
            Ok(text) => Ok(text.to_str()?.to_owned()),
            Err(_) => Err(cannot_hold("active_rule_paths", item, "not a str")),
        }
    }
);

state_field_spec!(DiscoveredRules, RuleFile, discovered_rules);
state_list_spec!(
    DiscoveredRules,
    RuleFile,
    |py: Python<'py>, rule: &RuleFile| -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("path", &rule.path)?;
        kwargs.set_item("body", &rule.body)?;
        kwargs.set_item("origin", &rule.origin)?;
        made(py, RULES_MODULE, "RuleFile", &kwargs)
    },
    |item: &Bound<'_, PyAny>| -> PyResult<RuleFile> {
        const LIST: &str = "discovered_rules";
        instance_of(LIST, item, RULES_MODULE, "RuleFile")?;
        Ok(RuleFile {
            path: attr_str(LIST, item, "path")?,
            body: attr_str(LIST, item, "body")?,
            origin: attr_str(LIST, item, "origin")?,
        })
    }
);

state_field_spec!(SessionGrants, CommandGrant, session_grants);
state_list_spec!(
    SessionGrants,
    CommandGrant,
    |py: Python<'py>, grant: &CommandGrant| -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("kind", &grant.kind)?;
        kwargs.set_item("value", &grant.value)?;
        made(py, WIDEN_MODULE, "CommandGrant", &kwargs)
    },
    |item: &Bound<'_, PyAny>| -> PyResult<CommandGrant> {
        const LIST: &str = "session_grants";
        instance_of(LIST, item, WIDEN_MODULE, "CommandGrant")?;
        Ok(CommandGrant::new(
            attr_str(LIST, item, "kind")?,
            attr_str(LIST, item, "value")?,
        ))
    }
);

state_field_spec!(ProfileAudit, serde_json::Map<String, serde_json::Value>, profile_audit);
state_list_spec!(
    ProfileAudit,
    serde_json::Map<String, serde_json::Value>,
    |py: Python<'py>, row: &serde_json::Map<String, serde_json::Value>| -> PyResult<Bound<'py, PyAny>> {
        Ok(pythonize::pythonize(py, row)?)
    },
    |item: &Bound<'_, PyAny>| -> PyResult<serde_json::Map<String, serde_json::Value>> {
        json_map("profile_audit", item, item)
    }
);

state_field_spec!(UsageRows, UsageRow, usage_rows);
state_list_spec!(
    UsageRows,
    UsageRow,
    |py: Python<'py>, row: &UsageRow| -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("seq", row.seq)?;
        kwargs.set_item("kind", &row.kind)?;
        kwargs.set_item("run_id", &row.run_id)?;
        kwargs.set_item("operation_id", &row.operation_id)?;
        kwargs.set_item("input_tokens", row.input_tokens)?;
        kwargs.set_item("output_tokens", row.output_tokens)?;
        kwargs.set_item("success", row.success)?;
        made(py, LEDGER_MODULE, "UsageRow", &kwargs)
    },
    |item: &Bound<'_, PyAny>| -> PyResult<UsageRow> {
        const LIST: &str = "usage_rows";
        instance_of(LIST, item, LEDGER_MODULE, "UsageRow")?;
        Ok(UsageRow {
            seq: attr_int(LIST, item, "seq")?,
            kind: attr_str(LIST, item, "kind")?,
            run_id: attr_str(LIST, item, "run_id")?,
            operation_id: attr_opt_str(LIST, item, "operation_id")?,
            input_tokens: attr_int(LIST, item, "input_tokens")?,
            output_tokens: attr_int(LIST, item, "output_tokens")?,
            success: attr_bool(LIST, item, "success")?,
        })
    }
);

state_field_spec!(Lanes, Lane, lanes);
state_list_spec!(
    Lanes,
    Lane,
    |py: Python<'py>, lane: &Lane| -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("lane_id", &lane.lane_id)?;
        kwargs.set_item("cursor", lane.cursor)?;
        kwargs.set_item("model", &lane.model)?;
        kwargs.set_item("toolset", pyo3::types::PyTuple::new(py, &lane.toolset)?)?;
        kwargs.set_item("locked_by", &lane.locked_by)?;
        kwargs.set_item("diverged", lane.diverged)?;
        made(py, LANES_MODULE, "Lane", &kwargs)
    },
    |item: &Bound<'_, PyAny>| -> PyResult<Lane> {
        const LIST: &str = "lanes";
        instance_of(LIST, item, LANES_MODULE, "Lane")?;
        let toolset = item
            .getattr("toolset")?
            .try_iter()?
            .map(|name| {
                let name = name?;
                match name.cast::<PyString>() {
                    Ok(text) => Ok(text.to_str()?.to_owned()),
                    Err(_) => Err(cannot_hold(LIST, item, "toolset holds a non-str")),
                }
            })
            .collect::<PyResult<Vec<_>>>()?;
        Ok(Lane {
            lane_id: attr_str(LIST, item, "lane_id")?,
            cursor: attr_int(LIST, item, "cursor")?,
            model: attr_str(LIST, item, "model")?,
            toolset,
            locked_by: attr_opt_str(LIST, item, "locked_by")?,
            diverged: attr_bool(LIST, item, "diverged")?,
        })
    }
);

state_field_spec!(Spans, Span, spans);
state_list_spec!(
    Spans,
    Span,
    |py: Python<'py>, span: &Span| -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("name", &span.name)?;
        kwargs.set_item("attributes", pythonize::pythonize(py, &span.attributes)?)?;
        made(py, TELEMETRY_MODULE, "Span", &kwargs)
    },
    |item: &Bound<'_, PyAny>| -> PyResult<Span> {
        const LIST: &str = "spans";
        instance_of(LIST, item, TELEMETRY_MODULE, "Span")?;
        Ok(Span {
            name: attr_str(LIST, item, "name")?,
            attributes: json_map(LIST, item, &item.getattr("attributes")?)?,
        })
    }
);

/// A spec over the queue `live_queues.$field`.
macro_rules! state_field_queue {
    ($spec:ident, $field:ident, $name:literal) => {
        pub(crate) struct $spec;

        impl ListSpec for $spec {
            type Item = QueueEntry;

            fn load(engine: &QueryEngine) -> Vec<QueueEntry> {
                engine.with_state_host(|s| s.live_queues.$field.clone())
            }
            fn store_if(engine: &QueryEngine, seen: &[QueueEntry], new: Vec<QueueEntry>) -> bool {
                engine.with_state_host(|s| {
                    if s.live_queues.$field.as_slice() == seen {
                        s.live_queues.$field = new;
                        true
                    } else {
                        false
                    }
                })
            }
            fn store(engine: &QueryEngine, new: Vec<QueueEntry>) {
                engine.with_state_host(|s| s.live_queues.$field = new);
            }
            fn to_host<'py>(
                py: Python<'py>,
                _engine: &QueryEngine,
                entry: &QueueEntry,
            ) -> PyResult<Bound<'py, PyAny>> {
                crate::bind::resume::queue_entry_to_py(py, entry)
            }
            fn from_host(item: &Bound<'_, PyAny>) -> PyResult<QueueEntry> {
                queue_entry(item, $name)
            }
            fn stored(_: &QueryEngine, _: &[Bound<'_, PyAny>], _: &[QueueEntry]) {}
        }
    };
}

// --- the live-control queues --------------------------------------------------
//
// `_steer_queue` and `_follow_up_queue` (`query_engine.py`, preserved): the
// engine state's `live_queues`, entries as the resume area reads and writes
// them (`bind::resume::live_control`). An entry the native queue cannot
// hold (an object that is neither a dict nor a `QueuedPrompt`) makes the
// list a held value, which the turn - a reader of the queues - refuses.

use protocore::runtime::live_control::QueueEntry;

fn queue_entry(item: &Bound<'_, PyAny>, list: &str) -> PyResult<QueueEntry> {
    match crate::bind::resume::queue_entry_of(item)? {
        QueueEntry::Other { .. } => Err(cannot_hold(list, item, "not a dict or a QueuedPrompt")),
        entry => Ok(entry),
    }
}

state_field_queue!(SteerQueue, steer, "_steer_queue");
state_field_queue!(FollowUpQueue, follow_up, "_follow_up_queue");
