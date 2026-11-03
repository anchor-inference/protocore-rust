// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.memory`: the scope grammar, the record a store keeps,
//! the outcome of a write, a ranked hit, the request a write policy is asked
//! about and its verdict. The enumerations and the error classes stay the
//! facade's Python classes; the store and policy Protocols are the facade's too.

use protocore::contracts::memory as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple, PyType};

use super::checked;
use super::typed;
use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.memory";

typed::store_hooks!(ScopeRefHooks, PyScopeRef, core::ScopeRef, "ScopeRef", []);
typed::store_hooks!(
    MemoryProvenanceHooks,
    PyMemoryProvenance,
    core::MemoryProvenance,
    "MemoryProvenance",
    []
);
typed::store_hooks!(
    MemoryRecordHooks,
    PyMemoryRecord,
    core::MemoryRecord,
    "MemoryRecord",
    ["metadata"]
);
typed::store_hooks!(
    MemoryWriteResultHooks,
    PyMemoryWriteResult,
    core::MemoryWriteResult,
    "MemoryWriteResult",
    []
);
typed::store_hooks!(
    MemoryHitHooks,
    PyMemoryHit,
    core::MemoryHit,
    "MemoryHit",
    []
);
typed::store_hooks!(
    MemoryWriteRequestHooks,
    PyMemoryWriteRequest,
    core::MemoryWriteRequest,
    "MemoryWriteRequest",
    ["extra"]
);
typed::store_hooks!(
    MemoryWriteVerdictHooks,
    PyMemoryWriteVerdict,
    core::MemoryWriteVerdict,
    "MemoryWriteVerdict",
    ["metadata", "result_metadata"]
);

frozen_py_model!(
    PyScopeRef,
    "ScopeRef",
    "protocore.contracts.memory",
    core::ScopeRef,
    interned = [],
    host = [],
    validate = checked,
    hooks = ScopeRefHooks,
);
crate::model_class_meta!(PyScopeRef, "ScopeRef");
crate::model_pydantic_schema!(PyScopeRef);

frozen_py_model!(
    PyMemoryProvenance,
    "MemoryProvenance",
    "protocore.contracts.memory",
    core::MemoryProvenance,
    interned = [],
    host = [],
    validate = checked,
    hooks = MemoryProvenanceHooks,
);
crate::model_class_meta!(PyMemoryProvenance, "MemoryProvenance");
crate::model_pydantic_schema!(PyMemoryProvenance);

frozen_py_model!(
    PyMemoryRecord,
    "MemoryRecord",
    "protocore.contracts.memory",
    core::MemoryRecord,
    interned = [],
    host = [],
    validate = checked,
    hooks = MemoryRecordHooks,
    // `metadata` is a `dict[str, Any]`: it reads back what the caller put in.
    mirror = ["metadata"],
);
crate::model_class_meta!(PyMemoryRecord, "MemoryRecord");
crate::model_pydantic_schema!(PyMemoryRecord);

frozen_py_model!(
    PyMemoryWriteResult,
    "MemoryWriteResult",
    "protocore.contracts.memory",
    core::MemoryWriteResult,
    interned = [],
    host = [],
    validate = checked,
    hooks = MemoryWriteResultHooks,
);
crate::model_class_meta!(PyMemoryWriteResult, "MemoryWriteResult");
crate::model_pydantic_schema!(PyMemoryWriteResult);

frozen_py_model!(
    PyMemoryHit,
    "MemoryHit",
    "protocore.contracts.memory",
    core::MemoryHit,
    interned = [],
    host = [],
    validate = checked,
    hooks = MemoryHitHooks,
);
crate::model_class_meta!(PyMemoryHit, "MemoryHit");
crate::model_pydantic_schema!(PyMemoryHit);

frozen_py_model!(
    PyMemoryWriteRequest,
    "MemoryWriteRequest",
    "protocore.contracts.memory",
    core::MemoryWriteRequest,
    interned = [],
    host = [],
    validate = checked,
    hooks = MemoryWriteRequestHooks,
    mirror = ["extra"],
);
crate::model_class_meta!(PyMemoryWriteRequest, "MemoryWriteRequest");
crate::model_pydantic_schema!(PyMemoryWriteRequest);

frozen_py_model!(
    PyMemoryWriteVerdict,
    "MemoryWriteVerdict",
    "protocore.contracts.memory",
    core::MemoryWriteVerdict,
    interned = [],
    host = [],
    validate = checked,
    hooks = MemoryWriteVerdictHooks,
    mirror = ["metadata", "result_metadata"],
);
crate::model_class_meta!(PyMemoryWriteVerdict, "MemoryWriteVerdict");
crate::model_pydantic_schema!(PyMemoryWriteVerdict);

#[pymethods]
impl PyScopeRef {
    /// `(scope_value, scope_key)` — the canonical storage key fragment.
    fn as_tuple<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let scope = slf.getattr("scope")?.getattr("value")?;
        let key = slf.getattr("scope_key")?;
        PyTuple::new(slf.py(), [scope, key])
    }
}

#[pymethods]
impl PyMemoryWriteVerdict {
    /// Let the write land, amended as given.
    #[classmethod]
    #[pyo3(signature = (*args, kind=None, metadata=None, source_refs=None, salience=None, result_metadata=None))]
    fn allow<'py>(
        cls: &Bound<'py, PyType>,
        args: &Bound<'py, PyTuple>,
        kind: Option<Bound<'py, PyAny>>,
        metadata: Option<Bound<'py, PyAny>>,
        source_refs: Option<Bound<'py, PyAny>>,
        salience: Option<Bound<'py, PyAny>>,
        result_metadata: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        if !args.is_empty() {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "MemoryWriteVerdict.allow() takes 1 positional argument but {} were given",
                args.len() + 1
            )));
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("kind", kind)?;
        kwargs.set_item("metadata", copied_dict(py, metadata)?)?;
        kwargs.set_item("source_refs", copied_list(py, source_refs)?)?;
        kwargs.set_item("salience", salience)?;
        kwargs.set_item("result_metadata", copied_dict(py, result_metadata)?)?;
        cls.call((), Some(&kwargs))
    }

    /// Refuse the write; `message` is what the model reads.
    #[classmethod]
    #[pyo3(signature = (message, *, result_metadata=None))]
    fn refuse<'py>(
        cls: &Bound<'py, PyType>,
        message: Bound<'py, PyAny>,
        result_metadata: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let kwargs = PyDict::new(py);
        kwargs.set_item("refused", true)?;
        kwargs.set_item("message", message)?;
        kwargs.set_item("result_metadata", copied_dict(py, result_metadata)?)?;
        cls.call((), Some(&kwargs))
    }
}

/// `dict(value or {})`.
fn copied_dict<'py>(
    py: Python<'py>,
    value: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    match value {
        Some(given) if given.is_truthy()? => py.get_type::<PyDict>().call1((given,)),
        _ => Ok(PyDict::new(py).into_any()),
    }
}

/// `list(value or ())`.
fn copied_list<'py>(
    py: Python<'py>,
    value: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    match value {
        Some(given) if given.is_truthy()? => py
            .get_type::<pyo3::types::PyList>()
            .call1((given,))
            .map(Bound::into_any),
        _ => Ok(pyo3::types::PyList::empty(py).into_any()),
    }
}

/// `blocked_memory_placeholder(text, *, reason=None)`: what a flagged entry is
/// rendered as instead of its text. `text` is never read and `reason` is
/// formatted as an f-string does, whatever it is.
#[pyfunction]
#[pyo3(signature = (text, *, reason=None))]
fn blocked_memory_placeholder(
    text: &Bound<'_, PyAny>,
    reason: Option<&Bound<'_, PyAny>>,
) -> PyResult<String> {
    let _ = text;
    match reason {
        Some(reason) if reason.is_truthy()? => {
            let shown = reason.str()?.to_string_lossy().into_owned();
            Ok(core::blocked_memory_placeholder("", Some(&shown)))
        }
        _ => Ok(core::blocked_memory_placeholder("", None)),
    }
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    match name {
        "DEFAULT_RECALL_SCOPES" => {
            let scope = facade_attr(py, MODULE, "MemoryScope")?;
            let members: Vec<Bound<'_, PyAny>> = core::DEFAULT_RECALL_SCOPES
                .iter()
                .map(|member| scope.getattr(member.member_name()))
                .collect::<PyResult<_>>()?;
            Ok(Some(PyTuple::new(py, members)?.into_any().unbind()))
        }
        "MEMORY_SOURCE_KINDS" => Ok(Some(
            PyTuple::new(py, core::MEMORY_SOURCE_KINDS)?
                .into_any()
                .unbind(),
        )),
        "MEMORY_KINDS" => Ok(Some(
            PyTuple::new(py, core::MEMORY_KINDS)?.into_any().unbind(),
        )),
        _ => Ok(None),
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyScopeRef>()?;
    ns.add_class::<PyMemoryProvenance>()?;
    ns.add_class::<PyMemoryRecord>()?;
    ns.add_class::<PyMemoryWriteResult>()?;
    ns.add_class::<PyMemoryHit>()?;
    ns.add_class::<PyMemoryWriteRequest>()?;
    ns.add_class::<PyMemoryWriteVerdict>()?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(blocked_memory_placeholder, &ns)?,
    )?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
