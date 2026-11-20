// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_call_ids` over the crate's
//! (`protocore::runtime::tool_call_ids`), and the engine's
//! `_tool_call_ids_in_use` of `protocore.runtime.query`.
//!
//! The rules are the crate's: which id a repeat takes, which open call a
//! delta belongs to, how a stored repeat is told apart. What is the host's is
//! read as the reference reads it: `ToolCallIdAssigner(taken)` keeps the
//! caller's own set and extends it in place, a delta it leaves alone is the
//! caller's object (`assign(delta) is delta`) and one it renames is
//! `delta.model_copy(update={"tool_call_id": ...})`; the rekeying answers the
//! caller's own message objects where it changed nothing.

use std::collections::HashSet;

use protocore::contracts::llm::ProviderDeltaKind;
use protocore::runtime::tool_call_ids::{
    self as core, Assigned, TakenIds, ToolCallIdAssigner as Assigner,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PySet, PyString};

use protocore::runtime::query_engine::QueryEngine;

use crate::bind::context_manager::common::{HostHistory, messages_of};
use crate::bind::leaves::{add_function, facade_attr};
use crate::engine::core::QueryEngineCore;
use crate::engine::slot_attrs::{self, SlotAttr};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.tool_call_ids";
const QUERY: &str = "protocore.runtime.query";
const AREA: &str = "stream";
const LLM: &str = "protocore.contracts.llm";

/// The crate's kind of a facade `ProviderDeltaKind` naming a call, `None`
/// for any other value.
fn call_kind(kind: &Bound<'_, PyAny>) -> PyResult<Option<ProviderDeltaKind>> {
    let members = facade_attr(kind.py(), LLM, "ProviderDeltaKind")?;
    for (member, native) in [
        ("tool_use_start", ProviderDeltaKind::ToolUseStart),
        ("tool_use_input", ProviderDeltaKind::ToolUseInput),
        ("tool_use_stop", ProviderDeltaKind::ToolUseStop),
    ] {
        if kind.is(&members.getattr(member)?) {
            return Ok(Some(native));
        }
    }
    Ok(None)
}

/// A host's set of ids, read and extended in place; the first error it
/// raises is kept and answered once the assignment is done.
struct HostTaken<'py> {
    set: Bound<'py, PyAny>,
    error: Option<PyErr>,
}

impl HostTaken<'_> {
    fn note(&mut self, error: PyErr) {
        self.error.get_or_insert(error);
    }
}

impl TakenIds for HostTaken<'_> {
    fn is_taken(&mut self, id: &str) -> bool {
        match self.set.contains(id) {
            Ok(found) => found,
            Err(error) => {
                self.note(error);
                false
            }
        }
    }

    fn take(&mut self, id: String) {
        if let Err(error) = self.set.call_method1("add", (id,)) {
            self.note(error);
        }
    }

    fn fresh(&mut self, provider_id: &str) -> String {
        match strings_of(&self.set) {
            Ok(taken) => core::fresh_tool_call_id(provider_id, &taken),
            Err(error) => {
                self.note(error);
                String::new()
            }
        }
    }
}

/// The strings of a host's set; anything else is refused as `re.match` of
/// the reference refuses it.
fn strings_of(set: &Bound<'_, PyAny>) -> PyResult<HashSet<String>> {
    let mut out = HashSet::new();
    for item in set.try_iter()? {
        let item = item?;
        let text = item.cast::<PyString>().map_err(|_| {
            pyo3::exceptions::PyTypeError::new_err("expected string or bytes-like object")
        })?;
        out.insert(text.to_str()?.to_owned());
    }
    Ok(out)
}

/// `fresh_tool_call_id(provider_id, taken)`.
#[pyfunction]
fn fresh_tool_call_id(provider_id: &str, taken: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::fresh_tool_call_id(provider_id, &strings_of(taken)?))
}

/// `ToolCallIdAssigner(taken)`: renames the calls of one response so none
/// repeats an id already in use; `taken` is the caller's set, extended in
/// place with every id issued.
#[pyclass(
    module = "protocore.runtime.tool_call_ids",
    name = "ToolCallIdAssigner"
)]
struct PyToolCallIdAssigner {
    taken: Py<PyAny>,
    native: Assigner,
}

crate::gc::gc_class!(PyToolCallIdAssigner { traverse: [taken] });

#[pymethods]
impl PyToolCallIdAssigner {
    #[new]
    fn new(taken: Py<PyAny>) -> Self {
        Self {
            taken,
            native: Assigner::new(),
        }
    }

    /// `assign(delta)`: `delta` carrying the conversation's id for its call.
    fn assign<'py>(&mut self, delta: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let py = delta.py();
        let provider_id = delta.getattr("tool_call_id")?;
        if !provider_id.is_truthy()? {
            return Ok(delta.clone());
        }
        let Some(kind) = call_kind(&delta.getattr("kind")?)? else {
            return Ok(delta.clone());
        };
        let provider_id: String = provider_id.extract()?;
        let mut taken = HostTaken {
            set: self.taken.bind(py).clone(),
            error: None,
        };
        let assignment = self.native.assign_in(kind, Some(&provider_id), &mut taken);
        if let Some(error) = taken.error {
            return Err(error);
        }
        if let Some((provider_id, call_id)) = &assignment.renamed_repeat {
            core::warn_repeat(provider_id, call_id);
        }
        match assignment.assigned {
            Assigned::Same => Ok(delta.clone()),
            Assigned::Renamed(call_id) => {
                let update = PyDict::new(py);
                update.set_item("tool_call_id", call_id)?;
                let kwargs = PyDict::new(py);
                kwargs.set_item("update", update)?;
                delta.call_method("model_copy", (), Some(&kwargs))
            }
        }
    }
}

/// `rekey_repeated_tool_call_ids(messages)`: the caller's own objects where
/// nothing changed, a new `Message` where an id was given.
#[pyfunction]
fn rekey_repeated_tool_call_ids(messages: &Bound<'_, PyAny>) -> PyResult<Vec<Py<PyAny>>> {
    let host = HostHistory::read(messages)?;
    let rekeyed = core::rekey_repeated_tool_call_ids(host.messages.clone());
    host.answer(messages.py(), &rekeyed)
}

/// `tool_call_ids_in(messages)`: a new `set`.
#[pyfunction]
fn tool_call_ids_in<'py>(messages: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PySet>> {
    let natives = messages_of(messages)?;
    let mut ids: Vec<String> = core::tool_call_ids_in(natives.iter().map(|m| &**m))
        .into_iter()
        .collect();
    ids.sort();
    PySet::new(messages.py(), ids)
}

/// `engine._tool_call_ids_used`: a set over the crate engine's own, so what
/// a host adds to it is what the next call is kept clear of.
#[pyclass(module = "protocore.runtime.query_engine", name = "_ToolCallIdsUsed")]
struct ToolCallIdsUsed {
    engine: QueryEngine,
}

#[pymethods]
impl ToolCallIdsUsed {
    fn add(&self, id: String) {
        self.engine.reserve_tool_call_ids([id]);
    }

    fn update(&self, ids: &Bound<'_, PyAny>) -> PyResult<()> {
        let ids = ids
            .try_iter()?
            .map(|id| id?.extract::<String>())
            .collect::<PyResult<Vec<_>>>()?;
        self.engine.reserve_tool_call_ids(ids);
        Ok(())
    }

    fn discard(&self, id: &str) {
        self.engine
            .with_state_host(|s| s.tool_call_ids_used.remove(id));
    }

    fn clear(&self) {
        self.engine
            .with_state_host(|s| s.tool_call_ids_used.clear());
    }

    fn __contains__(&self, id: &str) -> bool {
        self.engine
            .with_state_host(|s| s.tool_call_ids_used.contains(id))
    }

    fn __len__(&self) -> usize {
        self.engine.with_state_host(|s| s.tool_call_ids_used.len())
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        pyo3::types::PyList::new(py, self.engine.tool_call_ids_used())?
            .try_iter()
            .map(Bound::into_any)
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        PyFrozenSet::new(other.py(), self.engine.tool_call_ids_used())?.eq(other)
    }

    fn __repr__(&self) -> String {
        let ids = self.engine.tool_call_ids_used();
        if ids.is_empty() {
            return "set()".to_owned();
        }
        let shown: Vec<String> = ids
            .iter()
            .map(|id| protocore::prompts::str_repr(id))
            .collect();
        format!("{{{}}}", shown.join(", "))
    }
}

fn get_used(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        ToolCallIdsUsed {
            engine: engine.clone(),
        },
    )?
    .into_any())
}

fn set_used(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let ids = value
        .try_iter()?
        .map(|id| id?.extract::<String>())
        .collect::<PyResult<HashSet<String>>>()?;
    engine.with_state_host(|s| s.tool_call_ids_used = ids);
    Ok(())
}

#[pymethods]
impl QueryEngineCore {
    /// `reserve_tool_call_ids(ids)`: never give a new tool call any of `ids`.
    /// A bare string is refused: iterated, it would reserve its characters
    /// and leave the id itself free.
    fn reserve_tool_call_ids(&self, ids: &Bound<'_, PyAny>) -> PyResult<()> {
        if ids.is_instance_of::<PyString>() {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "reserve_tool_call_ids takes an iterable of ids, not a single id string",
            ));
        }
        let engine = self.engine("reserve_tool_call_ids")?;
        let ids = ids
            .try_iter()?
            .map(|id| id?.extract::<String>())
            .collect::<PyResult<Vec<_>>>()?;
        engine.reserve_tool_call_ids(ids);
        Ok(())
    }
}

/// `_tool_call_ids_in_use(engine, outbound, result)`: the engine's own set,
/// extended with the ids of the history, of `outbound` and of the calls
/// `result` already holds.
#[pyfunction]
fn _tool_call_ids_in_use(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    outbound: &Bound<'_, PyAny>,
    result: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = crate::engine::view::native_engine(engine)?;
    let outbound = messages_of(outbound)?;
    let mut attempt = Vec::new();
    for call in result.getattr("tool_calls")?.try_iter()? {
        attempt.push(call?.getattr("id")?.extract::<String>()?);
    }
    let history = native.history();
    native.with_state_host(|s| {
        core::extend_tool_call_ids(&mut s.tool_call_ids_used, history.iter());
        core::extend_tool_call_ids(&mut s.tool_call_ids_used, outbound.iter().map(|m| &**m));
        s.tool_call_ids_used.extend(attempt);
    });
    get_used(&native, py)
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("logging")?
                .call_method1("getLogger", (MODULE,))?
                .unbind(),
        ),
        "_TRAILING_NUMBER" => {
            let re = py.import("re")?;
            Some(
                re.call_method1(
                    "compile",
                    (core::TRAILING_NUMBER_PATTERN, re.getattr("DOTALL")?),
                )?
                .unbind(),
            )
        }
        "_CALL_DELTAS" => {
            let members = facade_attr(py, LLM, "ProviderDeltaKind")?;
            let kinds = core::CALL_DELTAS
                .iter()
                .map(|kind| members.getattr(kind.as_str()))
                .collect::<PyResult<Vec<_>>>()?;
            Some(PyFrozenSet::new(py, kinds)?.into_any().unbind())
        }
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_class::<PyToolCallIdAssigner>()?;
    for function in [
        wrap_pyfunction!(fresh_tool_call_id, &ns)?,
        wrap_pyfunction!(rekey_repeated_tool_call_ids, &ns)?,
        wrap_pyfunction!(tool_call_ids_in, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)?;
    let query = namespace::module(m, QUERY)?;
    add_function(
        &query,
        QUERY,
        wrap_pyfunction!(_tool_call_ids_in_use, &query)?,
    )?;
    slot_attrs::register(
        m.py(),
        SlotAttr {
            name: "_tool_call_ids_used",
            area: AREA,
            get: get_used,
            set: set_used,
            del: None,
        },
    )
}
