// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.tests_support.runtime`: `InMemoryRuntime` (a mutable
//! dataclass with slots, built with the dataclass declarations so
//! `dataclasses` reads it as the pin's) and `build_in_memory_runtime`,
//! every in-memory adapter and a fixed constants snapshot in one bundle.

use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyTuple};

use crate::bind::providers::support::{Field, declare_dataclass};

/// The fields of `InMemoryRuntime`, in order, with their annotations.
const FIELDS: [(&str, &str); 15] = [
    ("tenant_id", "str"),
    ("rc", "LoopConstants"),
    ("rc_provider", "StaticRuntimeConstantsProvider"),
    ("event_bus", "EventBus"),
    ("llm", "InMemoryLLMProvider"),
    ("blob", "InMemoryBlobStore"),
    ("search", "InMemorySearchIndex"),
    ("skills", "InMemorySkillStore"),
    ("agents", "InMemoryAgentDispatch"),
    ("sessions", "InMemorySessionStore"),
    ("runs", "InMemoryRunStore"),
    ("events", "InMemoryEventStream"),
    ("hooks", "InMemoryHookManager"),
    ("todos", "InMemoryTodoStorage"),
    ("tools", "InMemoryToolRegistry"),
];

/// `InMemoryRuntime`: fifteen fields, each settable, compared and shown
/// as a dataclass compares and shows them.
#[pyclass(
    module = "protocore.tests_support.runtime",
    name = "InMemoryRuntime",
    subclass,
    weakref
)]
pub(crate) struct PyInMemoryRuntime {
    values: Vec<Py<PyAny>>,
}

crate::gc::gc_class!(PyInMemoryRuntime {
    traverse: [values],
    clear: [values]
});

impl PyInMemoryRuntime {
    fn index(name: &str) -> Option<usize> {
        FIELDS.iter().position(|(field, _)| *field == name)
    }

    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.values.iter().map(|v| v.clone_ref(py)))
    }
}

#[pymethods]
impl PyInMemoryRuntime {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let mut values: Vec<Option<Py<PyAny>>> = (0..FIELDS.len()).map(|_| None).collect();
        if args.len() > FIELDS.len() {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "InMemoryRuntime.__init__() takes {} positional arguments but {} were given",
                FIELDS.len() + 1,
                args.len() + 1
            )));
        }
        for (i, value) in args.iter().enumerate() {
            values[i] = Some(value.unbind());
        }
        if let Some(kwargs) = kwargs {
            for (key, value) in kwargs.iter() {
                let key: String = key.extract()?;
                let Some(i) = Self::index(&key) else {
                    return Err(crate::types::interpreter::unexpected_keyword(
                        kwargs.py(),
                        "InMemoryRuntime.__init__",
                        std::iter::once("self").chain(FIELDS.iter().map(|(name, _)| *name)),
                        &key,
                    ));
                };
                if values[i].is_some() {
                    return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                        "InMemoryRuntime.__init__() got multiple values for argument '{key}'"
                    )));
                }
                values[i] = Some(value.unbind());
            }
        }
        let missing: Vec<String> = FIELDS
            .iter()
            .zip(&values)
            .filter(|(_, v)| v.is_none())
            .map(|((name, _), _)| format!("'{name}'"))
            .collect();
        if !missing.is_empty() {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "InMemoryRuntime.__init__() missing {} required positional argument{}: {}",
                missing.len(),
                if missing.len() == 1 { "" } else { "s" },
                missing.join(", ")
            )));
        }
        let _ = py;
        Ok(Self {
            values: values.into_iter().map(|v| v.expect("checked")).collect(),
        })
    }

    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        match Self::index(name) {
            Some(i) => Ok(self.values[i].clone_ref(py)),
            None => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                "'InMemoryRuntime' object has no attribute '{name}'"
            ))),
        }
    }

    fn __setattr__(&mut self, py: Python<'_>, name: &str, value: Py<PyAny>) -> PyResult<()> {
        match Self::index(name) {
            Some(i) => {
                self.values[i] = value;
                Ok(())
            }
            None => Err(crate::types::interpreter::slots_setattr_error(
                py,
                "InMemoryRuntime",
                name,
                false,
            )),
        }
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: pyo3::basic::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let mine = slf.borrow().fields(py)?;
        let theirs = other.cast::<Self>()?.borrow().fields(py)?;
        let answer = match op {
            pyo3::basic::CompareOp::Eq => mine.eq(theirs)?,
            pyo3::basic::CompareOp::Ne => mine.ne(theirs)?,
            _ => return Ok(py.NotImplemented()),
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let py = slf.py();
        let me = slf.borrow();
        let mut parts = Vec::new();
        for ((name, _), value) in FIELDS.iter().zip(&me.values) {
            parts.push(format!("{name}={}", value.bind(py).repr()?));
        }
        Ok(format!(
            "{}({})",
            slf.get_type().qualname()?,
            parts.join(", ")
        ))
    }
}

const RUNTIME: &str = "protocore.tests_support.runtime";
const ADAPTERS: &str = "protocore.tests_support.adapters";

/// The bundle's adapters: field name and class, in field order.
const ADAPTER_FIELDS: [(&str, &str); 11] = [
    ("llm", "InMemoryLLMProvider"),
    ("blob", "InMemoryBlobStore"),
    ("search", "InMemorySearchIndex"),
    ("skills", "InMemorySkillStore"),
    ("agents", "InMemoryAgentDispatch"),
    ("sessions", "InMemorySessionStore"),
    ("runs", "InMemoryRunStore"),
    ("events", "InMemoryEventStream"),
    ("hooks", "InMemoryHookManager"),
    ("todos", "InMemoryTodoStorage"),
    ("tools", "InMemoryToolRegistry"),
];

/// The tenant of a runtime built without one.
pub(crate) const DEFAULT_TENANT: &str = "test-tenant";

#[pyfunction]
#[pyo3(signature = (*, tenant_id = DEFAULT_TENANT.to_owned(), rc_overrides = None))]
fn build_in_memory_runtime<'py>(
    py: Python<'py>,
    tenant_id: String,
    rc_overrides: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let overrides = match rc_overrides {
        Some(o) if o.is_truthy()? => o.cast_into::<PyDict>()?,
        _ => PyDict::new(py),
    };
    let constants = py.import("protocore.runtime.runtime_constants")?;
    let rc = constants
        .getattr("default_runtime_constants")?
        .call((), Some(&overrides))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tenant_id", tenant_id)?;
    kwargs.set_item("rc", &rc)?;
    kwargs.set_item(
        "rc_provider",
        constants
            .getattr("StaticRuntimeConstantsProvider")?
            .call1((&rc,))?,
    )?;
    kwargs.set_item(
        "event_bus",
        py.import("protocore.events")?
            .getattr("EventBus")?
            .call0()?,
    )?;
    let adapters = py.import(ADAPTERS)?;
    for (field, class) in ADAPTER_FIELDS {
        kwargs.set_item(field, adapters.getattr(class)?.call0()?)?;
    }
    py.get_type::<PyInMemoryRuntime>().call((), Some(&kwargs))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let runtime = py.get_type::<PyInMemoryRuntime>();
    declare_dataclass(
        &runtime,
        FIELDS
            .iter()
            .map(|(name, annotation)| Field {
                name,
                annotation,
                default: None,
            })
            .collect(),
        false,
    )?;
    runtime.setattr(
        "__slots__",
        PyTuple::new(py, FIELDS.iter().map(|(name, _)| *name))?,
    )?;
    // A mutable dataclass is unhashable.
    runtime.setattr("__hash__", py.None())?;
    crate::surface::namespace::publish(m, RUNTIME, "InMemoryRuntime", runtime.into_any())?;
    crate::surface::namespace::publish(
        m,
        RUNTIME,
        "build_in_memory_runtime",
        wrap_pyfunction!(build_in_memory_runtime, m)?.into_any(),
    )
}
