// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine.history`: the pin's `list[Message]` as a live sequence over the
//! crate engine's history.
//!
//! The crate keeps the history as a persistent list of shared messages
//! (`HistorySnapshot`) and sizes it as it is set (`QueryEngine::set_history`
//! pays the token estimate of what was added, so a turn pays only for its own
//! tail). Every write from Python goes through `set_history`: `append` and
//! `extend` push onto the snapshot (amortised constant time, no message
//! copied), and the rarer writes (`insert`, `pop`, `remove`, `sort`, slices,
//! `__setitem__`, `__delitem__`) rebuild the list once.
//!
//! **Identity.** A message object put in from Python is the object read back
//! (`engine.history[-1] is msg`): the sequence remembers the Python object of
//! each message allocation it holds, keyed by the allocation's address, and
//! drops entries for allocations no longer in the history. A message the
//! turn appended natively gets one Python object the first time it is read,
//! and keeps it.
//!
//! What differs from the pin's list: `h = engine.history; engine.history = []`
//! leaves `h` reading the engine's new history (the sequence is bound to the
//! engine, not to one list), and a message changed in place after it was put
//! in is seen by the turn only once the history is written again.

use std::sync::Arc;

use pyo3::exceptions::{PyIndexError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySlice};

use protocore::contracts::types::Message;
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query_engine::QueryEngine;

use crate::compat::convert::{model_from_host, model_to_host};
use crate::types::contracts::types::shared_message;

const MESSAGE: &str = "protocore.contracts.types.Message";

#[pyclass(
    module = "protocore.runtime.query_engine",
    name = "EngineHistory",
    sequence
)]
pub(crate) struct EngineHistory {
    engine: QueryEngine,
    /// Allocation address -> the Python object of that message.
    objects: Py<PyDict>,
}

/// The shared messages of `history`, in order.
fn shared(history: &HistorySnapshot) -> impl Iterator<Item = &Arc<Message>> {
    (0..history.len()).filter_map(|i| history.get_shared(i))
}

fn key(message: &Arc<Message>) -> usize {
    Arc::as_ptr(message) as usize
}

impl EngineHistory {
    pub(crate) fn new(py: Python<'_>, engine: QueryEngine) -> Self {
        Self {
            engine,
            objects: PyDict::new(py).unbind(),
        }
    }

    /// The Python object of a message of the history.
    fn object_of(&self, py: Python<'_>, message: &Arc<Message>) -> PyResult<Py<PyAny>> {
        let objects = self.objects.bind(py);
        if let Some(found) = objects.get_item(key(message))? {
            return Ok(found.unbind());
        }
        let made = model_to_host(py, MESSAGE, &**message)?;
        objects.set_item(key(message), &made)?;
        Ok(made)
    }

    /// The crate's message of a Python one, remembered as its object.
    fn message_of(&self, obj: &Bound<'_, PyAny>) -> PyResult<Arc<Message>> {
        let message = match shared_message(obj) {
            Some(shared) => shared,
            None => Arc::new(model_from_host::<Message>(obj, MESSAGE)?),
        };
        self.objects.bind(obj.py()).set_item(key(&message), obj)?;
        Ok(message)
    }

    fn snapshot(&self) -> HistorySnapshot {
        self.engine.history()
    }

    /// Store `history`, then forget the objects of allocations it no longer
    /// holds. Only a write that took messages out leaves more objects than
    /// messages (an append adds one of each), so the forgetting is paid by
    /// the writes that already rebuild the list; a message the history let go
    /// of is then not kept alive by its object (`weakref` to it dies, as on
    /// the pin's list).
    fn store(&self, py: Python<'_>, history: HistorySnapshot) -> PyResult<()> {
        let len = history.len();
        self.engine.set_history(history);
        let objects = self.objects.bind(py);
        if objects.len() > len {
            let kept = PyDict::new(py);
            let snapshot = self.snapshot();
            for message in shared(&snapshot) {
                if let Some(found) = objects.get_item(key(message))? {
                    kept.set_item(key(message), found)?;
                }
            }
            objects.clear();
            objects.update(kept.as_mapping())?;
        }
        Ok(())
    }

    /// The history as a new Python list of its objects.
    pub(crate) fn to_list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let snapshot = self.snapshot();
        let mut items = Vec::with_capacity(snapshot.len());
        for message in shared(&snapshot) {
            items.push(self.object_of(py, message)?);
        }
        PyList::new(py, items)
    }

    /// Replace the history with the messages of `items` (any iterable).
    pub(crate) fn assign(&self, items: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = items.py();
        let history = self.snapshot_of(items)?;
        self.store(py, history)
    }

    /// The messages of `items` (any iterable) as a history, each remembered
    /// as its Python object, without storing it (`replace_history` stores
    /// it together with what it retires).
    pub(crate) fn snapshot_of(&self, items: &Bound<'_, PyAny>) -> PyResult<HistorySnapshot> {
        let mut history = HistorySnapshot::new();
        for item in items.try_iter()? {
            history.push(self.message_of(&item?)?);
        }
        Ok(history)
    }

    /// Run `f` on a list of the history and store what it leaves.
    fn through_list<R>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&Bound<'_, PyList>) -> PyResult<R>,
    ) -> PyResult<R> {
        let list = self.to_list(py)?;
        let out = f(&list)?;
        self.assign(list.as_any())?;
        Ok(out)
    }

    fn index_of(&self, index: isize) -> PyResult<usize> {
        let len = self.snapshot().len() as isize;
        let at = if index < 0 { index + len } else { index };
        if at < 0 || at >= len {
            return Err(PyIndexError::new_err("list index out of range"));
        }
        Ok(at as usize)
    }
}

#[pymethods]
impl EngineHistory {
    fn __len__(&self) -> usize {
        self.snapshot().len()
    }

    fn __getitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if index.is_instance_of::<PySlice>() {
            return Ok(self.to_list(py)?.as_any().get_item(index)?.unbind());
        }
        let at = self.index_of(index.extract::<isize>()?)?;
        let snapshot = self.snapshot();
        let message = snapshot
            .get_shared(at)
            .ok_or_else(|| PyIndexError::new_err("list index out of range"))?;
        self.object_of(py, message)
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        index: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.through_list(py, |list| list.as_any().set_item(index, value))
    }

    fn __delitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<()> {
        self.through_list(py, |list| list.as_any().del_item(index))
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.to_list(py)?.try_iter()?.into_any().unbind())
    }

    fn __reversed__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let list = self.to_list(py)?;
        list.reverse()?;
        Ok(list.try_iter()?.into_any().unbind())
    }

    fn __contains__(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.to_list(py)?.contains(value)
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mine = self.to_list(py)?;
        let theirs = match other.cast::<EngineHistory>() {
            Ok(h) => h.borrow().to_list(py)?.into_any(),
            Err(_) if other.is_instance_of::<PyList>() => other.clone(),
            Err(_) => return Ok(py.NotImplemented()),
        };
        Ok(mine
            .eq(theirs)?
            .into_pyobject(py)?
            .to_owned()
            .into_any()
            .unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.to_list(py)?.repr()?.to_string())
    }

    fn __bool__(&self) -> bool {
        !self.snapshot().is_empty()
    }

    fn __iadd__(slf: PyRef<'_, Self>, items: &Bound<'_, PyAny>) -> PyResult<()> {
        slf.extend(items)
    }

    fn __add__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if !other.is_instance_of::<PyList>() && other.cast::<EngineHistory>().is_err() {
            return Err(PyTypeError::new_err(format!(
                "can only concatenate list (not \"{}\") to list",
                other.get_type().name()?
            )));
        }
        let list = self.to_list(py)?;
        for item in other.try_iter()? {
            list.append(item?)?;
        }
        Ok(list.into_any().unbind())
    }

    /// `history.append(m)`: pushed onto the shared list; the estimate pays
    /// for `m` only.
    fn append(&self, message: &Bound<'_, PyAny>) -> PyResult<()> {
        let pushed = self.snapshot().pushed(self.message_of(message)?);
        self.store(message.py(), pushed)
    }

    fn extend(&self, items: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = items.py();
        let mut history = self.snapshot();
        for item in items.try_iter()? {
            history.push(self.message_of(&item?)?);
        }
        self.store(py, history)
    }

    fn insert(&self, py: Python<'_>, index: isize, message: &Bound<'_, PyAny>) -> PyResult<()> {
        self.through_list(py, |list| {
            list.call_method1("insert", (index, message)).map(|_| ())
        })
    }

    #[pyo3(signature = (index = -1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        if self.snapshot().is_empty() {
            return Err(PyIndexError::new_err("pop from empty list"));
        }
        self.through_list(py, |list| Ok(list.call_method1("pop", (index,))?.unbind()))
    }

    fn remove(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.through_list(py, |list| list.call_method1("remove", (value,)).map(|_| ()))
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        self.store(py, HistorySnapshot::new())
    }

    #[pyo3(signature = (value, *args))]
    fn index(
        &self,
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        args: &Bound<'_, pyo3::types::PyTuple>,
    ) -> PyResult<Py<PyAny>> {
        let list = self.to_list(py)?;
        let mut call = vec![value.clone()];
        call.extend(args.iter());
        Ok(list
            .call_method1("index", pyo3::types::PyTuple::new(py, call)?)?
            .unbind())
    }

    fn count(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Ok(self.to_list(py)?.call_method1("count", (value,))?.unbind())
    }

    fn reverse(&self, py: Python<'_>) -> PyResult<()> {
        self.through_list(py, |list| list.reverse())
    }

    #[pyo3(signature = (**kwargs))]
    fn sort(&self, py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
        self.through_list(py, |list| list.call_method("sort", (), kwargs).map(|_| ()))
    }

    fn copy(&self, py: Python<'_>) -> PyResult<Py<PyList>> {
        Ok(self.to_list(py)?.unbind())
    }
}
