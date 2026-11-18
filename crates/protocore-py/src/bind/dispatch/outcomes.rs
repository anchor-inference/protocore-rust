// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_outcomes`: the outcome store's in-memory default
//! and the rules a run applies with it.
//!
//! The store keeps the host's record objects as given, under the crate's
//! rules (`OutcomeBook`: a finished record is never overwritten, the first
//! finish wins, `dict` order); the copies it stores are made by the
//! record's own `model_copy(update=...)`, as the reference makes them. The
//! two history rules read the host's messages through their attributes
//! (`role`, `content_blocks`, the blocks' class and `tool_call_id`) and ask
//! the crate where a result goes; the insertion is the host list's own
//! `insert`.

use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::tool_outcomes::{self as core, OutcomeBook, OutcomeEntry, OutcomeKey};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyTuple};

use super::common::{TYPES, facade_once, host_history};
use crate::bind::adapters::asyncdef::{AsyncMethod, Kind};
use crate::bind::adapters::llm::ready;
use crate::bind::leaves::add_function;

const MODULE: &str = "protocore.runtime.tool_outcomes";

/// A host record as the book keeps it: the object, its key and whether it
/// is finished, read when it was stored.
struct HostRecord {
    key: OutcomeKey,
    finished: bool,
    object: Py<PyAny>,
}

impl OutcomeEntry for HostRecord {
    fn key(&self) -> OutcomeKey {
        self.key.clone()
    }

    fn is_finished(&self) -> bool {
        self.finished
    }
}

/// `InMemoryToolOutcomeStore` (`tool_outcomes.py:22`).
#[pyclass(
    module = "protocore.runtime.tool_outcomes",
    name = "InMemoryToolOutcomeStore",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryToolOutcomeStore {
    book: LevelLock<OutcomeBook<HostRecord>>,
}

/// The records the host stored (its own objects).
impl crate::gc::Trace for OutcomeBook<HostRecord> {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        self.records()
            .try_for_each(|record| visit.call(&record.object))
    }
}

crate::gc::gc_class!(PyInMemoryToolOutcomeStore {
    traverse: [book],
    clear_shared: [book]
});

#[pymethods]
impl PyInMemoryToolOutcomeStore {
    /// The pin's `__init__(self)`: arguments are refused as it refuses
    /// them, unless a subclass's `__init__` takes them.
    #[new]
    #[classmethod]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        cls: &Bound<'_, pyo3::types::PyType>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        if (!args.is_empty() || kwargs.is_some_and(|kw| !kw.is_empty()))
            && crate::types::interpreter::takes_objects_init(cls)?
            && let Some(error) = crate::types::interpreter::method_call_error(
                cls.py(),
                "InMemoryToolOutcomeStore.__init__",
                "self",
                args,
                kwargs,
            )
        {
            return Err(error);
        }
        Ok(Self {
            book: LevelLock::new(Level::Cell, OutcomeBook::default()),
        })
    }

    /// `_key(record)` (`:35`).
    #[staticmethod]
    fn _key(record: &Bound<'_, PyAny>) -> PyResult<(String, String, String)> {
        key_of(record)
    }
}

/// `(record.tenant_id, record.run_id, record.invocation_id)`.
fn key_of(record: &Bound<'_, PyAny>) -> PyResult<OutcomeKey> {
    Ok((
        record.getattr("tenant_id")?.extract()?,
        record.getattr("run_id")?.extract()?,
        record.getattr("invocation_id")?.extract()?,
    ))
}

fn arg<'py>(a: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    a.get_item(name)?
        .ok_or_else(|| pyo3::exceptions::PyTypeError::new_err(format!("missing argument {name:?}")))
}

fn me(i: &Bound<'_, PyAny>) -> PyResult<Py<PyInMemoryToolOutcomeStore>> {
    Ok(i.cast::<PyInMemoryToolOutcomeStore>()?.clone().unbind())
}

/// `record.model_copy(update=update)` as the book's entry.
fn copied(
    record: &Bound<'_, PyAny>,
    update: &Bound<'_, PyDict>,
    key: OutcomeKey,
) -> PyResult<HostRecord> {
    let py = record.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    let object = record.call_method("model_copy", (), Some(&kwargs))?;
    let finished = object.getattr("state")?.eq("finished")?;
    Ok(HostRecord {
        key,
        finished,
        object: object.unbind(),
    })
}

fn record_started(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = me(i)?;
    let record = arg(a, "record")?.unbind();
    ready(
        i.py(),
        "InMemoryToolOutcomeStore.record_started",
        move |py| {
            let record = record.bind(py);
            let key = key_of(record)?;
            let held_finished = me.get().book.with(|book| book.holds_finished(&key));
            if held_finished {
                return Ok(py.None());
            }
            let update = PyDict::new(py);
            update.set_item("state", "started")?;
            update.set_item("outcome", py.None())?;
            let entry = copied(record, &update, key.clone())?;
            me.get()
                .book
                .with(|book| book.record_started(key, || entry));
            Ok(py.None())
        },
    )
}

fn record_finished(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = me(i)?;
    let record = arg(a, "record")?.unbind();
    ready(
        i.py(),
        "InMemoryToolOutcomeStore.record_finished",
        move |py| {
            let record = record.bind(py);
            let key = key_of(record)?;
            let held_finished = me.get().book.with(|book| book.holds_finished(&key));
            if held_finished {
                return Ok(PyBool::new(py, false).to_owned().into_any().unbind());
            }
            let update = PyDict::new(py);
            update.set_item("state", "finished")?;
            let entry = copied(record, &update, key.clone())?;
            let changed = me
                .get()
                .book
                .with(|book| book.record_finished(key, || entry));
            Ok(PyBool::new(py, changed).to_owned().into_any().unbind())
        },
    )
}

fn list_run(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = me(i)?;
    let tenant: String = arg(a, "tenant_id")?.extract()?;
    let run: String = arg(a, "run_id")?.extract()?;
    ready(i.py(), "InMemoryToolOutcomeStore.list_run", move |py| {
        let records: Vec<Py<PyAny>> = me.get().book.with(|book| {
            book.list_run(&tenant, &run)
                .map(|r| r.object.clone_ref(py))
                .collect()
        });
        Ok(PyList::new(py, records)?.into_any().unbind())
    })
}

fn discard(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = me(i)?;
    let tenant: String = arg(a, "tenant_id")?.extract()?;
    let run: String = arg(a, "run_id")?.extract()?;
    let ids: Vec<String> = arg(a, "invocation_ids")?
        .try_iter()?
        .map(|id| id?.extract())
        .collect::<PyResult<_>>()?;
    ready(i.py(), "InMemoryToolOutcomeStore.discard", move |py| {
        me.get().book.with(|book| book.discard(&tenant, &run, &ids));
        Ok(py.None())
    })
}

/// An identity for a call that has no durable intent record to borrow one from.
#[pyfunction]
fn new_invocation_id() -> String {
    core::new_invocation_id()
}

/// Every ``tool_use`` in history that no ``tool_result`` answers yet.
#[pyfunction]
fn unanswered_tool_uses<'py>(history: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyDict>> {
    let py = history.py();
    let messages = host_history(history, false)?;
    let out = PyDict::new(py);
    for (id, (m, b)) in core::unanswered_tool_use_positions(&messages) {
        out.set_item(id, messages[m].blocks[b].2.bind(py))?;
    }
    Ok(out)
}

/// Insert a replayed result after the call it answers, behind its earlier siblings.
#[pyfunction]
fn place_result_in_source_order(
    history: &Bound<'_, PyAny>,
    block: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let py = history.py();
    let messages = host_history(history, true)?;
    let id: String = block.getattr("tool_call_id")?.extract()?;
    let Some(at) = core::result_position(&messages, &id) else {
        return Ok(false);
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("role", facade_once!(py, TYPES, "MessageRole", "tool")?)?;
    kwargs.set_item("content_blocks", PyList::new(py, [block])?)?;
    let message = facade_once!(py, TYPES, "Message")?.call((), Some(&kwargs))?;
    history.call_method1("insert", (at, message))?;
    Ok(true)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyInMemoryToolOutcomeStore>()?;
    let store = py.get_type::<PyInMemoryToolOutcomeStore>();
    let co = Kind::Coroutine;
    AsyncMethod::install(&store, "record_started", "self, record", co, record_started)?;
    AsyncMethod::install(
        &store,
        "record_finished",
        "self, record",
        co,
        record_finished,
    )?;
    AsyncMethod::install(&store, "list_run", "self, tenant_id, run_id", co, list_run)?;
    AsyncMethod::install(
        &store,
        "discard",
        "self, tenant_id, run_id, invocation_ids",
        co,
        discard,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(new_invocation_id, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(unanswered_tool_uses, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(place_result_in_source_order, &ns)?,
    )?;
    Ok(())
}
