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
//! The sequence is the attribute's list until the attribute is given
//! another one: `engine.open_intents is engine.open_intents`, and the
//! sequence outlives a re-arm, which keeps the list. After `h =
//! engine.open_intents; engine.open_intents = [...]` (or a resume, which
//! assigns the lists afresh) `h` is the engine's no more: it is a plain list
//! of the items it held then, as the pin's old list is, and the attribute
//! reads as a new sequence over the new list.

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
    /// The object standing for the item at `index`, made and put there when
    /// none is ([`super::items`]); a new object of the item for a list
    /// whose items stand for nothing.
    fn host_object<'py>(
        py: Python<'py>,
        engine: &QueryEngine,
        index: usize,
        item: &Self::Item,
    ) -> PyResult<Bound<'py, PyAny>> {
        let _ = index;
        Self::to_host(py, engine, item)
    }
    /// The list as `before` holds it.
    fn captured(before: &ListsBefore) -> &[Self::Item];
    /// The object that stood for `item` at `index` before the list was
    /// assigned afresh, let go of with the item's values; a new object of
    /// the item where none stood.
    fn let_go<'py>(
        py: Python<'py>,
        engine: &QueryEngine,
        index: usize,
        item: &Self::Item,
    ) -> PyResult<Bound<'py, PyAny>> {
        let _ = index;
        Self::to_host(py, engine, item)
    }
    /// Whether the list may hold `objects` (refused with the reason);
    /// called before they are written.
    fn admit(engine: &QueryEngine, objects: &[Bound<'_, PyAny>]) -> PyResult<()> {
        let _ = (engine, objects);
        Ok(())
    }
    /// Before a write of the list: what the objects standing in it show is
    /// read in from the state.
    fn before_write(py: Python<'_>, engine: &QueryEngine) -> PyResult<()> {
        let _ = (py, engine);
        Ok(())
    }
    /// After a write of the list: `objects` stand at their places, and an
    /// object the list no longer holds is let go of.
    fn after_write(
        py: Python<'_>,
        engine: &QueryEngine,
        objects: &[Bound<'_, PyAny>],
    ) -> PyResult<()> {
        let _ = (py, engine, objects);
        Ok(())
    }
}

/// The lists the sequence can stand for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
        .enumerate()
        .map(|(index, item)| S::host_object(py, engine, index, item))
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
        S::before_write(py, engine)?;
        let seen = S::load(engine);
        let list = host_list_of::<S>(py, engine, &seen)?;
        let out = op(&list)?;
        let (objects, new) = match items_of::<S>(list.as_any()) {
            Ok(read) => read,
            Err(error) if cannot_hold_item(py, &error) => return Ok(Written::Foreign(out, list)),
            Err(error) => return Err(error),
        };
        S::admit(engine, &objects)?;
        if S::store_if(engine, &seen, new.clone()) {
            S::stored(engine, &objects, &new);
            S::after_write(py, engine, &objects)?;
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
        S::admit(engine, &objects)?;
        S::before_write(value.py(), engine)?;
        S::store(engine, items.clone());
        S::stored(engine, &objects, &items);
        S::after_write(value.py(), engine, &objects)?;
        Ok(true)
    })
}

/// What an assignment of a builtin container to a list attribute copies
/// that the caller keeps: the list itself, or (`profile_audit`) a builtin
/// row of a list nothing else holds.
pub(crate) enum Copied {
    List,
    Row,
}

impl Copied {
    /// Announce the copy (`CopiedContainerWarning`).
    pub(crate) fn warn(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        match self {
            Copied::List => crate::surface::unbuilt::warn_copied(
                py,
                &format!("the list assigned to engine.{name}"),
                &format!("change engine.{name} itself, or assign the list again"),
            ),
            Copied::Row => warn_copied_row(py),
        }
    }
}

fn warn_copied_row(py: Python<'_>) -> PyResult<()> {
    crate::surface::unbuilt::warn_copied(
        py,
        "a dict put into engine.profile_audit",
        "put the changed row into engine.profile_audit in its place",
    )
}

/// Whether `engine.<field> = value` copies a builtin container the caller
/// keeps. `value` is the interpreter's operand, borrowed by every native
/// frame in between and not yet read: a temporary list (`[*q, x]`,
/// `list(...)`) is taken silently, as nothing can change it afterwards.
pub(crate) fn copied_on_assignment(
    field: ListField,
    value: &Bound<'_, PyAny>,
) -> PyResult<Option<Copied>> {
    let Ok(list) = value.cast_exact::<PyList>() else {
        return Ok(None);
    };
    if !crate::surface::unbuilt::is_callers_temporary(value) {
        return Ok(Some(Copied::List));
    }
    // The rows of a temporary list: held by the list alone unless the
    // caller keeps them.
    Ok(kept_rows(field, list.iter(), 1).then_some(Copied::Row))
}

/// Whether one of the `rows` handed to `profile_audit` is a builtin dict
/// someone besides the operation holds. Each row comes with the reference
/// the iteration gave, and `held` more the operation itself holds (the
/// temporary container it came in, the items collected from it).
fn kept_rows<'py>(
    field: ListField,
    rows: impl IntoIterator<Item = Bound<'py, PyAny>>,
    held: isize,
) -> bool {
    field == ListField::ProfileAudit
        && rows.into_iter().any(|row| {
            row.is_exact_instance_of::<PyDict>() && crate::rt::pyobj::refcnt(&row) > 1 + held
        })
}

/// Whether the items of `iterable`, collected into `items` by an operation
/// on `profile_audit` (`extend`, `+=`, a slice assignment), hold a builtin
/// row someone else keeps: every row when `iterable` is a list or tuple the
/// caller keeps, else a row whose count passes what the iteration and a
/// temporary container hold.
fn kept_items(field: ListField, iterable: &Bound<'_, PyAny>, items: &[Bound<'_, PyAny>]) -> bool {
    if field != ListField::ProfileAudit {
        return false;
    }
    let sequence = iterable.is_exact_instance_of::<PyList>()
        || iterable.is_exact_instance_of::<pyo3::types::PyTuple>();
    if sequence && !crate::surface::unbuilt::is_callers_temporary(iterable) {
        return items.iter().any(|row| row.is_exact_instance_of::<PyDict>());
    }
    // `items` holds one reference of each (and a temporary sequence one
    // more); the clone handed over is the iteration's.
    kept_rows(field, items.iter().cloned(), isize::from(sequence) + 1)
}

/// Whether `row`, the interpreter's operand of `append`/`insert`/an item
/// assignment of `profile_audit`, is a builtin dict the caller keeps.
fn kept_row(field: ListField, row: &Bound<'_, PyAny>) -> bool {
    field == ListField::ProfileAudit
        && row.is_exact_instance_of::<PyDict>()
        && !crate::surface::unbuilt::is_callers_temporary(row)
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
    /// The list this sequence became when the attribute was given another
    /// one: from then on the sequence is that plain list.
    own: crate::gc::TracedCell<Py<PyList>>,
    /// For a list the turn assigns afresh ([`replaced_epoch`]): the epoch
    /// of the engine's list this sequence stands for.
    epoch: u64,
}

// The plain list the sequence became, which holds whatever the host put in
// it (the sequence itself among them). The engine's state is the engine's
// and is visited by the engine (`QueryEngineCore`), not here. Frozen: a
// cycle is broken by the list's own clear.
crate::gc::gc_class!(EngineStateList { traverse: [own] });

/// For a list the reference's turn assigns afresh (`usage_rows`, the
/// live-control queues: `QueryEngine::replaced_lists`), its epoch now, the
/// list marked as handed out; `None` for any other list.
fn replaced_epoch(engine: &QueryEngine, field: ListField) -> Option<u64> {
    engine.replaced_lists(|r| {
        Some(match field {
            ListField::UsageRows => {
                r.usage_rows.watched = true;
                r.usage_rows.epoch
            }
            ListField::SteerQueue => {
                r.steer_queue.watched = true;
                r.steer_queue.epoch
            }
            ListField::FollowUpQueue => {
                r.follow_up_queue.watched = true;
                r.follow_up_queue.epoch
            }
            _ => return None,
        })
    })
}

/// The epoch of `field`'s list now, when the turn assigned it afresh since
/// `epoch`, with the items the list held then (taken: one sequence stands
/// for the old list).
fn replaced_since<'py>(
    py: Python<'py>,
    engine: &QueryEngine,
    field: ListField,
    epoch: u64,
) -> PyResult<Option<Bound<'py, PyList>>> {
    macro_rules! taken {
        ($slot:ident, $spec:ty) => {{
            let Some(before) = engine.replaced_lists(|r| {
                (r.$slot.epoch != epoch).then(|| r.$slot.before.take().unwrap_or_default())
            }) else {
                return Ok(None);
            };
            // The objects of the old list are the new list's at the same
            // places (`[*rows, row]` shares them), as on the pin.
            let objects = before
                .iter()
                .enumerate()
                .map(|(index, item)| <$spec>::host_object(py, engine, index, item))
                .collect::<PyResult<Vec<_>>>()?;
            Ok(Some(PyList::new(py, objects)?))
        }};
    }
    match field {
        ListField::UsageRows => taken!(usage_rows, UsageRows),
        ListField::SteerQueue => taken!(steer_queue, SteerQueue),
        ListField::FollowUpQueue => taken!(follow_up_queue, FollowUpQueue),
        _ => Ok(None),
    }
}

impl EngineStateList {
    pub(crate) fn new(
        engine: QueryEngine,
        field: ListField,
        held: Arc<Held>,
        cell: Arc<EngineCell>,
    ) -> Self {
        let epoch = replaced_epoch(&engine, field).unwrap_or(0);
        Self {
            engine,
            field,
            held,
            cell,
            own: crate::gc::TracedCell::new(),
            epoch,
        }
    }

    /// The turn assigned the list afresh since this sequence was handed
    /// out (`engine.usage_rows = append_usage(...)` on the pin): the
    /// sequence is the old list from now on, the engine's no more, as the
    /// host's old list is on the pin. Whether it is.
    pub(crate) fn settle_replaced(&self, py: Python<'_>) -> PyResult<bool> {
        if self.own.get().is_some() {
            return Ok(true);
        }
        match replaced_since(py, &self.engine, self.field, self.epoch)? {
            Some(old) => {
                self.let_go(py, old);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// The attribute is given another list: this sequence is `items` from
    /// now on, the engine's no more.
    pub(crate) fn let_go(&self, _py: Python<'_>, items: Bound<'_, PyList>) {
        let _ = self.own.set(items.unbind());
    }

    /// The items the sequence reads as now.
    pub(crate) fn content<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let list = self.list(py)?;
        PyList::new(py, list.iter())
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.settle_replaced(py)?;
        if let Some(own) = self.own.get() {
            return Ok(own.bind(py).clone());
        }
        if let Some(held) = self.held.value(py, self.field.name())? {
            return held
                .into_bound(py)
                .cast_into::<PyList>()
                .map_err(|_| self.held.refusal(py, self.field.name()));
        }
        with_spec!(self.field, S => host_list::<S>(&self.engine, py))
    }

    /// Announce a builtin row the caller keeps, copied into the state by
    /// the write that just ended (a held list keeps the row itself).
    fn announce_row(&self, py: Python<'_>, kept: bool) -> PyResult<()> {
        if !kept || self.own.get().is_some() || self.held.holds(py, self.field.name())? {
            return Ok(());
        }
        warn_copied_row(py)
    }

    /// Apply `op`: to the held list when the attribute holds one, else to
    /// the state's list; a result the state cannot hold is held.
    fn apply<'py, R>(
        &self,
        py: Python<'py>,
        op: &dyn Fn(&Bound<'py, PyList>) -> PyResult<R>,
    ) -> PyResult<R> {
        let name = self.field.name();
        self.settle_replaced(py)?;
        if let Some(own) = self.own.get() {
            return op(own.bind(py));
        }
        if let Some(held) = self.held.value(py, name)? {
            return match held.bind(py).cast::<PyList>() {
                Ok(list) => op(list),
                Err(_) => Err(self.held.refusal(py, name)),
            };
        }
        let written = with_spec!(self.field, S => mutate::<S, R>(&self.engine, py, op))?;
        match written {
            Written::Stored(out) => {
                // The snapshot carries the state's list: only a held value
                // is what it cannot carry.
                self.cell.note_record_state(name, false);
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
        if self.settle_replaced(py)? || self.held.holds(py, self.field.name())? {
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
        if self.field == ListField::ProfileAudit
            && key.is_instance_of::<pyo3::types::PySlice>()
            && let Ok(iterator) = value.try_iter()
        {
            // The rows are read once, here, and the slice is given them.
            let items: Vec<Bound<'py, PyAny>> = iterator.collect::<PyResult<_>>()?;
            let kept = kept_items(self.field, value, &items);
            let rows = PyList::new(py, &items)?;
            self.apply(py, &|list| list.as_any().set_item(key, &rows))?;
            return self.announce_row(py, kept);
        }
        let kept = kept_row(self.field, value);
        self.apply(py, &|list| list.as_any().set_item(key, value))?;
        self.announce_row(py, kept)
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
        self.extend(py, other)
    }

    fn append<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<()> {
        let kept = kept_row(self.field, item);
        self.apply(py, &|list| list.append(item))?;
        self.announce_row(py, kept)
    }

    fn extend<'py>(&self, py: Python<'py>, items: &Bound<'py, PyAny>) -> PyResult<()> {
        let iterable = items;
        let items: Vec<Bound<'py, PyAny>> = iterable.try_iter()?.collect::<PyResult<_>>()?;
        let kept = kept_items(self.field, iterable, &items);
        self.apply(py, &|list| {
            for item in &items {
                list.append(item)?;
            }
            Ok(())
        })?;
        self.announce_row(py, kept)
    }

    fn insert<'py>(&self, py: Python<'py>, index: isize, item: &Bound<'py, PyAny>) -> PyResult<()> {
        let kept = kept_row(self.field, item);
        self.apply(py, &|list| {
            list.call_method1("insert", (index, item))?;
            Ok(())
        })?;
        self.announce_row(py, kept)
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
/// A field's own container (`reserved_result_ids`) reads, on an attached
/// record, as a read-only list ([`super::frozen`]): a change made inside it
/// (`record.reserved_result_ids.append(id)`) could not reach the state, so it
/// is refused loudly, and a changed list assigned is written. A record one
/// list holds twice is one record: a field assigned is written to both. A
/// record another engine's list holds is refused with `UnbuiltError`: each
/// engine changes its own records as its turn goes, and the two could not
/// stay one record as the pin's object is.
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
fn prune(py: Python<'_>, all: &mut Vec<Attached>) -> Vec<Attached> {
    let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(all)
        .into_iter()
        .partition(|a| crate::rt::pyobj::refcnt(a.object.bind(py)) <= 1);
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
/// record the object stands for, `reserved_result_ids` read-only.
fn refresh_intent(object: &Bound<'_, PyAny>) -> crate::bind::contracts_stores::mutable::Refreshed {
    let Some((engine, key)) = attachment_of(object) else {
        return Ok(None);
    };
    let Some(record) = find_record(&engine, &key) else {
        release_record(object)?;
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
    put(
        "reserved_result_ids",
        super::frozen::freeze(
            PyList::new(py, &record.reserved_result_ids)?.into_any(),
            "protocore.runtime.intent.IntentRecord.reserved_result_ids of \
             protocore.runtime.query_engine.QueryEngine.open_intents",
        )?,
    );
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
        let mut replaced = false;
        for held in s
            .open_intents
            .iter_mut()
            .filter(|r| r.operation_id == key.0 && r.tool_call_id == key.1)
        {
            *held = record.clone();
            replaced = true;
        }
        replaced
    });
    if replaced {
        attach(py, &engine, object, new_key);
    } else {
        release_record(object)?;
    }
    Ok(())
}

/// `object` stands for no record any more: its `reserved_result_ids` is a
/// list of its own again.
fn release_record(object: &Bound<'_, PyAny>) -> PyResult<()> {
    detach(object);
    let ids = object.getattr("reserved_result_ids")?;
    if ids.is_instance_of::<PyList>() {
        let plain = PyList::new(object.py(), ids.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
        object.setattr("reserved_result_ids", plain)?;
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

/// A new facade `IntentRecord` with the record's fields.
fn made_record<'py>(py: Python<'py>, record: &IntentRecord) -> PyResult<Bound<'py, PyAny>> {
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
    Ok(made)
}

/// The record of a facade `IntentRecord`, field by field.
fn record_from_host(item: &Bound<'_, PyAny>) -> PyResult<IntentRecord> {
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
        let made = made_record(py, record)?;
        attach(py, engine, &made, key);
        Ok(made)
    }

    fn captured(before: &ListsBefore) -> &[IntentRecord] {
        &before.open_intents
    }

    fn let_go<'py>(
        py: Python<'py>,
        engine: &QueryEngine,
        _index: usize,
        record: &IntentRecord,
    ) -> PyResult<Bound<'py, PyAny>> {
        let made = made_record(py, record)?;
        let Some(object) = attached_object(py, engine, &key_of(record)) else {
            return Ok(made);
        };
        detach(&object);
        for name in INTENT_FIELDS {
            object.setattr(name, made.getattr(name)?)?;
        }
        Ok(object)
    }

    /// The record of a facade `IntentRecord`, field by field.
    fn from_host(item: &Bound<'_, PyAny>) -> PyResult<IntentRecord> {
        record_from_host(item)
    }

    fn stored(engine: &QueryEngine, objects: &[Bound<'_, PyAny>], items: &[IntentRecord]) {
        for (object, record) in objects.iter().zip(items) {
            attach(object.py(), engine, object, key_of(record));
        }
    }

    fn admit(engine: &QueryEngine, objects: &[Bound<'_, PyAny>]) -> PyResult<()> {
        for object in objects {
            if let Some((owner, _)) = attachment_of(object)
                && !owner.same(engine)
            {
                return Err(UnbuiltError::new_err(format!(
                    "{}.QueryEngine.open_intents cannot hold an IntentRecord another engine's \
                     open_intents holds: the native engines keep their records as typed state \
                     each, and one record of two engines would part; put a copy in, or take it \
                     out of the other engine's list first",
                    super::MODULE
                )));
            }
        }
        Ok(())
    }

    /// A record the list no longer holds is let go of.
    fn after_write(
        py: Python<'_>,
        engine: &QueryEngine,
        objects: &[Bound<'_, PyAny>],
    ) -> PyResult<()> {
        let gone: Vec<Bound<'_, PyAny>> = ATTACHED.with(|all| {
            all.iter()
                .filter(|a| a.engine.same(engine))
                .map(|a| a.object.bind(py).clone())
                .collect()
        });
        for object in gone {
            if !objects.iter().any(|kept| kept.is(&object)) {
                release_record(&object)?;
            }
        }
        Ok(())
    }
}

// --- the run's continuity records --------------------------------------------
//
// `active_rule_paths`, `discovered_rules`, `session_grants`, `profile_audit`,
// `usage_rows`, `lanes` and `spans` (`query_engine.py:1607-1617`): records
// the caller owns and reads back, the engine state's fields of the same
// names. An item of another type than the record's is refused with
// `UnbuiltError`.
//
// The items the pin changes in place - `UsageRow`, `Lane` and `Span`, whose
// lists `release_lane`, `mark_diverged` and the ledger work on - stand for
// their records ([`super::items`]): a field read or assigned on one is the
// state's record. A container inside a record read out of a list (a row of
// `profile_audit`, `Span.attributes`) is read-only ([`super::frozen`]): a
// change in it could not reach the state, so it is refused loudly. The
// frozen records (`RuleFile`, `CommandGrant`) and the paths are new objects
// of the state's records on each read.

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
    crate::types::pydantic::depythonize(value).map_err(|e| cannot_hold(list, item, &e.to_string()))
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
            fn captured_field(before: &ListsBefore) -> &[$item] {
                &before.$field
            }
            #[allow(dead_code, reason = "read by the lists whose items stand for records")]
            fn item_at(engine: &QueryEngine, index: usize) -> Option<$item> {
                engine.with_state_host(|s| s.$field.get(index).cloned())
            }
            #[allow(dead_code, reason = "read by the lists whose items stand for records")]
            fn store_at(engine: &QueryEngine, index: usize, item: $item) {
                engine.with_state_host(|s| {
                    if let Some(held) = s.$field.get_mut(index) {
                        *held = item;
                    }
                });
            }
        }
    };
}

/// The [`ListSpec`] of a `state_field_spec!` with its two conversions.
macro_rules! state_list_spec {
    ($spec:ident, $item:ty, $to:expr, $from:expr) => {
        state_list_spec!(@impl $spec, $item, $to, $from, {});
    };
    ($spec:ident, $item:ty, $to:expr, $from:expr, attached) => {
        state_list_spec!(@impl $spec, $item, $to, $from, {
            fn host_object<'py>(
                py: Python<'py>,
                engine: &QueryEngine,
                index: usize,
                item: &$item,
            ) -> PyResult<Bound<'py, PyAny>> {
                record_object::<Self>(py, engine, index, item)
            }
            fn before_write(py: Python<'_>, engine: &QueryEngine) -> PyResult<()> {
                read_in::<Self>(py, engine)
            }
            fn after_write(
                py: Python<'_>,
                engine: &QueryEngine,
                objects: &[Bound<'_, PyAny>],
            ) -> PyResult<()> {
                settle::<Self>(py, engine, objects)
            }
            fn let_go<'py>(
                py: Python<'py>,
                engine: &QueryEngine,
                index: usize,
                item: &$item,
            ) -> PyResult<Bound<'py, PyAny>> {
                let_go_record::<Self>(py, engine, index, item)
            }
        });
    };
    ($spec:ident, $item:ty, $to:expr, $from:expr, remembered) => {
        state_list_spec!(@impl $spec, $item, $to, $from, {
            fn host_object<'py>(
                py: Python<'py>,
                engine: &QueryEngine,
                index: usize,
                item: &$item,
            ) -> PyResult<Bound<'py, PyAny>> {
                remembered_object::<Self>(py, engine, ListField::$spec, index, item)
            }
            fn after_write(
                py: Python<'_>,
                engine: &QueryEngine,
                objects: &[Bound<'_, PyAny>],
            ) -> PyResult<()> {
                remember_all(py, engine, ListField::$spec, objects);
                Ok(())
            }
        });
    };
    (@impl $spec:ident, $item:ty, $to:expr, $from:expr, { $($extra:tt)* }) => {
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
            fn captured(before: &ListsBefore) -> &[$item] {
                Self::captured_field(before)
            }
            $($extra)*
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
use protocore::runtime::permission_widen::{CommandGrant, SessionGrant};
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
    },
    remembered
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
    },
    remembered
);

state_field_spec!(SessionGrants, SessionGrant, session_grants);
state_list_spec!(
    SessionGrants,
    SessionGrant,
    |py: Python<'py>, item: &SessionGrant| -> PyResult<Bound<'py, PyAny>> {
        match item {
            SessionGrant::Grant(grant) => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("kind", &grant.kind)?;
                kwargs.set_item("value", &grant.value)?;
                made(py, WIDEN_MODULE, "CommandGrant", &kwargs)
            }
            // What a snapshot carried that is not a row (`:373-376`).
            SessionGrant::Value(value) => Ok(crate::types::pydantic::to_py(py, value)?),
            _ => unreachable!("the items of the engine's grants"),
        }
    },
    |item: &Bound<'_, PyAny>| -> PyResult<SessionGrant> {
        const LIST: &str = "session_grants";
        if plain_data(item) {
            let value: serde_json::Value = crate::types::pydantic::depythonize(item)
                .map_err(|e| cannot_hold(LIST, item, &e.to_string()))?;
            return Ok(SessionGrant::Value(value));
        }
        instance_of(LIST, item, WIDEN_MODULE, "CommandGrant")?;
        Ok(CommandGrant::new(
            attr_str(LIST, item, "kind")?,
            attr_str(LIST, item, "value")?,
        )
        .into())
    },
    remembered
);

/// A value of a builtin JSON type itself (`str`, `int`, `float`, `bool`,
/// `None`, `list`, `dict`): held as data, read back as an equal value.
fn plain_data(item: &Bound<'_, PyAny>) -> bool {
    use pyo3::types::{PyBool, PyFloat, PyInt};
    item.is_none()
        || item.is_exact_instance_of::<PyString>()
        || item.is_exact_instance_of::<PyInt>()
        || item.is_exact_instance_of::<PyBool>()
        || item.is_exact_instance_of::<PyFloat>()
        || item.is_exact_instance_of::<PyList>()
        || item.is_exact_instance_of::<PyDict>()
}

state_field_spec!(ProfileAudit, serde_json::Map<String, serde_json::Value>, profile_audit);
state_list_spec!(
    ProfileAudit,
    serde_json::Map<String, serde_json::Value>,
    |py: Python<'py>, row: &serde_json::Map<String, serde_json::Value>| -> PyResult<Bound<'py, PyAny>> {
        super::frozen::freeze(
            crate::types::pydantic::to_py(py, row)?,
            "a row of protocore.runtime.query_engine.QueryEngine.profile_audit",
        )
    },
    |item: &Bound<'_, PyAny>| -> PyResult<serde_json::Map<String, serde_json::Value>> {
        // A builtin row the caller keeps is announced where it is handed
        // over (`kept_rows`), where its count still says who holds it.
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
    },
    attached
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
    },
    attached
);

state_field_spec!(Spans, Span, spans);
state_list_spec!(
    Spans,
    Span,
    |py: Python<'py>, span: &Span| -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("name", &span.name)?;
        kwargs.set_item(
            "attributes",
            crate::types::pydantic::to_py(py, &span.attributes)?,
        )?;
        made(py, TELEMETRY_MODULE, "Span", &kwargs)
    },
    |item: &Bound<'_, PyAny>| -> PyResult<Span> {
        const LIST: &str = "spans";
        instance_of(LIST, item, TELEMETRY_MODULE, "Span")?;
        Ok(Span {
            name: attr_str(LIST, item, "name")?,
            attributes: json_map(LIST, item, &item.getattr("attributes")?)?,
        })
    },
    attached
);

// --- the frozen items read as the same object ---------------------------------

/// The object read for `item` at `index` before, while it still stands for
/// `item`; otherwise a new one, remembered there. The pin's list holds its
/// objects, so `engine.discovered_rules[0] is engine.discovered_rules[0]`
/// and an item put in is the item read back; a frozen item cannot change,
/// so the object stands for the state's value as long as they are equal.
fn remembered_object<'py, S: ListSpec>(
    py: Python<'py>,
    engine: &QueryEngine,
    field: ListField,
    index: usize,
    item: &S::Item,
) -> PyResult<Bound<'py, PyAny>> {
    if let Some(object) = super::items::object_at(py, engine, field, index)
        && S::from_host(&object).is_ok_and(|held| &held == item)
    {
        return Ok(object);
    }
    let made = S::to_host(py, engine, item)?;
    super::items::place(py, engine, field, index, &made);
    Ok(made)
}

/// `objects` are the list now: each is remembered at its place.
fn remember_all(
    py: Python<'_>,
    engine: &QueryEngine,
    field: ListField,
    objects: &[Bound<'_, PyAny>],
) {
    let placed: Vec<Option<Bound<'_, PyAny>>> = objects.iter().cloned().map(Some).collect();
    super::items::place_all(py, engine, field, &placed);
}

// --- the records that stand for the state's ----------------------------------

/// A continuity list whose items stand for its records ([`super::items`]).
pub(crate) trait StandsFor: ListSpec {
    const FIELD: ListField;
    const MODULE: &'static str;
    const CLASS: &'static str;
    /// The record's fields, in the dataclass's order.
    const FIELDS: &'static [&'static str];
    /// The fields that hold a container, read-only on a record of the list.
    const NESTED: &'static [&'static str];
    fn item_at(engine: &QueryEngine, index: usize) -> Option<Self::Item>;
    fn store_at(engine: &QueryEngine, index: usize, item: Self::Item);
}

/// The object standing at `index`, or a new one of `item` put there.
fn record_object<'py, S: StandsFor>(
    py: Python<'py>,
    engine: &QueryEngine,
    index: usize,
    item: &S::Item,
) -> PyResult<Bound<'py, PyAny>> {
    if let Some(object) = super::items::object_at(py, engine, S::FIELD, index) {
        return Ok(object);
    }
    let made = S::to_host(py, engine, item)?;
    super::items::place(py, engine, S::FIELD, index, &made);
    Ok(made)
}

/// Every object standing in the list takes in its record, so one the write
/// lets go of keeps the record as it was.
fn read_in<S: StandsFor>(py: Python<'_>, engine: &QueryEngine) -> PyResult<()> {
    for object in super::items::objects_of(py, engine, S::FIELD) {
        object.getattr(S::FIELDS[0])?;
    }
    Ok(())
}

/// `objects` are the list now: each stands at its place, and one the list
/// no longer holds is let go of, its containers its own again.
fn settle<S: StandsFor>(
    py: Python<'_>,
    engine: &QueryEngine,
    objects: &[Bound<'_, PyAny>],
) -> PyResult<()> {
    let class = facade_attr(py, S::MODULE, S::CLASS)?;
    let gone: Vec<Bound<'_, PyAny>> = super::items::objects_of(py, engine, S::FIELD)
        .into_iter()
        .filter(|old| !objects.iter().any(|new| new.is(old)))
        .collect();
    let mut placed = Vec::with_capacity(objects.len());
    for object in objects {
        placed.push(object.is_instance(&class)?.then(|| object.clone()));
    }
    super::items::place_all(py, engine, S::FIELD, &placed);
    for object in gone {
        if super::items::places(&object).is_empty() {
            thaw::<S>(&object)?;
        }
    }
    Ok(())
}

/// The containers of an object that stands for no record any more: plain
/// copies the host may change.
fn thaw<S: StandsFor>(object: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = object.py();
    for name in S::NESTED {
        let value = object.getattr(*name)?;
        let plain = py.import("copy")?.getattr("deepcopy")?.call1((value,))?;
        object.setattr(*name, plain)?;
    }
    Ok(())
}

/// The object that stood at `index` let go of with `item`'s values, or a
/// new object of `item`.
fn let_go_record<'py, S: StandsFor>(
    py: Python<'py>,
    engine: &QueryEngine,
    index: usize,
    item: &S::Item,
) -> PyResult<Bound<'py, PyAny>> {
    let made = S::to_host(py, engine, item)?;
    let Some(object) = super::items::object_at(py, engine, S::FIELD, index) else {
        return Ok(made);
    };
    super::items::release_at(engine, S::FIELD, index);
    if super::items::places(&object).is_empty() {
        for name in S::FIELDS {
            object.setattr(*name, made.getattr(*name)?)?;
        }
    }
    Ok(object)
}

/// `Hooks::refresh` of the record class of `S`: the fields of the record the
/// object stands for, its containers read-only.
fn refresh_record<S: StandsFor>(
    object: &Bound<'_, PyAny>,
) -> crate::bind::contracts_stores::mutable::Refreshed {
    let Some((engine, _, index)) = super::items::places(object).into_iter().next() else {
        return Ok(None);
    };
    let Some(item) = S::item_at(&engine, index) else {
        return Ok(None);
    };
    let py = object.py();
    let fresh = S::to_host(py, &engine, &item)?;
    let mut values = Vec::with_capacity(S::FIELDS.len());
    for name in S::FIELDS {
        let mut value = fresh.getattr(*name)?;
        if S::NESTED.contains(name) {
            value = super::frozen::freeze(
                value,
                &format!(
                    "{}.{}.{name} of protocore.runtime.query_engine.QueryEngine.{}",
                    S::MODULE,
                    S::CLASS,
                    S::FIELD.name()
                ),
            )?;
        }
        values.push(((*name).to_owned(), value.unbind()));
    }
    Ok(Some(values))
}

/// `Hooks::written` of the record class of `S`: every record the object
/// stands for becomes what the object holds now, or the write is refused
/// with `UnbuiltError` when the record cannot hold it.
fn written_record<S: StandsFor>(
    object: &Bound<'_, PyAny>,
    values: crate::bind::contracts_stores::mutable::FieldValues<'_>,
) -> PyResult<()> {
    let places = super::items::places(object);
    if places.is_empty() {
        return Ok(());
    }
    let py = object.py();
    let kwargs = PyDict::new(py);
    for (name, value) in values {
        match value {
            Some(value) => kwargs.set_item(*name, value)?,
            None => {
                return Err(cannot_hold(
                    S::FIELD.name(),
                    object,
                    &format!("its {name} was deleted"),
                ));
            }
        }
    }
    let made = facade_attr(py, S::MODULE, S::CLASS)?.call((), Some(&kwargs))?;
    let item = S::from_host(&made)?;
    for (engine, _, index) in places {
        S::store_at(&engine, index, item.clone());
    }
    Ok(())
}

macro_rules! attached_spec {
    ($spec:ident, $field:ident, $module:expr, $class:literal, [$($name:literal),*], [$($nested:literal),*]) => {
        impl StandsFor for $spec {
            const FIELD: ListField = ListField::$field;
            const MODULE: &'static str = $module;
            const CLASS: &'static str = $class;
            const FIELDS: &'static [&'static str] = &[$($name),*];
            const NESTED: &'static [&'static str] = &[$($nested),*];
            fn item_at(engine: &QueryEngine, index: usize) -> Option<Self::Item> {
                Self::item_at(engine, index)
            }
            fn store_at(engine: &QueryEngine, index: usize, item: Self::Item) {
                Self::store_at(engine, index, item)
            }
        }
    };
}

attached_spec!(
    UsageRows,
    UsageRows,
    LEDGER_MODULE,
    "UsageRow",
    [
        "seq",
        "kind",
        "run_id",
        "operation_id",
        "input_tokens",
        "output_tokens",
        "success"
    ],
    []
);
attached_spec!(
    Lanes,
    Lanes,
    LANES_MODULE,
    "Lane",
    [
        "lane_id",
        "cursor",
        "model",
        "toolset",
        "locked_by",
        "diverged"
    ],
    []
);
attached_spec!(
    Spans,
    Spans,
    TELEMETRY_MODULE,
    "Span",
    ["name", "attributes"],
    ["attributes"]
);

/// Make the records of `usage_rows`, `lanes` and `spans` stand for the
/// engine's ([`super::items`]).
pub(crate) fn install_record_hooks() {
    use crate::bind::contracts_stores::mutable::Hooks;
    use crate::bind::policies::records::{PyLane, PySpan, PyUsageRow};
    let _ = PyUsageRow::hooks().set(Hooks {
        refresh: refresh_record::<UsageRows>,
        written: written_record::<UsageRows>,
    });
    let _ = PyLane::hooks().set(Hooks {
        refresh: refresh_record::<Lanes>,
        written: written_record::<Lanes>,
    });
    let _ = PySpan::hooks().set(Hooks {
        refresh: refresh_record::<Spans>,
        written: written_record::<Spans>,
    });
}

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
            fn captured(before: &ListsBefore) -> &[QueueEntry] {
                &before.$field
            }
        }
    };
}

// --- a resume --------------------------------------------------------------

/// An engine's lists as they were before a resume assigned them afresh.
pub(crate) struct ListsBefore {
    open_intents: Vec<IntentRecord>,
    active_rule_paths: Vec<String>,
    discovered_rules: Vec<RuleFile>,
    session_grants: Vec<SessionGrant>,
    profile_audit: Vec<serde_json::Map<String, serde_json::Value>>,
    usage_rows: Vec<UsageRow>,
    lanes: Vec<Lane>,
    spans: Vec<Span>,
    steer: Vec<QueueEntry>,
    follow_up: Vec<QueueEntry>,
}

impl ListsBefore {
    /// The lists of `engine` now.
    pub(crate) fn capture(engine: &QueryEngine) -> Self {
        engine.with_state_host(|s| Self {
            open_intents: s.open_intents.clone(),
            active_rule_paths: s.active_rule_paths.clone(),
            discovered_rules: s.discovered_rules.clone(),
            session_grants: s.session_grants.clone(),
            profile_audit: s.profile_audit.clone(),
            usage_rows: s.usage_rows.clone(),
            lanes: s.lanes.clone(),
            spans: s.spans.clone(),
            steer: s.live_queues.steer.clone(),
            follow_up: s.live_queues.follow_up.clone(),
        })
    }
}

/// Every list field.
const ALL_FIELDS: [ListField; 10] = [
    ListField::OpenIntents,
    ListField::ActiveRulePaths,
    ListField::DiscoveredRules,
    ListField::SessionGrants,
    ListField::ProfileAudit,
    ListField::UsageRows,
    ListField::Lanes,
    ListField::Spans,
    ListField::SteerQueue,
    ListField::FollowUpQueue,
];

/// A resume assigned every list afresh (`self.open_intents = [...]`, ...,
/// `query_engine.py:4088-4230`): the sequence of each list handed out so far
/// becomes a plain list of the items it held, those items are the engine's
/// no more and keep what they were, and each attribute reads as a new
/// sequence over the restored list. `objects` is the engine object's own
/// table, where the sequences are kept by name.
pub(crate) fn let_go_after_resume(
    py: Python<'_>,
    engine: &QueryEngine,
    objects: &Bound<'_, PyDict>,
    before: &ListsBefore,
) -> PyResult<()> {
    for field in ALL_FIELDS {
        let name = field.name();
        let list = with_spec!(field, S => {
            let items = S::captured(before);
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                out.push(S::let_go(py, engine, index, item)?);
            }
            PyList::new(py, out)?
        });
        if let Some(sequence) = objects.get_item(name)? {
            if let Ok(sequence) = sequence.cast::<EngineStateList>() {
                sequence.get().let_go(py, list);
            }
            objects.del_item(name)?;
        }
    }
    super::items::release_engine(engine);
    let gone: Vec<Bound<'_, PyAny>> = ATTACHED.with(|all| {
        all.iter()
            .filter(|a| a.engine.same(engine))
            .map(|a| a.object.bind(py).clone())
            .collect()
    });
    for object in gone {
        release_record(&object)?;
    }
    Ok(())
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

// --- a plain list assigned to a live-control queue ----------------------------
//
// On the pin `engine._steer_queue = q` makes `q` the queue: the host keeps
// appending to `q` and the turn reads what it appended, until the turn
// assigns the queue afresh (`engine._steer_queue = remaining`, every write
// of the reference's live control) and `q` is the engine's no more. Here the
// queue is the engine state's, so a plain list the host assigns is held as
// the attribute's value (the attribute reads `q` itself) and put into the
// state before every native read of the queues: the look the crate makes
// before it reads its history (`history::look`, [`QueueWatch::due`]), which
// a reader of the queues makes too, and the placement of the turn
// ([`read_queues`]). Once the turn has assigned the queue afresh - or a
// resume has - the list is let go of, as the pin's old list is.

/// The two queues: which holds a list the host assigned, and what the state
/// held when it was last put in.
pub(crate) struct QueueWatch {
    /// A list is held for one of the queues: read without the lock.
    attached: std::sync::atomic::AtomicBool,
    /// Code of the host ran since the lists were last looked at.
    host_ran: std::sync::atomic::AtomicBool,
    held: LevelLock<[Option<QueueHeld>; 2]>,
}

/// A list held for a queue: what the state held when it was put in, and the
/// epoch of the queue then (`QueryEngine::replaced_lists`).
#[derive(Clone)]
struct QueueHeld {
    last: Vec<QueueEntry>,
    epoch: u64,
}

fn queue_slot(field: ListField) -> Option<usize> {
    match field {
        ListField::SteerQueue => Some(0),
        ListField::FollowUpQueue => Some(1),
        _ => None,
    }
}

const QUEUES: [ListField; 2] = [ListField::SteerQueue, ListField::FollowUpQueue];

/// `$body` with `$spec` the [`ListSpec`] of the queue `$field` (the
/// follow-up queue's for any field but the steer queue).
macro_rules! with_queue {
    ($field:expr, $spec:ident => $body:expr) => {
        match $field {
            ListField::SteerQueue => {
                type $spec = SteerQueue;
                $body
            }
            _ => {
                type $spec = FollowUpQueue;
                $body
            }
        }
    };
}

impl QueueWatch {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            attached: std::sync::atomic::AtomicBool::new(false),
            host_ran: std::sync::atomic::AtomicBool::new(false),
            held: LevelLock::new(Level::Cell, [None, None]),
        })
    }

    /// Code of the host ran (or may have): the next look puts the held lists
    /// in.
    pub(crate) fn mark(&self) {
        self.host_ran
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn take_host_ran(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.host_ran.load(Ordering::Acquire) && self.host_ran.swap(false, Ordering::AcqRel)
    }

    /// The engine's look before a native read
    /// (`QueryEngine::look_before_history`, `history::look`) has the lists
    /// put in: one is held for a queue and code of the host ran since the
    /// last look. Read without the GIL; takes the note that the code ran.
    pub(crate) fn due(&self) -> bool {
        self.attached.load(std::sync::atomic::Ordering::Acquire) && self.take_host_ran()
    }

    fn set(&self, field: ListField, attached: Option<QueueHeld>) {
        let Some(slot) = queue_slot(field) else {
            return;
        };
        let any = self.held.with(|held| {
            held[slot] = attached;
            held.iter().any(Option::is_some)
        });
        self.attached
            .store(any, std::sync::atomic::Ordering::Release);
    }

    fn get(&self, field: ListField) -> Option<QueueHeld> {
        let slot = queue_slot(field)?;
        self.held.with(|held| held[slot].clone())
    }
}

/// The epoch of a queue now: how many times the turn assigned it afresh.
fn queue_epoch(engine: &QueryEngine, field: ListField) -> u64 {
    engine.replaced_lists(|r| match field {
        ListField::SteerQueue => r.steer_queue.epoch,
        _ => r.follow_up_queue.epoch,
    })
}

/// Whether `engine.<field> = value` holds `value` as the queue itself: a
/// plain list of a live-control queue.
pub(crate) fn holds_assigned(field: ListField, value: &Bound<'_, PyAny>) -> bool {
    queue_slot(field).is_some() && value.is_exact_instance_of::<PyList>()
}

/// `value`, a plain list the state now holds the items of, is the queue
/// `field` from now on.
pub(crate) fn attach_queue(watch: &QueueWatch, engine: &QueryEngine, field: ListField) {
    let last = with_queue!(field, S => S::load(engine));
    // Watched from now on: the turn's next assignment of the queue moves
    // its epoch on.
    let epoch = replaced_epoch(engine, field).unwrap_or(0);
    watch.set(field, Some(QueueHeld { last, epoch }));
}

/// The queue `field` holds no list of the host's any more.
pub(crate) fn detach_queue(watch: &QueueWatch, field: ListField) {
    watch.set(field, None);
}

/// Whether a list is held for `field`.
pub(crate) fn is_attached(watch: &QueueWatch, field: ListField) -> bool {
    queue_slot(field).is_some()
        && watch.attached.load(std::sync::atomic::Ordering::Acquire)
        && watch.get(field).is_some()
}

/// What putting a held list in came to.
pub(crate) enum Settled {
    /// The state is the list's items now (or was already).
    Kept,
    /// The turn assigned the queue afresh: the list is the engine's no more.
    Replaced,
    /// The list holds an item the state cannot hold: the list is to be held
    /// as the attribute's value, which the turn refuses.
    Foreign,
}

/// Put the items of `list`, the list held for `field`, into the state.
pub(crate) fn settle_attached(
    watch: &QueueWatch,
    engine: &QueryEngine,
    field: ListField,
    list: &Bound<'_, PyList>,
) -> PyResult<Settled> {
    let Some(attached) = watch.get(field) else {
        return Ok(Settled::Replaced);
    };
    let py = list.py();
    with_queue!(field, S => {
        let now = S::load(engine);
        if queue_epoch(engine, field) != attached.epoch || now != attached.last {
            // What the queue held when the turn assigned it afresh is the
            // list's, which keeps it: nobody else stands for the old list.
            engine.replaced_lists(|r| match field {
                ListField::SteerQueue => r.steer_queue.before = None,
                _ => r.follow_up_queue.before = None,
            });
            detach_queue(watch, field);
            return Ok(Settled::Replaced);
        }
        let items = match items_of::<S>(list.as_any()) {
            Ok((_, items)) => items,
            Err(error) if cannot_hold_item(py, &error) => {
                detach_queue(watch, field);
                return Ok(Settled::Foreign);
            }
            Err(error) => return Err(error),
        };
        if items == attached.last {
            return Ok(Settled::Kept);
        }
        if !S::store_if(engine, &attached.last, items.clone()) {
            detach_queue(watch, field);
            return Ok(Settled::Replaced);
        }
        watch.set(field, Some(QueueHeld { last: items, epoch: attached.epoch }));
        Ok(Settled::Kept)
    })
}

/// Both live-control queues.
pub(crate) fn queue_fields() -> [ListField; 2] {
    QUEUES
}

/// Put the lists of the host's the live-control queues hold into the state
/// of the engine `weak` refers to (`QueryEngineCore::settle_queues`).
pub(crate) fn settle_of(weak: &Arc<Py<PyAny>>) -> impl FnOnce(Python<'_>) + Send + 'static {
    let weak = weak.clone();
    move |py: Python<'_>| {
        let Ok(engine) = weak.bind(py).call0() else {
            return;
        };
        let Ok(core) = engine.cast::<super::core::QueryEngineCore>() else {
            return;
        };
        // No caller to raise to from inside a read: an error leaves the
        // state as it was, and the next look tries again.
        if core.get().settle_queues(py).is_err()
            && let Some(watch) = core.get().queue_watch()
        {
            watch.mark();
        }
    }
}

/// The engine's queue reader (`QueryEngine::read_queues_with`): a placement
/// out of the live-control queues, `job`, runs under the GIL right after the
/// lists of the host's the queues hold are put into the state, whether or
/// not code of the host ran since the last look - another thread of the
/// host may have appended to one meanwhile, with nothing the extension
/// sees. Under the GIL no thread of the host changes a list until the job
/// has assigned what is left, as on the reference, where the turn reads
/// `engine._steer_queue` and assigns the rest in one stretch of bytecode. A
/// worker of the runtime runs it on the loop, as the look does. With no list
/// held, the job runs right here.
pub(crate) fn read_queues(
    watch: &Arc<QueueWatch>,
    weak: &Arc<Py<PyAny>>,
    job: Box<dyn FnOnce() + Send>,
) {
    if !watch.attached.load(std::sync::atomic::Ordering::Acquire) {
        return job();
    }
    let settle = settle_of(weak);
    let run = move |py: Python<'_>| {
        settle(py);
        job();
    };
    if crate::rt::runtime::on_runtime_thread() {
        if let Some(drive) = crate::rt::drive::current_drive() {
            // Unrun when the loop is gone: the crate runs it then.
            let _ = drive.on_loop_blocking(move |py| {
                run(py);
                Some(())
            });
        }
    } else if protocore::exec::lock::locks_held() == 0 {
        // Unrun when the GIL cannot be taken: the crate runs it then.
        let _ = crate::rt::gil::py_try_enter(run);
    }
}
