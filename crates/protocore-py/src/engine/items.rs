// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The objects that stand for the records of an engine's continuity lists
//! whose items the pin changes in place (`usage_rows`, `lanes`, `spans`).
//!
//! The pin's list holds the very `UsageRow`, `Lane` and `Span` objects, and
//! `mark_diverged(engine.lanes, id)`, `release_lane(...)` or
//! `row.success = False` change the engine's record through them. Here the
//! state holds the records, and an object put into the list or read out of
//! it is *attached* to its place there (engine, list, index): a field read
//! takes in the state's record first, and an assignment to a field writes
//! the record back (the class's `Hooks`, `bind::contracts_core::dataclass`);
//! a value the record cannot hold is refused with `UnbuiltError` and the
//! field keeps what it had. A container inside a record (`Span.attributes`)
//! reads as a read-only copy (`frozen`): a change in it could not reach the
//! state, so it is refused rather than lost. One object may stand at
//! several places, as the pin's object may be in two lists, and each of them
//! is written.
//!
//! The list operations (`engine.<list>` methods and `engine.<list> = ...`)
//! put each object at its new place; an object the list no longer holds is
//! let go of, keeping the record as it last was there, as the pin's object
//! keeps what it was when it left the list. Reading the list hands out the
//! attached object again, so `engine.lanes[0] is engine.lanes[0]`.
//!
//! The table holds the objects strongly; one nothing else holds any more
//! cannot be told apart from a new one and is let go ([`prune`]). Its lock
//! is never held while Python runs or the engine's state is locked.

use pyo3::prelude::*;

use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::query_engine::QueryEngine;

use super::state_list::ListField;

/// One place an object stands at.
struct Entry {
    object: Py<PyAny>,
    engine: QueryEngine,
    field: ListField,
    index: usize,
}

static ENTRIES: LevelLock<Vec<Entry>> = LevelLock::new(Level::Cell, Vec::new());

/// Let go of the objects only the table holds; the caller drops what is
/// returned after the lock.
fn prune(all: &mut Vec<Entry>) -> Vec<Entry> {
    let mut counts: std::collections::HashMap<usize, isize> = std::collections::HashMap::new();
    for entry in all.iter() {
        *counts.entry(entry.object.as_ptr() as usize).or_default() += 1;
    }
    // SAFETY: the caller holds the GIL, and each object is alive (the table
    // holds a reference to it).
    let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(all).into_iter().partition(|entry| {
        let held = counts[&(entry.object.as_ptr() as usize)];
        (unsafe { pyo3::ffi::Py_REFCNT(entry.object.as_ptr()) }) <= held
    });
    *all = kept;
    gone
}

/// The places `object` stands at.
pub(crate) fn places(object: &Bound<'_, PyAny>) -> Vec<(QueryEngine, ListField, usize)> {
    let ptr = object.as_ptr();
    ENTRIES.with(|all| {
        all.iter()
            .filter(|e| e.object.as_ptr() == ptr)
            .map(|e| (e.engine.clone(), e.field, e.index))
            .collect()
    })
}

/// The object standing at `index` of `engine`'s list `field`.
pub(crate) fn object_at<'py>(
    py: Python<'py>,
    engine: &QueryEngine,
    field: ListField,
    index: usize,
) -> Option<Bound<'py, PyAny>> {
    ENTRIES.with(|all| {
        all.iter()
            .find(|e| e.engine.same(engine) && e.field == field && e.index == index)
            .map(|e| e.object.bind(py).clone())
    })
}

/// The objects standing in `engine`'s list `field`.
pub(crate) fn objects_of<'py>(
    py: Python<'py>,
    engine: &QueryEngine,
    field: ListField,
) -> Vec<Bound<'py, PyAny>> {
    ENTRIES.with(|all| {
        all.iter()
            .filter(|e| e.engine.same(engine) && e.field == field)
            .map(|e| e.object.bind(py).clone())
            .collect()
    })
}

/// `objects` (by place; `None` where no object stands) are now `engine`'s
/// list `field`: every place of the list is taken again.
pub(crate) fn place_all(
    py: Python<'_>,
    engine: &QueryEngine,
    field: ListField,
    objects: &[Option<Bound<'_, PyAny>>],
) {
    let gone = ENTRIES.with(|all| {
        let mut gone = Vec::new();
        let mut at = 0;
        while at < all.len() {
            if all[at].engine.same(engine) && all[at].field == field {
                gone.push(all.swap_remove(at));
            } else {
                at += 1;
            }
        }
        for (index, object) in objects.iter().enumerate() {
            if let Some(object) = object {
                all.push(Entry {
                    object: object.clone().unbind(),
                    engine: engine.clone(),
                    field,
                    index,
                });
            }
        }
        gone.extend(prune(all));
        gone
    });
    let _ = py;
    drop(gone);
}

/// Put `object` at `index` of `engine`'s list `field`, in place of any
/// other object there.
pub(crate) fn place(
    py: Python<'_>,
    engine: &QueryEngine,
    field: ListField,
    index: usize,
    object: &Bound<'_, PyAny>,
) {
    let gone = ENTRIES.with(|all| {
        let mut gone = Vec::new();
        if let Some(at) = all
            .iter()
            .position(|e| e.engine.same(engine) && e.field == field && e.index == index)
        {
            gone.push(all.swap_remove(at));
        }
        all.push(Entry {
            object: object.clone().unbind(),
            engine: engine.clone(),
            field,
            index,
        });
        gone.extend(prune(all));
        gone
    });
    let _ = py;
    drop(gone);
}

/// The object at `index` of `engine`'s list `field` stands there no more.
pub(crate) fn release_at(engine: &QueryEngine, field: ListField, index: usize) {
    let gone = ENTRIES.with(|all| {
        all.iter()
            .position(|e| e.engine.same(engine) && e.field == field && e.index == index)
            .map(|at| all.swap_remove(at))
    });
    drop(gone);
}

/// Every object of `engine`'s lists stands there no more.
pub(crate) fn release_engine(engine: &QueryEngine) {
    let gone = ENTRIES.with(|all| {
        let mut gone = Vec::new();
        let mut at = 0;
        while at < all.len() {
            if all[at].engine.same(engine) {
                gone.push(all.swap_remove(at));
            } else {
                at += 1;
            }
        }
        gone
    });
    drop(gone);
}
