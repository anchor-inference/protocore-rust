// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.context.ledger`: the compaction ledger and the
//! operator's quotes, and the operator-turn tests of compaction.
//!
//! `Ledger` is the crate's ledger behind a Python object. Its fields read as
//! the reference's (`operator` a list of `OperatorQuote`, the rest as
//! `to_dict` states them) and are rebuilt from the dict form when assigned;
//! a list read off it is a copy, so appending to it changes nothing.

use std::collections::HashMap;
use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple, PyType};
use serde_json::Value;

use protocore::contracts::types::{Message, ToolResultBlock};
use protocore::runtime::context::compaction as cp;
use protocore::runtime::context::ledger as core;

use super::models::{History, core_of, py_of};
use crate::bind::leaves::add_function;
use crate::surface::namespace;
use crate::types::pydantic::{json_to_py, py_to_value};
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const LEDGER: &str = "protocore.runtime.context.ledger";
const COMPACTION: &str = "protocore.runtime.context.compaction";

const QUOTE_FIELDS: &[&str] = &["text", "source", "label", "seeded"];
const LEDGER_FIELDS: &[&str] = &[
    "operator",
    "operator_dropped",
    "seeded_dropped",
    "files",
    "identifiers",
    "files_seeded",
    "errors",
    "errors_seeded",
    "open_items",
    "plan_at",
    "earlier_open",
    "earlier_plan_at",
    "compacted_messages",
    "own_content",
];

fn frozen_error(py: Python<'_>, class: &str, name: &str, fields: &[&str], delete: bool) -> PyErr {
    if !fields.contains(&name) {
        return crate::types::interpreter::slotted_unknown_name_error(py, class, name, delete);
    }
    let verb = if delete { "delete" } else { "assign to" };
    match py
        .import("dataclasses")
        .and_then(|m| m.getattr("FrozenInstanceError"))
        .and_then(|kind| kind.call1((format!("cannot {verb} field '{name}'"),)))
    {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}

// ---- OperatorQuote -----------------------------------------------------------

/// One passage of the operator's, whole, and where it can be read again.
#[pyclass(
    frozen,
    name = "OperatorQuote",
    module = "protocore.runtime.context.ledger"
)]
pub(crate) struct PyOperatorQuote {
    pub(crate) inner: core::OperatorQuote,
}

impl PyOperatorQuote {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                PyString::new(py, &self.inner.text).into_any(),
                PyString::new(py, &self.inner.source).into_any(),
                PyString::new(py, &self.inner.label).into_any(),
                PyBool::new(py, self.inner.seeded).to_owned().into_any(),
            ],
        )
    }
}

#[pymethods]
impl PyOperatorQuote {
    #[new]
    #[pyo3(signature = (text, source=String::new(), label=String::new(), seeded=false))]
    fn new(text: String, source: String, label: String, seeded: bool) -> Self {
        Self {
            inner: core::OperatorQuote::seeded(text, source, label, seeded),
        }
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, QUOTE_FIELDS)?.unbind())
    }

    #[getter]
    fn text(&self) -> &str {
        &self.inner.text
    }

    #[getter]
    fn source(&self) -> &str {
        &self.inner.source
    }

    #[getter]
    fn label(&self) -> &str {
        &self.inner.label
    }

    #[getter]
    fn seeded(&self) -> bool {
        self.inner.seeded
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.to_dict())
    }

    #[classmethod]
    fn from_value(_cls: &Bound<'_, PyType>, value: &Bound<'_, PyAny>) -> PyResult<Option<Self>> {
        let json = if value.is_instance_of::<PyDict>() {
            py_to_value(value)?
        } else if value.is_truthy()? {
            Value::String(value.str()?.to_string())
        } else {
            Value::Null
        };
        Ok(core::OperatorQuote::from_value(&json).map(|inner| Self { inner }))
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "OperatorQuote", name, QUOTE_FIELDS, false))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_error(py, "OperatorQuote", name, QUOTE_FIELDS, true))
    }

    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        Ok((slf.get_type().into_any(), slf.get().fields(slf.py())?))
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
        let equal = slf.get().inner == other.get().inner;
        let answer = if matches!(op, CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(&self) -> String {
        use protocore::prompts::str_repr;
        format!(
            "OperatorQuote(text={}, source={}, label={}, seeded={})",
            str_repr(&self.inner.text),
            str_repr(&self.inner.source),
            str_repr(&self.inner.label),
            if self.inner.seeded { "True" } else { "False" }
        )
    }
}

// ---- Ledger ------------------------------------------------------------------

/// The structured state behind the ledger message.
#[pyclass(name = "Ledger", module = "protocore.runtime.context.ledger")]
pub(crate) struct PyLedger {
    pub(crate) inner: core::Ledger,
}

/// Calls of a host's predicate over messages the crate reads, by the
/// message's allocation; the first error it raises is kept.
pub(crate) struct Predicate<'a, 'py> {
    pub callable: &'a Bound<'py, PyAny>,
    pub objects: &'a HashMap<*const Message, Bound<'py, PyAny>>,
    pub raised: std::cell::RefCell<Option<PyErr>>,
}

impl Predicate<'_, '_> {
    pub(crate) fn ask(&self, message: &Message) -> bool {
        if self.raised.borrow().is_some() {
            return false;
        }
        let Some(obj) = self.objects.get(&(message as *const Message)) else {
            return false;
        };
        match self.callable.call1((obj,)).and_then(|v| v.is_truthy()) {
            Ok(answer) => answer,
            Err(error) => {
                self.raised.borrow_mut().replace(error);
                false
            }
        }
    }

    pub(crate) fn check(&self) -> PyResult<()> {
        match self.raised.borrow_mut().take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

pub(crate) fn objects_of<'py>(
    history: &History<'py>,
) -> HashMap<*const Message, Bound<'py, PyAny>> {
    history
        .messages
        .iter()
        .zip(&history.objects)
        .map(|(m, o)| (Arc::as_ptr(m), o.clone()))
        .collect()
}

#[pymethods]
impl PyLedger {
    #[new]
    #[pyo3(signature = (operator=None, operator_dropped=0, seeded_dropped=0, files=None, identifiers=None, files_seeded=0, errors=None, errors_seeded=0, open_items=None, plan_at=0.0, earlier_open=None, earlier_plan_at=0.0, compacted_messages=0, own_content=false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        operator: Option<&Bound<'_, PyAny>>,
        operator_dropped: i64,
        seeded_dropped: i64,
        files: Option<&Bound<'_, PyAny>>,
        identifiers: Option<&Bound<'_, PyAny>>,
        files_seeded: i64,
        errors: Option<&Bound<'_, PyAny>>,
        errors_seeded: i64,
        open_items: Option<&Bound<'_, PyAny>>,
        plan_at: f64,
        earlier_open: Option<&Bound<'_, PyAny>>,
        earlier_plan_at: f64,
        compacted_messages: i64,
        own_content: bool,
    ) -> PyResult<Self> {
        let mut this = Self {
            inner: core::Ledger::default(),
        };
        for (name, value) in [
            ("operator", operator),
            ("files", files),
            ("identifiers", identifiers),
            ("errors", errors),
            ("open_items", open_items),
            ("earlier_open", earlier_open),
        ] {
            if let Some(value) = value {
                this.assign(py, name, value)?;
            }
        }
        this.inner.operator_dropped = operator_dropped;
        this.inner.seeded_dropped = seeded_dropped;
        this.inner.files_seeded = files_seeded.max(0) as usize;
        this.inner.errors_seeded = errors_seeded.max(0) as usize;
        this.inner.plan_at = plan_at;
        this.inner.earlier_plan_at = earlier_plan_at;
        this.inner.compacted_messages = compacted_messages;
        this.inner.own_content = own_content;
        Ok(this)
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, LEDGER_FIELDS)?.unbind())
    }

    #[getter]
    fn operator(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let quotes = slf
            .borrow()
            .inner
            .operator
            .iter()
            .map(|q| Py::new(py, PyOperatorQuote { inner: q.clone() }))
            .collect::<PyResult<Vec<_>>>()?;
        watched(slf, "operator", PyList::new(py, quotes)?.into_any())
    }

    #[getter]
    fn operator_dropped(&self) -> i64 {
        self.inner.operator_dropped
    }

    #[getter]
    fn compacted_messages(&self) -> i64 {
        self.inner.compacted_messages
    }

    #[getter]
    fn seeded_dropped(&self) -> i64 {
        self.inner.seeded_dropped
    }

    #[getter]
    fn own_content(&self) -> bool {
        self.inner.own_content
    }

    #[getter]
    fn plan_at(&self) -> f64 {
        self.inner.plan_at
    }

    #[getter]
    fn earlier_plan_at(&self) -> f64 {
        self.inner.earlier_plan_at
    }

    #[getter]
    fn files_seeded(&self) -> usize {
        self.inner.files_seeded
    }

    #[getter]
    fn errors_seeded(&self) -> usize {
        self.inner.errors_seeded
    }

    #[getter]
    fn earlier_open(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let held = slf.borrow().part(slf.py(), "earlier_open")?;
        watched(slf, "earlier_open", held.into_bound(slf.py()))
    }

    #[getter]
    fn files(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let held = slf.borrow().part(slf.py(), "files")?;
        watched(slf, "files", held.into_bound(slf.py()))
    }

    #[getter]
    fn identifiers(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let held = slf.borrow().part(slf.py(), "identifiers")?;
        watched(slf, "identifiers", held.into_bound(slf.py()))
    }

    #[getter]
    fn errors(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let held = slf.borrow().part(slf.py(), "errors")?;
        watched(slf, "errors", held.into_bound(slf.py()))
    }

    #[getter]
    fn open_items(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let held = slf.borrow().part(slf.py(), "open_items")?;
        watched(slf, "open_items", held.into_bound(slf.py()))
    }

    fn __setattr__(&mut self, py: Python<'_>, name: &str, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.assign(py, name, &value)
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.to_dict())
    }

    #[classmethod]
    fn from_dict(_cls: &Bound<'_, PyType>, data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let json = if data.is_instance_of::<PyDict>() {
            py_to_value(data)?
        } else {
            Value::Null
        };
        Ok(Self {
            inner: core::Ledger::from_dict(&json).map_err(ledger_error)?,
        })
    }

    fn merge(&mut self, other: PyRef<'_, PyLedger>) {
        let other = other.inner.clone();
        self.inner.merge(&other);
    }

    #[pyo3(signature = (path, action, *, seeded=false))]
    fn _touch(&mut self, path: &str, action: &str, seeded: bool) {
        self.inner.touch(path, action, seeded);
    }

    #[pyo3(signature = (kind, value, rank, context=""))]
    fn _identifier(&mut self, kind: &str, value: &str, rank: i64, context: &str) {
        self.inner.identifier(kind, value, rank, context);
    }

    #[pyo3(signature = (line, *, seeded=false))]
    fn _error(&mut self, line: &str, seeded: bool) {
        self.inner.error(line, seeded);
    }

    fn as_earlier_run(&mut self) {
        self.inner.as_earlier_run();
    }

    #[pyo3(signature = (messages, *, roles=None, is_operator, skip, tool_names=None, source=""))]
    #[allow(clippy::too_many_arguments)]
    fn absorb(
        &mut self,
        messages: &Bound<'_, PyAny>,
        roles: Option<PyRef<'_, PyToolRoleMap>>,
        is_operator: &Bound<'_, PyAny>,
        skip: &Bound<'_, PyAny>,
        tool_names: Option<HashMap<String, String>>,
        source: &str,
    ) -> PyResult<()> {
        let history = History::read(messages)?;
        let objects = objects_of(&history);
        let operator = Predicate {
            callable: is_operator,
            objects: &objects,
            raised: Default::default(),
        };
        let skipping = Predicate {
            callable: skip,
            objects: &objects,
            raised: Default::default(),
        };
        let names: Option<HashMap<&str, &str>> = tool_names
            .as_ref()
            .map(|n| n.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect());
        let roles = roles.map(|r| r.inner.clone()).unwrap_or_default();
        self.inner.absorb(
            history.messages.iter().map(|m| m.as_ref()),
            &roles,
            &|m| operator.ask(m),
            &|m| skipping.ask(m),
            names.as_ref(),
            source,
        );
        operator.check()?;
        skipping.check()
    }

    #[pyo3(signature = (block, *, tool_name, source="", seeded=false))]
    fn absorb_result(
        &mut self,
        block: &Bound<'_, PyAny>,
        tool_name: &str,
        source: &str,
        seeded: bool,
    ) -> PyResult<()> {
        let block: ToolResultBlock = core_of(block, "ToolResultBlock")?;
        self.inner.absorb_result(&block, tool_name, source, seeded);
        Ok(())
    }

    fn budget(&self, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
        Ok(self.inner.budget(&*snapshot_of(rc)?))
    }

    #[pyo3(signature = (rc, budget_tokens=None))]
    fn render(&self, rc: &Bound<'_, PyAny>, budget_tokens: Option<i64>) -> PyResult<String> {
        Ok(self.inner.render(&*snapshot_of(rc)?, budget_tokens))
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
        let equal = slf.borrow().inner.to_dict() == other.borrow().inner.to_dict();
        let answer = if matches!(op, CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    #[classattr]
    #[allow(non_upper_case_globals)]
    const __hash__: Option<Py<PyAny>> = None;

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let parts = LEDGER_FIELDS
            .iter()
            .map(|name| Ok(format!("{name}={}", slf.getattr(*name)?.repr()?)))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(format!("Ledger({})", parts.join(", ")))
    }
}

/// The views of a ledger's containers: a `dict` or `list` of what the field
/// holds now, whose changes are written back to the ledger. The pin's field
/// is the container itself, so `ledger.files[path] = action` changes the
/// ledger; the view's content is a copy taken when the field is read.
const LEDGER_VIEWS: &std::ffi::CStr = cr#"
class _Dict(dict):
    __slots__ = ("_owner", "_name")

    def __reduce__(self):
        return (dict, (dict(self),))

    def __copy__(self):
        return dict(self)

    def copy(self):
        return dict(self)


class _List(list):
    __slots__ = ("_owner", "_name")

    def __reduce__(self):
        return (list, (list(self),))

    def __copy__(self):
        return list(self)

    def copy(self):
        return list(self)


def _push_dict(view):
    setattr(view._owner, view._name, dict(view))


def _push_list(view):
    setattr(view._owner, view._name, list(view))


for _name in ("__setitem__", "__delitem__", "pop", "popitem", "clear", "update", "setdefault", "__ior__"):
    def _make(name):
        method = getattr(dict, name)

        def changed(self, *args, **kwargs):
            answer = method(self, *args, **kwargs)
            _push_dict(self)
            return answer

        changed.__name__ = name
        return changed

    setattr(_Dict, _name, _make(_name))

for _name in (
    "__setitem__", "__delitem__", "append", "extend", "insert", "pop", "remove", "clear", "sort", "reverse",
    "__iadd__", "__imul__",
):
    def _make(name):
        method = getattr(list, name)

        def changed(self, *args, **kwargs):
            answer = method(self, *args, **kwargs)
            _push_list(self)
            return answer

        changed.__name__ = name
        return changed

    setattr(_List, _name, _make(_name))


def watch(owner, name, content):
    view = _Dict(content) if isinstance(content, dict) else _List(content)
    view._owner = owner
    view._name = name
    return view
"#;

fn ledger_views(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyModule>> = pyo3::sync::PyOnceLock::new();
    let module = CELL.get_or_try_init(py, || -> PyResult<Py<PyModule>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        Ok(PyModule::from_code(py, LEDGER_VIEWS, &file, c"protocore._rs._ledger_views")?.unbind())
    })?;
    Ok(module.bind(py))
}

/// `content` as the view that writes its changes back to `field` of `owner`.
fn watched(
    owner: &Bound<'_, PyLedger>,
    field: &str,
    content: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    Ok(ledger_views(owner.py())?
        .getattr("watch")?
        .call1((owner, field, content))?
        .unbind())
}

/// A count read off a JSON value, as the dataclass holds it.
/// The error `int()` / `float()` raise on a value of a persisted ledger.
fn ledger_error(error: core::LedgerValueError) -> PyErr {
    match error {
        core::LedgerValueError::Value(text) => pyo3::exceptions::PyValueError::new_err(text),
        core::LedgerValueError::Type(text) => pyo3::exceptions::PyTypeError::new_err(text),
    }
}

fn json_count(value: &Value) -> usize {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0)
            .max(0) as usize,
        Value::Bool(flag) => usize::from(*flag),
        _ => 0,
    }
}

impl PyLedger {
    fn part(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.to_dict()[name])
    }

    fn assign(&mut self, py: Python<'_>, name: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        if !LEDGER_FIELDS.contains(&name) {
            return Err(crate::types::interpreter::slots_setattr_error(
                py, "Ledger", name, false,
            ));
        }
        let mut state = self.inner.to_dict();
        let json = if name == "operator" {
            let mut quotes = Vec::new();
            for item in value.try_iter()? {
                let item = item?;
                match item.cast::<PyOperatorQuote>() {
                    Ok(q) => quotes.push(q.get().inner.to_dict()),
                    Err(_) => quotes.push(py_to_value(&item)?),
                }
            }
            Value::Array(quotes)
        } else {
            py_to_value(value)?
        };
        state[name] = json.clone();
        // The counts of what an earlier run recorded are attributes of their
        // own: assigning a container leaves them as they were.
        let (files_seeded, errors_seeded) = (self.inner.files_seeded, self.inner.errors_seeded);
        self.inner = core::Ledger::from_dict(&state).map_err(ledger_error)?;
        self.inner.files_seeded = files_seeded;
        self.inner.errors_seeded = errors_seeded;
        // The counts of what an earlier run recorded are the dataclass's own
        // attributes: the state's reader clamps them to what is held.
        match name {
            "files_seeded" => self.inner.files_seeded = json_count(&json),
            "errors_seeded" => self.inner.errors_seeded = json_count(&json),
            _ => {}
        }
        let _ = py;
        Ok(())
    }
}

// ---- functions ---------------------------------------------------------------

/// `is_ledger(message)`.
#[pyfunction]
fn is_ledger(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_ledger(&core_of::<Message>(message, "Message")?))
}

/// `ledger_from_history(history)`.
#[pyfunction]
fn ledger_from_history(history: &Bound<'_, PyAny>) -> PyResult<PyLedger> {
    let history = History::read(history)?;
    Ok(PyLedger {
        inner: core::ledger_from_history(history.messages.iter().map(|m| m.as_ref()))
            .map_err(ledger_error)?,
    })
}

/// `is_seeded_message(message)`.
#[pyfunction]
fn is_seeded_message(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_seeded_message(&core_of::<Message>(
        message, "Message",
    )?))
}

/// `ledger_message(ledger, rc)`.
#[pyfunction]
fn ledger_message(
    py: Python<'_>,
    ledger: PyRef<'_, PyLedger>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<Option<Py<PyAny>>> {
    let rc = snapshot_of(rc)?;
    core::ledger_message(&ledger.inner, &rc)
        .map(|m| py_of(py, "Message", &m))
        .transpose()
}

/// `operator_words(message, *, is_operator)`.
#[pyfunction]
#[pyo3(signature = (message, *, is_operator))]
fn operator_words(
    message: &Bound<'_, PyAny>,
    is_operator: &Bound<'_, PyAny>,
) -> PyResult<Vec<String>> {
    let core: Message = core_of(message, "Message")?;
    let mut objects = HashMap::new();
    objects.insert(&core as *const Message, message.clone());
    let ask = Predicate {
        callable: is_operator,
        objects: &objects,
        raised: Default::default(),
    };
    let words = core::operator_words(&core, &|m| ask.ask(m));
    ask.check()?;
    Ok(words)
}

/// `_is_plain_operator_turn(message)`.
#[pyfunction]
#[pyo3(name = "_is_plain_operator_turn")]
fn is_plain_operator_turn(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::is_plain_operator_turn(&core_of::<Message>(
        message, "Message",
    )?))
}

/// `_is_compaction_artefact(message)`.
#[pyfunction]
#[pyo3(name = "_is_compaction_artefact")]
fn is_compaction_artefact(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cp::is_compaction_artefact(&core_of::<Message>(
        message, "Message",
    )?))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, LEDGER)?;
    ns.add_class::<PyOperatorQuote>()?;
    ns.add_class::<PyLedger>()?;
    for f in [
        wrap_pyfunction!(is_ledger, &ns)?,
        wrap_pyfunction!(is_seeded_message, &ns)?,
        wrap_pyfunction!(ledger_from_history, &ns)?,
        wrap_pyfunction!(ledger_message, &ns)?,
        wrap_pyfunction!(operator_words, &ns)?,
    ] {
        add_function(&ns, LEDGER, f)?;
    }
    let ns = namespace::module(m, COMPACTION)?;
    add_function(
        &ns,
        COMPACTION,
        wrap_pyfunction!(is_plain_operator_turn, &ns)?,
    )?;
    add_function(
        &ns,
        COMPACTION,
        wrap_pyfunction!(is_compaction_artefact, &ns)?,
    )?;
    Ok(())
}
