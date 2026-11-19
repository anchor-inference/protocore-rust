// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A snapshot payload as the Python objects `engine.snapshot()` returns.
//!
//! The payload is JSON: dicts, lists, strings, numbers. Nearly all of it is
//! the history, and from one snapshot to the next nearly all of the history
//! is the same messages. So each message's dump is made Python objects
//! once and kept with the engine, beside the message it is the dump of
//! ([`MessageViews`]); a snapshot hands out a copy of it.
//!
//! What the caller gets is its own every time, as in the reference, where
//! `[m.model_dump(mode="json") for m in self.history]` builds new dicts and
//! lists on each call: every dict and list of a snapshot is new, down to
//! the innermost, so nothing done to one snapshot shows in the next or in
//! what is kept. Only what cannot be changed is shared between them: the
//! strings, the numbers, `None`, `True` and `False`.
//!
//! A message is the same message while it is the same `Arc`: the kept list
//! holds that `Arc`, so its allocation is not reused for another message,
//! and a shared message is not changed in place. The longest prefix of the
//! history that is the kept messages is copied; the rest is dumped and
//! kept. `rearm` forgets the kept list with the engine's other slots.

use std::collections::HashMap;
use std::sync::Arc;

use protocore::contracts::types::ContractModel;
use protocore::ports::contract::Message;
use protocore::ports::snapshot::{SNAPSHOT_HISTORY_KEY, SharedSnapshot};
use protocore::runtime::query_engine::QueryEngine;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyList, PyString};
use serde_json::{Map, Value};

/// The dumps of an engine's messages as Python objects, in history order,
/// each beside its message: the engine's slot.
#[derive(Default)]
pub(crate) struct MessageViews {
    kept: Vec<(Arc<Message>, View)>,
}

/// A JSON value as Python objects, kept: what a copy is made from. A dict
/// or a list knows which of its values are dicts or lists themselves, so a
/// copy is the container copied whole and those values put in anew.
enum View {
    /// A string, a number, `None`, `True`, `False`: the same object in
    /// every copy.
    Leaf(Py<PyAny>),
    Dict {
        made: Py<PyDict>,
        nested: Vec<(Py<PyString>, View)>,
    },
    List {
        made: Py<PyList>,
        nested: Vec<(usize, View)>,
    },
}

impl View {
    /// The kept object itself: what a container that holds this value
    /// holds, never handed out.
    fn kept<'py>(&self, py: Python<'py>) -> Bound<'py, PyAny> {
        match self {
            View::Leaf(made) => made.bind(py).clone(),
            View::Dict { made, .. } => made.bind(py).clone().into_any(),
            View::List { made, .. } => made.bind(py).clone().into_any(),
        }
    }

    /// A copy: new dicts and lists all the way down, the strings and
    /// numbers the same objects.
    fn copy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(match self {
            View::Leaf(made) => made.bind(py).clone(),
            View::Dict { made, nested } => {
                let fresh = made.bind(py).copy()?;
                for (key, value) in nested {
                    fresh.set_item(key.bind(py), value.copy(py)?)?;
                }
                fresh.into_any()
            }
            View::List { made, nested } => {
                let made = made.bind(py);
                let fresh = made.get_slice(0, made.len());
                for (index, value) in nested {
                    fresh.set_item(*index, value.copy(py)?)?;
                }
                fresh.into_any()
            }
        })
    }
}

/// Take a kept container out of the cyclic collector's lists.
///
/// What is kept is never handed out, and it holds nothing but the strings,
/// numbers, `None`, `True`, `False` of the dump and the kept containers below
/// it, which nothing else refers to: no cycle can pass through it, so the
/// collector has nothing to find there, and tracked it would only lengthen
/// every full collection by the size of each engine's history (five
/// containers a message). Reference counting still frees it. A copy
/// handed out is tracked by the interpreter as any dict or list is: `copy()`
/// of an untracked dict is untracked until a container is put in it, which
/// `View::copy` does for every nested value, and a list slice is always
/// tracked.
fn untrack(container: &Bound<'_, PyAny>) {
    // SAFETY: a live dict or list held by the caller, with the GIL; the call
    // is a no-op for an object that is not tracked.
    unsafe { pyo3::ffi::PyObject_GC_UnTrack(container.as_ptr().cast()) }
}

/// `value` as a [`View`].
fn to_view(keys: &mut Keys<'_>, value: &Value) -> PyResult<View> {
    let _level = crate::rt::depth::Level::enter(keys.py, c" while converting a snapshot")?;
    let py = keys.py;
    Ok(match value {
        Value::Array(items) => {
            let made = PyList::empty(py);
            let mut nested = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let view = to_view(keys, item)?;
                made.append(view.kept(py))?;
                if !matches!(view, View::Leaf(_)) {
                    nested.push((index, view));
                }
            }
            untrack(made.as_any());
            View::List {
                made: made.unbind(),
                nested,
            }
        }
        Value::Object(map) => {
            let made = PyDict::new(py);
            let mut nested = Vec::new();
            for (key, item) in map {
                let key = keys.get(key);
                let view = to_view(keys, item)?;
                made.set_item(&key, view.kept(py))?;
                if !matches!(view, View::Leaf(_)) {
                    nested.push((key.unbind(), view));
                }
            }
            // After the last insertion: a dict that took a container is
            // tracked again by the interpreter on that insertion.
            untrack(made.as_any());
            View::Dict {
                made: made.unbind(),
                nested,
            }
        }
        leaf => View::Leaf(to_py(keys, leaf)?.unbind()),
    })
}

/// The keys of the dicts being made: one Python string for each distinct
/// key of a call, whatever number of dicts carry it.
struct Keys<'py> {
    py: Python<'py>,
    made: HashMap<String, Bound<'py, PyString>>,
}

impl<'py> Keys<'py> {
    fn new(py: Python<'py>) -> Self {
        Self {
            py,
            made: HashMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Bound<'py, PyString> {
        if let Some(found) = self.made.get(key) {
            return found.clone();
        }
        let made = PyString::intern(self.py, key);
        self.made.insert(key.to_owned(), made.clone());
        made
    }
}

/// `value` as Python objects: new dicts and lists all the way down.
fn to_py<'py>(keys: &mut Keys<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    let _level = crate::rt::depth::Level::enter(keys.py, c" while converting a snapshot")?;
    let py = keys.py;
    Ok(match value {
        Value::Null => py.None().into_bound(py),
        Value::Bool(b) => PyBool::new(py, *b).to_owned().into_any(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into_pyobject(py)?.into_any()
            } else if let Some(u) = n.as_u64() {
                u.into_pyobject(py)?.into_any()
            } else {
                PyFloat::new(py, n.as_f64().unwrap_or(f64::NAN)).into_any()
            }
        }
        Value::String(s) => PyString::new(py, s).into_any(),
        Value::Array(items) => {
            let list = PyList::empty(py);
            for item in items {
                list.append(to_py(keys, item)?)?;
            }
            list.into_any()
        }
        Value::Object(map) => map_to_py(keys, map)?.into_any(),
    })
}

fn map_to_py<'py>(keys: &mut Keys<'py>, map: &Map<String, Value>) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(keys.py);
    for (key, value) in map {
        dict.set_item(keys.get(key), to_py(keys, value)?)?;
    }
    Ok(dict)
}

/// The snapshot `shared` of `engine` as `engine.snapshot()` returns it.
pub(crate) fn snapshot_to_py<'py>(
    py: Python<'py>,
    engine: &QueryEngine,
    shared: &SharedSnapshot,
) -> PyResult<Bound<'py, PyDict>> {
    let out = snapshot_dict(py, engine, shared)?;
    in_set_order(&out)?;
    Ok(out)
}

/// `compaction.summarised_turn_ids` of a snapshot as the pin lists it:
/// `list(...)` of a `set` of the ids, made here, in the order they were
/// summarised - the interpreter's iteration order of the pin's set, which
/// follows the string hash.
fn in_set_order(snapshot: &Bound<'_, PyDict>) -> PyResult<()> {
    let Some(compaction) = snapshot.get_item("compaction")? else {
        return Ok(());
    };
    let Ok(compaction) = compaction.cast_into::<PyDict>() else {
        return Ok(());
    };
    let Some(ids) = compaction.get_item("summarised_turn_ids")? else {
        return Ok(());
    };
    let py = snapshot.py();
    let as_set = pyo3::types::PySet::new(py, ids.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
    compaction.set_item(
        "summarised_turn_ids",
        pyo3::types::PyList::new(py, as_set.iter())?,
    )
}

/// A `state_snapshot` event as the pin's host is handed it:
/// `payload["snapshot"]["compaction"]["summarised_turn_ids"]` in the order
/// the interpreter lists a `set` of the ids (the pin's snapshot lists its
/// set, `query_engine.py:3222`). The turn emits the ids in the order they
/// were summarised, where no Python object is made; they are put in the
/// pin's order here, where the event becomes the host's. Any other event
/// is left as it is, and a borrowed one is not copied.
pub(crate) fn event_in_set_order<'e>(
    py: Python<'_>,
    event: std::borrow::Cow<'e, protocore::contracts::types::Event>,
) -> PyResult<std::borrow::Cow<'e, protocore::contracts::types::Event>> {
    fn ids_of(event: &protocore::contracts::types::Event) -> Option<&Vec<Value>> {
        if event.name != "state_snapshot" {
            return None;
        }
        match event
            .payload
            .get(protocore::ports::snapshot::EVENT_SNAPSHOT_KEY)?
            .get("compaction")?
            .get("summarised_turn_ids")?
        {
            Value::Array(ids) if ids.len() > 1 => Some(ids),
            _ => None,
        }
    }
    let Some(ids) = ids_of(&event) else {
        return Ok(event);
    };
    let items = ids
        .iter()
        .map(|id| Ok(pythonize::pythonize(py, id)?))
        .collect::<PyResult<Vec<_>>>()?;
    let ordered = pyo3::types::PySet::new(py, items)?
        .iter()
        .map(|id| Ok(pythonize::depythonize::<Value>(&id)?))
        .collect::<PyResult<Vec<Value>>>()?;
    if ordered == *ids {
        return Ok(event);
    }
    let mut event = event.into_owned();
    if let Some(Value::Array(ids)) = event
        .payload
        .get_mut(protocore::ports::snapshot::EVENT_SNAPSHOT_KEY)
        .and_then(|snapshot| snapshot.get_mut("compaction"))
        .and_then(|compaction| compaction.get_mut("summarised_turn_ids"))
    {
        *ids = ordered;
    }
    Ok(std::borrow::Cow::Owned(event))
}

fn snapshot_dict<'py>(
    py: Python<'py>,
    engine: &QueryEngine,
    shared: &SharedSnapshot,
) -> PyResult<Bound<'py, PyDict>> {
    let mut keys = Keys::new(py);
    let (payload, history) = shared.parts();
    let Some(history) = history else {
        return map_to_py(&mut keys, payload);
    };
    // The kept dumps are taken out of the slot while Python objects are
    // made: nothing of Python runs under the engine's lock.
    let mut kept = engine
        .slots()
        .with_unwitnessed(|views: &mut MessageViews| std::mem::take(&mut views.kept));
    let dumped = dump_history(&mut keys, history, &mut kept);
    // A snapshot taken meanwhile (a finaliser run by the collector) kept
    // its own: the longer list stays.
    let displaced = engine.slots().with_unwitnessed(|views: &mut MessageViews| {
        if views.kept.len() <= kept.len() {
            std::mem::replace(&mut views.kept, kept)
        } else {
            kept
        }
    });
    // Released after the lock, as every Python object is.
    drop(displaced);
    let dumped = dumped?;
    let out = PyDict::new(py);
    for (key, value) in payload {
        if key == SNAPSHOT_HISTORY_KEY {
            out.set_item(keys.get(key), &dumped)?;
        } else {
            out.set_item(keys.get(key), to_py(&mut keys, value)?)?;
        }
    }
    Ok(out)
}

/// `[m.model_dump(mode="json") for m in history]`, each dump a copy of the
/// one kept for its message; `kept` is brought to this history.
fn dump_history<'py>(
    keys: &mut Keys<'py>,
    history: &protocore::ports::history::HistorySnapshot,
    kept: &mut Vec<(Arc<Message>, View)>,
) -> PyResult<Bound<'py, PyList>> {
    let py = keys.py;
    let out = PyList::empty(py);
    let mut same = true;
    for (index, message) in history.iter_shared().enumerate() {
        if same
            && kept
                .get(index)
                .is_some_and(|(m, _)| Arc::ptr_eq(m, message))
        {
            out.append(kept[index].1.copy(py)?)?;
            continue;
        }
        if same {
            // From here on the history is not the kept messages.
            same = false;
            let stale = kept.split_off(index);
            drop(stale);
        }
        let made = to_view(keys, &message.to_json())?;
        out.append(made.copy(py)?)?;
        kept.push((message.clone(), made));
    }
    if same && kept.len() > history.len() {
        let stale = kept.split_off(history.len());
        drop(stale);
    }
    Ok(out)
}
