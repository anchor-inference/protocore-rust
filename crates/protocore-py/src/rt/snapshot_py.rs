// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A snapshot payload as the Python objects `engine.snapshot()` returns.
//!
//! The payload is JSON: dicts, lists, strings, numbers. Nearly all of it is
//! the history, and from one snapshot to the next nearly all of the history
//! is the same messages. So each message's dump is kept with the engine,
//! beside the message it is the dump of ([`MessageViews`]), as a short
//! program that makes it: the strings and numbers of the dump as Python
//! objects, and for each dict and list only what it is made of. A snapshot
//! runs the program of every message.
//!
//! What the caller gets is its own every time, as in the reference, where
//! `[m.model_dump(mode="json") for m in self.history]` builds new dicts and
//! lists on each call: every dict and list of a snapshot is new, down to
//! the innermost, so nothing done to one snapshot shows in the next or in
//! what is kept. Only what cannot be changed is shared between them: the
//! strings, the numbers, `None`, `True` and `False`.
//!
//! A dict is made as a copy of a template with its keys, in its order, and
//! every value `None` ([`Shape`]): one template for all the dicts of the
//! history with the same keys, so making a dict reads one small object
//! that stays in the cache, and not a dict kept for each message, which a
//! host's full collection between two snapshots has pushed out of it. The
//! programs of all the messages lie in one vector, in history order, read
//! front to back.
//!
//! A message is the same message while it is the same `Arc`: the kept list
//! holds that `Arc`, so its allocation is not reused for another message,
//! and a shared message is not changed in place. The programs of the
//! longest prefix of the history that is the kept messages are run; the
//! rest is dumped and kept. `rearm` forgets what is kept with the engine's
//! other slots.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use protocore::contracts::types::ContractModel;
use protocore::ports::contract::Message;
use protocore::ports::snapshot::{SNAPSHOT_HISTORY_KEY, SharedSnapshot};
use protocore::runtime::query_engine::QueryEngine;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyList, PyString};
use serde_json::{Map, Value};

/// The dumps of an engine's messages as programs, in history order, each
/// beside its message: the engine's slot.
#[derive(Default)]
pub(crate) struct MessageViews {
    /// Each message dumped, with the end of its program in `ops`; a
    /// program starts where the one before ends.
    kept: Vec<(Arc<Message>, usize)>,
    /// The programs, one after the other.
    ops: Vec<Op>,
    /// The dict shapes met, by [`shape_key`]. A shape no program uses any
    /// more is let go when the table has grown to twice its size after the
    /// last such sweep ([`MessageViews::sweep_shapes`]).
    shapes: HashMap<String, Arc<Shape>>,
    shapes_swept_at: usize,
}

/// One step of a program, in prefix order: a dict or a list is followed
/// by the programs of its values.
enum Op {
    /// A string, a number, `None`, `True`, `False`: the same object in
    /// every snapshot.
    Leaf(Py<PyAny>),
    /// A list of this many values.
    List(usize),
    /// A dict of this shape, its values in the shape's order.
    Dict(Arc<Shape>),
}

/// The keys of a dict, in order, and a dict of them with every value
/// `None`, which a dict of this shape is a copy of. The template is never
/// handed out and holds only strings and `None`: the interpreter leaves
/// such a dict out of the collector's lists, and so does a copy of it
/// until a container is put in.
struct Shape {
    template: Py<PyDict>,
    keys: Vec<Py<PyString>>,
}

impl MessageViews {
    /// The shape of the dict `map`, made the first time it is met.
    fn shape(&mut self, keys: &mut Keys<'_>, map: &Map<String, Value>) -> PyResult<Arc<Shape>> {
        let mut scratch = std::mem::take(&mut keys.scratch);
        let made = self.shape_of(keys, shape_key(&mut scratch, map), map);
        keys.scratch = scratch;
        made
    }

    fn shape_of(
        &mut self,
        keys: &mut Keys<'_>,
        key: &str,
        map: &Map<String, Value>,
    ) -> PyResult<Arc<Shape>> {
        if let Some(found) = self.shapes.get(key) {
            return Ok(found.clone());
        }
        let template = PyDict::new(keys.py);
        let mut names = Vec::with_capacity(map.len());
        for name in map.keys() {
            let name = keys.get(name);
            template.set_item(&name, keys.py.None())?;
            names.push(name.unbind());
        }
        let made = Arc::new(Shape {
            template: template.unbind(),
            keys: names,
        });
        self.shapes.insert(key.to_owned(), made.clone());
        Ok(made)
    }

    /// Let go of the shapes no program uses, once the table has doubled.
    fn sweep_shapes(&mut self) {
        if self.shapes.len() <= 2 * self.shapes_swept_at + 64 {
            return;
        }
        self.shapes.retain(|_, shape| Arc::strong_count(shape) > 1);
        self.shapes_swept_at = self.shapes.len();
    }

    /// Keep only the first `count` messages and their programs.
    fn truncate(&mut self, count: usize) {
        if count >= self.kept.len() {
            return;
        }
        let end = count.checked_sub(1).map_or(0, |last| self.kept[last].1);
        self.kept.truncate(count);
        self.ops.truncate(end);
        self.sweep_shapes();
    }

    /// The program of `value` appended to `ops`; on an error nothing is.
    fn compile(&mut self, keys: &mut Keys<'_>, value: &Value) -> PyResult<()> {
        let start = self.ops.len();
        let made = self.compile_value(keys, value);
        if made.is_err() {
            self.ops.truncate(start);
        }
        made
    }

    fn compile_value(&mut self, keys: &mut Keys<'_>, value: &Value) -> PyResult<()> {
        let _level = crate::rt::depth::Level::enter(keys.py, c" while converting a snapshot")?;
        match value {
            Value::Array(items) => {
                self.ops.push(Op::List(items.len()));
                for item in items {
                    self.compile_value(keys, item)?;
                }
            }
            Value::Object(map) => {
                let shape = self.shape(keys, map)?;
                self.ops.push(Op::Dict(shape));
                for item in map.values() {
                    self.compile_value(keys, item)?;
                }
            }
            leaf => self.ops.push(Op::Leaf(to_py(keys, leaf)?.unbind())),
        }
        Ok(())
    }
}

/// What tells two dicts' keys apart, in order: each key with its length
/// before it, so no two key lists read the same.
fn shape_key<'a>(scratch: &'a mut String, map: &Map<String, Value>) -> &'a str {
    scratch.clear();
    for name in map.keys() {
        // Writing to a `String` cannot fail.
        let _ = write!(scratch, "{}:", name.len());
        scratch.push_str(name);
    }
    scratch
}

/// Run the program at the front of `ops`: new dicts and lists all the way
/// down, the strings and numbers the kept objects. The depth is the one
/// [`MessageViews::compile`] admitted.
fn run<'py>(py: Python<'py>, ops: &mut std::slice::Iter<'_, Op>) -> PyResult<Bound<'py, PyAny>> {
    // The interpreter's limit was taken when the program was made; the
    // stack of this thread is checked again, as it may be another's.
    crate::rt::depth::room(c" while converting a snapshot")?;
    let Some(op) = ops.next() else {
        return Err(pyo3::exceptions::PyRuntimeError::new_err(
            "a kept snapshot program ended early",
        ));
    };
    Ok(match op {
        Op::Leaf(made) => made.bind(py).clone(),
        Op::List(len) => {
            let list = PyList::empty(py);
            for _ in 0..*len {
                list.append(run(py, ops)?)?;
            }
            list.into_any()
        }
        Op::Dict(shape) => {
            let fresh = shape.template.bind(py).copy()?;
            for key in &shape.keys {
                let value = run(py, ops)?;
                // The template's value is `None` already.
                if !value.is_none() {
                    fresh.set_item(key.bind(py), value)?;
                }
            }
            fresh.into_any()
        }
    })
}

/// The keys of the dicts being made: one Python string for each distinct
/// key of a call, whatever number of dicts carry it.
struct Keys<'py> {
    py: Python<'py>,
    made: HashMap<String, Bound<'py, PyString>>,
    /// Room for a [`shape_key`].
    scratch: String,
}

impl<'py> Keys<'py> {
    fn new(py: Python<'py>) -> Self {
        Self {
            py,
            made: HashMap::new(),
            scratch: String::new(),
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
        .with_unwitnessed(|views: &mut MessageViews| std::mem::take(views));
    let dumped = dump_history(&mut keys, history, &mut kept);
    // A snapshot taken meanwhile (a finaliser run by the collector) kept
    // its own: the longer list stays.
    let displaced = engine.slots().with_unwitnessed(|views: &mut MessageViews| {
        if views.kept.len() <= kept.kept.len() {
            std::mem::replace(views, kept)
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

/// `[m.model_dump(mode="json") for m in history]`, each dump made by the
/// program kept for its message; `views` is brought to this history.
fn dump_history<'py>(
    keys: &mut Keys<'py>,
    history: &protocore::ports::history::HistorySnapshot,
    views: &mut MessageViews,
) -> PyResult<Bound<'py, PyList>> {
    let py = keys.py;
    let out = PyList::empty(py);
    let mut same = true;
    for (index, message) in history.iter_shared().enumerate() {
        if same
            && views
                .kept
                .get(index)
                .is_some_and(|(m, _)| Arc::ptr_eq(m, message))
        {
            let start = index.checked_sub(1).map_or(0, |last| views.kept[last].1);
            let end = views.kept[index].1;
            out.append(run(py, &mut views.ops[start..end].iter())?)?;
            continue;
        }
        if same {
            // From here on the history is not the kept messages.
            same = false;
            views.truncate(index);
        }
        let start = views.ops.len();
        views.compile(keys, &message.to_json())?;
        views.kept.push((message.clone(), views.ops.len()));
        out.append(run(py, &mut views.ops[start..].iter())?)?;
    }
    if same {
        views.truncate(history.len());
    }
    Ok(out)
}
