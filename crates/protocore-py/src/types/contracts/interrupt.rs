// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.interrupt`: what a run is waiting for.
//!
//! `PendingInterrupt` and `InterruptResolution` are the pin's frozen, slotted
//! dataclasses as native classes (`native_dataclass!`): their fields are the
//! Python objects a caller gave, so `payload` travels verbatim and `kind` is
//! the facade's `InterruptKind` member. The enumerations and
//! `InterruptResolutionError` stay the facade's Python classes. The rules of
//! `plan_resolution` - which decision answers which wait, an empty answer,
//! an expired wait, corrected arguments off an approval, an undecided wait -
//! are the crate's (`protocore::contracts::interrupt`); the binding reads the
//! interrupts and the map into the crate's values, asks it, and pairs the
//! caller's own objects in the order the run parked them.

use indexmap::IndexMap;
use protocore::contracts::interrupt::{
    self as core, InterruptDecision, InterruptKind, InterruptResolution, PendingInterrupt,
};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFrozenSet, PyInt, PyList, PyString, PyTuple};

use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::native_dataclass;

const MODULE: &str = "protocore.contracts.interrupt";

native_dataclass!(
    PyPendingInterrupt,
    "PendingInterrupt",
    "protocore.contracts.interrupt"
);
native_dataclass!(
    PyInterruptResolution,
    "InterruptResolution",
    "protocore.contracts.interrupt"
);

fn error(py: Python<'_>, message: String) -> PyErr {
    match facade_attr(py, MODULE, "InterruptResolutionError")
        .and_then(|kind| kind.call1((message,)))
    {
        Ok(made) => PyErr::from_value(made),
        Err(failed) => failed,
    }
}

/// An `int` that is not a `bool`.
fn plain_int(value: &Bound<'_, PyAny>) -> bool {
    value.is_instance_of::<PyInt>() && !value.is_instance_of::<PyBool>()
}

fn is_mapping(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    let mapping = value.py().import("collections.abc")?.getattr("Mapping")?;
    value.is_instance(&mapping)
}

/// A non-empty `str`.
fn identity(value: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    match value.cast::<PyString>() {
        Ok(text) if !text.is_empty()? => Ok(Some(text.to_str()?.to_string())),
        _ => Ok(None),
    }
}

#[pymethods]
impl PyPendingInterrupt {
    /// Whether this wait can no longer be answered at `now_ms`.
    fn is_expired(&self, py: Python<'_>, now_ms: Bound<'_, PyAny>) -> PyResult<bool> {
        let expires = self.field(py, "expires_at_ms");
        if expires.is_none() {
            return Ok(false);
        }
        now_ms.ge(expires)
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("interrupt_id", self.field(py, "interrupt_id"))?;
        out.set_item("kind", self.field(py, "kind").getattr("value")?)?;
        out.set_item("tool_call_id", self.field(py, "tool_call_id"))?;
        out.set_item("tool_name", self.field(py, "tool_name"))?;
        let payload = py
            .import("builtins")?
            .getattr("dict")?
            .call1((self.field(py, "payload"),))?;
        out.set_item("payload", payload)?;
        out.set_item("created_at_ms", self.field(py, "created_at_ms"))?;
        out.set_item("expires_at_ms", self.field(py, "expires_at_ms"))?;
        Ok(out)
    }

    /// Read one back, refusing a record whose kind this build cannot place.
    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        data: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let get = |key: &str| -> PyResult<Bound<'py, PyAny>> { data.call_method1("get", (key,)) };
        let raw_kind = get("kind")?;
        let kind = match facade_attr(py, MODULE, "InterruptKind")?.call1((raw_kind.str()?,)) {
            Ok(kind) => kind,
            Err(failed) if failed.is_instance_of::<pyo3::exceptions::PyValueError>(py) => {
                let raised = error(
                    py,
                    format!(
                        "pending interrupt names an unknown kind {}",
                        raw_kind.repr()?
                    ),
                );
                raised.set_cause(py, Some(failed));
                return Err(raised);
            }
            Err(failed) => return Err(failed),
        };
        let interrupt_id = get("interrupt_id")?;
        let tool_call_id = get("tool_call_id")?;
        if identity(&interrupt_id)?.is_none() {
            return Err(error(py, "pending interrupt has no interrupt_id".into()));
        }
        if identity(&tool_call_id)?.is_none() {
            return Err(error(
                py,
                format!(
                    "pending interrupt {} has no tool_call_id",
                    interrupt_id.repr()?
                ),
            ));
        }
        let payload = get("payload")?;
        let expires = get("expires_at_ms")?;
        let created = get("created_at_ms")?;
        let tool_name = get("tool_name")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("interrupt_id", interrupt_id)?;
        kwargs.set_item("kind", kind)?;
        kwargs.set_item("tool_call_id", tool_call_id)?;
        kwargs.set_item(
            "tool_name",
            if tool_name.is_instance_of::<PyString>() {
                tool_name
            } else {
                PyString::new(py, "").into_any()
            },
        )?;
        let copied = match is_mapping(&payload)? {
            true => py.import("builtins")?.getattr("dict")?.call1((&payload,))?,
            false => PyDict::new(py).into_any(),
        };
        kwargs.set_item("payload", copied)?;
        kwargs.set_item(
            "created_at_ms",
            if plain_int(&created) {
                created
            } else {
                0i64.into_pyobject(py)?.into_any()
            },
        )?;
        kwargs.set_item(
            "expires_at_ms",
            if plain_int(&expires) {
                expires
            } else {
                py.None().into_bound(py)
            },
        )?;
        cls.call((), Some(&kwargs))
    }
}

#[pymethods]
impl PyInterruptResolution {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("interrupt_id", self.field(py, "interrupt_id"))?;
        out.set_item("decision", self.field(py, "decision").getattr("value")?)?;
        let updated = self.field(py, "updated_input");
        if updated.is_none() {
            out.set_item("updated_input", py.None())?;
        } else {
            out.set_item(
                "updated_input",
                py.import("builtins")?.getattr("dict")?.call1((updated,))?,
            )?;
        }
        out.set_item("answer", self.field(py, "answer"))?;
        out.set_item("reason", self.field(py, "reason"))?;
        Ok(out)
    }

    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        data: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let get = |key: &str| -> PyResult<Bound<'py, PyAny>> { data.call_method1("get", (key,)) };
        let raw = get("decision")?;
        let decision = match facade_attr(py, MODULE, "InterruptDecision")?.call1((raw.str()?,)) {
            Ok(decision) => decision,
            Err(failed) if failed.is_instance_of::<pyo3::exceptions::PyValueError>(py) => {
                let raised = error(
                    py,
                    format!("resolution names an unknown decision {}", raw.repr()?),
                );
                raised.set_cause(py, Some(failed));
                return Err(raised);
            }
            Err(failed) => return Err(failed),
        };
        let interrupt_id = get("interrupt_id")?;
        if identity(&interrupt_id)?.is_none() {
            return Err(error(py, "resolution has no interrupt_id".into()));
        }
        let updated = get("updated_input")?;
        let answer = get("answer")?;
        let reason = get("reason")?;
        let none = py.None().into_bound(py);
        let kwargs = PyDict::new(py);
        kwargs.set_item("interrupt_id", interrupt_id)?;
        kwargs.set_item("decision", decision)?;
        kwargs.set_item(
            "updated_input",
            if is_mapping(&updated)? {
                py.import("builtins")?.getattr("dict")?.call1((&updated,))?
            } else {
                none.clone()
            },
        )?;
        kwargs.set_item(
            "answer",
            if answer.is_instance_of::<PyString>() {
                answer
            } else {
                none.clone()
            },
        )?;
        kwargs.set_item(
            "reason",
            if reason.is_instance_of::<PyString>() {
                reason
            } else {
                none
            },
        )?;
        cls.call((), Some(&kwargs))
    }
}

/// Mint an identity for one wait.
#[pyfunction]
fn new_interrupt_id() -> String {
    core::new_interrupt_id()
}

/// The durable form of everything a run is waiting for.
#[pyfunction]
fn serialise_interrupts<'py>(interrupts: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let out = PyList::empty(interrupts.py());
    for item in interrupts.try_iter()? {
        out.append(item?.call_method0("to_dict")?)?;
    }
    Ok(out)
}

/// Read the durable form back, or refuse it.
#[pyfunction]
fn deserialise_interrupts<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    let py = value.py();
    if value.is_none() {
        return Ok(PyTuple::empty(py));
    }
    let Ok(items) = value.cast::<PyList>() else {
        return Err(error(
            py,
            format!(
                "pending interrupts must be a list, got {}",
                value.get_type().name()?
            ),
        ));
    };
    let class = py.get_type::<PyPendingInterrupt>();
    let mut parsed = Vec::with_capacity(items.len());
    for item in items.iter() {
        if !is_mapping(&item)? {
            return Err(error(
                py,
                format!(
                    "pending interrupt must be a mapping, got {}",
                    item.get_type().name()?
                ),
            ));
        }
        parsed.push(class.call_method1("from_dict", (item,))?);
    }
    PyTuple::new(py, parsed)
}

/// Add `interrupt` to the open set, keyed on the call it parks.
#[pyfunction]
fn park_interrupt<'py>(
    interrupts: &Bound<'py, PyAny>,
    interrupt: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = interrupts.py();
    let items: Vec<Bound<'py, PyAny>> = interrupts.try_iter()?.collect::<PyResult<_>>()?;
    let call = interrupt.getattr("tool_call_id")?;
    for (index, existing) in items.iter().enumerate() {
        if existing.getattr("tool_call_id")?.eq(&call)? {
            let kwargs = PyDict::new(py);
            kwargs.set_item("interrupt_id", existing.getattr("interrupt_id")?)?;
            kwargs.set_item("kind", interrupt.getattr("kind")?)?;
            kwargs.set_item("tool_call_id", &call)?;
            let name = interrupt.getattr("tool_name")?;
            kwargs.set_item(
                "tool_name",
                if name.is_truthy()? {
                    name
                } else {
                    existing.getattr("tool_name")?
                },
            )?;
            kwargs.set_item("payload", interrupt.getattr("payload")?)?;
            kwargs.set_item("created_at_ms", existing.getattr("created_at_ms")?)?;
            kwargs.set_item("expires_at_ms", interrupt.getattr("expires_at_ms")?)?;
            let replaced = py
                .get_type::<PyPendingInterrupt>()
                .call((), Some(&kwargs))?;
            let mut out = items.clone();
            out[index] = replaced;
            return PyTuple::new(py, out);
        }
    }
    let mut out = items;
    out.push(interrupt.clone());
    PyTuple::new(py, out)
}

/// Drop the wait that has been answered, by either of its two names.
#[pyfunction]
#[pyo3(signature = (interrupts, *, interrupt_id=None, tool_call_id=None))]
fn release_interrupt<'py>(
    interrupts: &Bound<'py, PyAny>,
    interrupt_id: Option<Bound<'py, PyAny>>,
    tool_call_id: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyTuple>> {
    let mut kept = Vec::new();
    for item in interrupts.try_iter()? {
        let item = item?;
        let by_id = match &interrupt_id {
            Some(id) => item.getattr("interrupt_id")?.eq(id)?,
            None => false,
        };
        let by_call = match &tool_call_id {
            Some(id) => item.getattr("tool_call_id")?.eq(id)?,
            None => false,
        };
        if !(by_id || by_call) {
            kept.push(item);
        }
    }
    PyTuple::new(interrupts.py(), kept)
}

fn find_by<'py>(
    interrupts: &Bound<'py, PyAny>,
    field: &str,
    wanted: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    for item in interrupts.try_iter()? {
        let item = item?;
        if item.getattr(field)?.eq(wanted)? {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

#[pyfunction]
fn find_interrupt<'py>(
    interrupts: &Bound<'py, PyAny>,
    interrupt_id: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    find_by(interrupts, "interrupt_id", interrupt_id)
}

#[pyfunction]
fn find_interrupt_for_call<'py>(
    interrupts: &Bound<'py, PyAny>,
    tool_call_id: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    find_by(interrupts, "tool_call_id", tool_call_id)
}

#[pyfunction]
fn interrupts_of_kind<'py>(
    interrupts: &Bound<'py, PyAny>,
    kind: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let mut kept = Vec::new();
    for item in interrupts.try_iter()? {
        let item = item?;
        if item.getattr("kind")?.is(kind) {
            kept.push(item);
        }
    }
    PyTuple::new(interrupts.py(), kept)
}

/// The value of a facade enumeration member, as the crate's enumeration.
fn member<T: std::str::FromStr>(value: &Bound<'_, PyAny>) -> PyResult<Option<T>> {
    let text = match value.getattr("value") {
        Ok(text) => text,
        Err(_) => return Ok(None),
    };
    Ok(text.extract::<String>().ok().and_then(|t| t.parse().ok()))
}

/// The crate's reading of one interrupt: the fields the rules read.
fn read_interrupt(item: &Bound<'_, PyAny>) -> PyResult<Option<PendingInterrupt>> {
    let Some(kind) = member::<InterruptKind>(&item.getattr("kind")?)? else {
        return Ok(None);
    };
    let Ok(interrupt_id) = item.getattr("interrupt_id")?.extract::<String>() else {
        return Ok(None);
    };
    let expires = item.getattr("expires_at_ms")?;
    let expires_at_ms = match expires.is_none() {
        true => None,
        false => match expires.extract::<i64>() {
            Ok(value) => Some(value),
            Err(_) => return Ok(None),
        },
    };
    Ok(Some(PendingInterrupt {
        interrupt_id,
        kind,
        tool_call_id: String::new(),
        tool_name: String::new(),
        payload: Default::default(),
        created_at_ms: 0,
        expires_at_ms,
    }))
}

pub(crate) fn read_resolution(item: &Bound<'_, PyAny>) -> PyResult<Option<InterruptResolution>> {
    let Some(decision) = member::<InterruptDecision>(&item.getattr("decision")?)? else {
        return Ok(None);
    };
    let Ok(interrupt_id) = item.getattr("interrupt_id")?.extract::<String>() else {
        return Ok(None);
    };
    let updated = item.getattr("updated_input")?;
    let answer = item.getattr("answer")?;
    let answer = match answer.is_none() {
        true => None,
        false => match answer.extract::<String>() {
            Ok(text) => Some(text),
            Err(_) => return Ok(None),
        },
    };
    Ok(Some(InterruptResolution {
        interrupt_id,
        decision,
        updated_input: (!updated.is_none()).then(Default::default),
        answer,
        reason: None,
    }))
}

/// Pair every open interrupt with its decision, or refuse the map.
#[pyfunction]
#[pyo3(signature = (interrupts, resolutions, *, allow_partial=false, now_ms=None))]
fn plan_resolution<'py>(
    interrupts: &Bound<'py, PyAny>,
    resolutions: &Bound<'py, PyAny>,
    allow_partial: bool,
    now_ms: Option<i64>,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = interrupts.py();
    let items: Vec<Bound<'py, PyAny>> = interrupts.try_iter()?.collect::<PyResult<_>>()?;
    let mut open = Vec::with_capacity(items.len());
    for item in &items {
        match read_interrupt(item)? {
            Some(read) => open.push(read),
            None => {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "plan_resolution: {} is not a pending interrupt",
                    item.repr()?
                )));
            }
        }
    }
    let entries: Vec<(Bound<'py, PyAny>, Bound<'py, PyAny>)> = resolutions
        .call_method0("items")?
        .try_iter()?
        .map(|pair| pair.and_then(|p| p.extract()))
        .collect::<PyResult<_>>()?;
    let mut map = IndexMap::new();
    for (key, resolution) in &entries {
        let key: String = key.extract()?;
        match read_resolution(resolution)? {
            Some(read) => {
                map.insert(key, read);
            }
            None => {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "plan_resolution: {} is not an interrupt resolution",
                    resolution.repr()?
                )));
            }
        }
    }
    if let Err(refused) = core::plan_resolution(&open, &map, allow_partial, now_ms) {
        return Err(error(py, refused.0));
    }
    let mut pairs = Vec::new();
    for item in items {
        let id = item.getattr("interrupt_id")?;
        if resolutions.contains(&id)? {
            let resolution = resolutions.get_item(&id)?;
            pairs.push(PyTuple::new(py, [item, resolution])?);
        }
    }
    PyTuple::new(py, pairs)
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    if name != "LEGAL_DECISIONS" {
        return Ok(None);
    }
    let kinds = facade_attr(py, MODULE, "InterruptKind")?;
    let decisions = facade_attr(py, MODULE, "InterruptDecision")?;
    let out = PyDict::new(py);
    for kind in [
        InterruptKind::Approval,
        InterruptKind::Question,
        InterruptKind::ExternalCall,
    ] {
        let members: Vec<Bound<'_, PyAny>> = kind
            .legal_decisions()
            .iter()
            .map(|decision| decisions.call1((decision.as_str(),)))
            .collect::<PyResult<_>>()?;
        out.set_item(
            kinds.call1((kind.as_str(),))?,
            PyFrozenSet::new(py, &members)?,
        )?;
    }
    Ok(Some(out.into_any().unbind()))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyPendingInterrupt>()?;
    ns.add_class::<PyInterruptResolution>()?;
    add_function(&ns, MODULE, wrap_pyfunction!(new_interrupt_id, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(serialise_interrupts, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(deserialise_interrupts, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(park_interrupt, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(release_interrupt, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(find_interrupt, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(find_interrupt_for_call, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(interrupts_of_kind, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(plan_resolution, &ns)?)?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
