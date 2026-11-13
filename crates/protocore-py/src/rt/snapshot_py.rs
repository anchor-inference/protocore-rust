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
    kept: Vec<(Arc<Message>, Py<PyAny>)>,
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

/// A copy of what [`to_py`] made: new dicts and lists all the way down,
/// the strings and numbers the same objects.
fn copy<'py>(made: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    if let Ok(dict) = made.cast_exact::<PyDict>() {
        let fresh = dict.copy()?;
        for (key, value) in dict.iter() {
            if value.is_exact_instance_of::<PyDict>() || value.is_exact_instance_of::<PyList>() {
                fresh.set_item(key, copy(&value)?)?;
            }
        }
        return Ok(fresh.into_any());
    }
    if let Ok(list) = made.cast_exact::<PyList>() {
        let fresh = PyList::empty(made.py());
        for item in list.iter() {
            if item.is_exact_instance_of::<PyDict>() || item.is_exact_instance_of::<PyList>() {
                fresh.append(copy(&item)?)?;
            } else {
                fresh.append(item)?;
            }
        }
        return Ok(fresh.into_any());
    }
    Ok(made.clone())
}

/// The snapshot `shared` of `engine` as `engine.snapshot()` returns it.
pub(crate) fn snapshot_to_py<'py>(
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
    kept: &mut Vec<(Arc<Message>, Py<PyAny>)>,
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
            out.append(copy(kept[index].1.bind(py))?)?;
            continue;
        }
        if same {
            // From here on the history is not the kept messages.
            same = false;
            let stale = kept.split_off(index);
            drop(stale);
        }
        let made = to_py(keys, &message.to_json())?;
        out.append(copy(&made)?)?;
        kept.push((message.clone(), made.unbind()));
    }
    if same && kept.len() > history.len() {
        let stale = kept.split_off(history.len());
        drop(stale);
    }
    Ok(out)
}
