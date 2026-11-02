// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;

use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyModule, PyTuple, PyType};
use serde_json::Value;

use protocore::contracts::workspace::{
    DEFAULT_WORKSPACE_LIFECYCLE, WorkspaceHit, WorkspaceLifecycle, WorkspaceScope,
    WorkspaceScopeRef, WorkspaceUnit, WorkspaceWriteDecision, WorkspaceWriteOutcome,
    decode_content_str, encode_content_json,
};

use crate::compat::{
    GivenFields, datetime_to_py, dump_value, extract_datetime, extract_f64, extract_i64,
    intern_enum_hash, intern_enum_iter, json_from_py, json_to_py, load_json, load_value,
    merge_args_kwargs, optional_field, py_to_value, pydantic_validation_error, register_submodule,
    require_field,
};

fn ve(py: Python<'_>, title: &str, msg: &str) -> PyErr {
    pydantic_validation_error(py, title, msg)
}

const SCOPE_ATTRS: &[&str] = &["session", "task", "project", "knowledge_base"];
const LIFECYCLE_ATTRS: &[&str] = &["scratch", "durable"];
const WRITE_DECISION_ATTRS: &[&str] = &["created", "replaced", "unchanged"];

const SCOPE_REF_FIELDS: &[&str] = &["scope", "scope_key"];
const UNIT_FIELDS: &[&str] = &[
    "id",
    "tenant_id",
    "scope",
    "scope_key",
    "path",
    "lifecycle",
    "size_bytes",
    "sha256",
    "content_type",
    "searchable_text",
    "summary",
    "metadata",
    "source_refs",
    "embedding",
    "content",
    "version",
    "created_at",
    "updated_at",
    "last_accessed_at",
    "access_count",
];
const OUTCOME_FIELDS: &[&str] = &["unit", "decision", "evicted_paths"];
const HIT_FIELDS: &[&str] = &["unit", "score"];

fn intern_attr(py: Python<'_>, module: &str, cls_name: &str, attr: &str) -> PyResult<Py<PyAny>> {
    let cls = py.import(module)?.getattr(cls_name)?;
    Ok(cls.getattr(attr)?.unbind())
}

fn intern_scope_member(py: Python<'_>, inner: WorkspaceScope) -> PyResult<Py<PyWorkspaceScope>> {
    let cls = py
        .import("protocore._native.contracts.workspace")?
        .getattr("WorkspaceScope")?;
    Ok(cls
        .getattr(inner.as_str())?
        .cast::<PyWorkspaceScope>()?
        .clone()
        .unbind())
}

fn intern_lifecycle_member(
    py: Python<'_>,
    inner: WorkspaceLifecycle,
) -> PyResult<Py<PyWorkspaceLifecycle>> {
    let cls = py
        .import("protocore._native.contracts.workspace")?
        .getattr("WorkspaceLifecycle")?;
    Ok(cls
        .getattr(inner.as_str())?
        .cast::<PyWorkspaceLifecycle>()?
        .clone()
        .unbind())
}

fn intern_ws_decision_member(
    py: Python<'_>,
    inner: WorkspaceWriteDecision,
) -> PyResult<Py<PyWorkspaceWriteDecision>> {
    let cls = py
        .import("protocore._native.contracts.workspace")?
        .getattr("WorkspaceWriteDecision")?;
    Ok(cls
        .getattr(inner.as_str())?
        .cast::<PyWorkspaceWriteDecision>()?
        .clone()
        .unbind())
}

fn intern_scope(py: Python<'_>, scope: WorkspaceScope) -> PyResult<Py<PyAny>> {
    intern_attr(
        py,
        "protocore.contracts.workspace",
        "WorkspaceScope",
        scope.as_str(),
    )
    .or_else(|_| {
        intern_attr(
            py,
            "protocore._native.contracts.workspace",
            "WorkspaceScope",
            scope.as_str(),
        )
    })
}

fn intern_lifecycle(py: Python<'_>, lc: WorkspaceLifecycle) -> PyResult<Py<PyAny>> {
    intern_attr(
        py,
        "protocore.contracts.workspace",
        "WorkspaceLifecycle",
        lc.as_str(),
    )
    .or_else(|_| {
        intern_attr(
            py,
            "protocore._native.contracts.workspace",
            "WorkspaceLifecycle",
            lc.as_str(),
        )
    })
}

fn intern_decision(py: Python<'_>, decision: WorkspaceWriteDecision) -> PyResult<Py<PyAny>> {
    intern_attr(
        py,
        "protocore.contracts.workspace",
        "WorkspaceWriteDecision",
        decision.as_str(),
    )
    .or_else(|_| {
        intern_attr(
            py,
            "protocore._native.contracts.workspace",
            "WorkspaceWriteDecision",
            decision.as_str(),
        )
    })
}

fn extract_scope(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<WorkspaceScope> {
    if let Ok(own) = v.cast::<PyWorkspaceScope>() {
        return Ok(own.get().inner);
    }
    let s: String = v
        .extract()
        .map_err(|_| ve(py, title, "Input should be a valid WorkspaceScope"))?;
    WorkspaceScope::from_wire(&s)
        .ok_or_else(|| ve(py, title, &format!("{s:?} is not a valid WorkspaceScope")))
}

fn extract_lifecycle(
    py: Python<'_>,
    title: &str,
    v: &Bound<'_, PyAny>,
) -> PyResult<WorkspaceLifecycle> {
    if let Ok(own) = v.cast::<PyWorkspaceLifecycle>() {
        return Ok(own.get().inner);
    }
    let s: String = v
        .extract()
        .map_err(|_| ve(py, title, "Input should be a valid WorkspaceLifecycle"))?;
    WorkspaceLifecycle::from_wire(&s).ok_or_else(|| {
        ve(
            py,
            title,
            &format!("{s:?} is not a valid WorkspaceLifecycle"),
        )
    })
}

fn extract_decision(
    py: Python<'_>,
    title: &str,
    v: &Bound<'_, PyAny>,
) -> PyResult<WorkspaceWriteDecision> {
    if let Ok(own) = v.cast::<PyWorkspaceWriteDecision>() {
        return Ok(own.get().inner);
    }
    let s: String = v
        .extract()
        .map_err(|_| ve(py, title, "Input should be a valid WorkspaceWriteDecision"))?;
    WorkspaceWriteDecision::from_wire(&s).ok_or_else(|| {
        ve(
            py,
            title,
            &format!("{s:?} is not a valid WorkspaceWriteDecision"),
        )
    })
}

fn extract_str_list(v: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    v.extract()
}

fn extract_metadata(
    py: Python<'_>,
    title: &str,
    v: &Bound<'_, PyAny>,
) -> PyResult<IndexMap<String, Value>> {
    load_value(json_from_py(v)?).map_err(|e| ve(py, title, &e))
}

fn extract_embedding(v: &Bound<'_, PyAny>) -> PyResult<Vec<f64>> {
    let mut out = Vec::new();
    for item in v.try_iter()? {
        out.push(extract_f64(&item?)?);
    }
    Ok(out)
}

fn extract_content(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<Option<Vec<u8>>> {
    if v.is_none() {
        return Ok(None);
    }
    if let Ok(b) = v.cast::<PyBytes>() {
        return Ok(Some(b.as_bytes().to_vec()));
    }
    if let Ok(b) = v.extract::<Vec<u8>>() {
        return Ok(Some(b));
    }
    if let Ok(s) = v.extract::<String>() {
        return decode_content_str(&s)
            .map(Some)
            .map_err(|e| ve(py, title, &e.0));
    }
    Err(ve(
        py,
        title,
        "WorkspaceUnit.content must be bytes, a string, or null",
    ))
}

fn wrap_unit(py: Python<'_>, inner: WorkspaceUnit) -> PyResult<Py<PyWorkspaceUnit>> {
    Py::new(
        py,
        PyWorkspaceUnit {
            inner,
            given: GivenFields::unrecorded(),
        },
    )
}

#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceScope",
    module = "protocore.contracts.workspace"
)]
#[derive(Clone, Copy)]
struct PyWorkspaceScope {
    inner: WorkspaceScope,
}

#[pymethods]
impl PyWorkspaceScope {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return intern_scope_member(py, own.get().inner);
        }
        let s: String = value.extract().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "{value} is not a valid WorkspaceScope"
            ))
        })?;
        let inner = WorkspaceScope::from_wire(&s).ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!("{s:?} is not a valid WorkspaceScope"))
        })?;
        intern_scope_member(py, inner)
    }

    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }

    fn __repr__(&self) -> String {
        format!(
            "<WorkspaceScope.{}: '{}'>",
            self.inner.as_str(),
            self.inner.as_str()
        )
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        intern_enum_hash(py, self.inner.as_str())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.inner.as_str() == s);
        }
        Ok(false)
    }

    #[getter]
    fn value(&self) -> &'static str {
        self.inner.as_str()
    }

    #[classmethod]
    fn __iter__<'py>(cls: &Bound<'py, PyType>) -> PyResult<Bound<'py, PyAny>> {
        intern_enum_iter(cls, SCOPE_ATTRS)
    }

    #[classmethod]
    fn __len__(_cls: &Bound<'_, PyType>) -> usize {
        WorkspaceScope::ALL.len()
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceLifecycle",
    module = "protocore.contracts.workspace"
)]
#[derive(Clone, Copy)]
struct PyWorkspaceLifecycle {
    inner: WorkspaceLifecycle,
}

#[pymethods]
impl PyWorkspaceLifecycle {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return intern_lifecycle_member(py, own.get().inner);
        }
        let s: String = value.extract().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "{value} is not a valid WorkspaceLifecycle"
            ))
        })?;
        let inner = WorkspaceLifecycle::from_wire(&s).ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "{s:?} is not a valid WorkspaceLifecycle"
            ))
        })?;
        intern_lifecycle_member(py, inner)
    }

    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }

    fn __repr__(&self) -> String {
        format!(
            "<WorkspaceLifecycle.{}: '{}'>",
            self.inner.as_str(),
            self.inner.as_str()
        )
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        intern_enum_hash(py, self.inner.as_str())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.inner.as_str() == s);
        }
        Ok(false)
    }

    #[getter]
    fn value(&self) -> &'static str {
        self.inner.as_str()
    }

    #[classmethod]
    fn __iter__<'py>(cls: &Bound<'py, PyType>) -> PyResult<Bound<'py, PyAny>> {
        intern_enum_iter(cls, LIFECYCLE_ATTRS)
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceWriteDecision",
    module = "protocore.contracts.workspace"
)]
#[derive(Clone, Copy)]
struct PyWorkspaceWriteDecision {
    inner: WorkspaceWriteDecision,
}

#[pymethods]
impl PyWorkspaceWriteDecision {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return intern_ws_decision_member(py, own.get().inner);
        }
        let s: String = value.extract().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "{value} is not a valid WorkspaceWriteDecision"
            ))
        })?;
        let inner = WorkspaceWriteDecision::from_wire(&s).ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "{s:?} is not a valid WorkspaceWriteDecision"
            ))
        })?;
        intern_ws_decision_member(py, inner)
    }

    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }

    fn __repr__(&self) -> String {
        format!(
            "<WorkspaceWriteDecision.{}: '{}'>",
            self.inner.as_str(),
            self.inner.as_str()
        )
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        intern_enum_hash(py, self.inner.as_str())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.inner.as_str() == s);
        }
        Ok(false)
    }

    #[getter]
    fn value(&self) -> &'static str {
        self.inner.as_str()
    }

    #[classmethod]
    fn __iter__<'py>(cls: &Bound<'py, PyType>) -> PyResult<Bound<'py, PyAny>> {
        intern_enum_iter(cls, WRITE_DECISION_ATTRS)
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceScopeRef",
    module = "protocore.contracts.workspace"
)]
#[derive(Clone)]
struct PyWorkspaceScopeRef {
    inner: WorkspaceScopeRef,
    given: GivenFields,
}

#[pymethods]
impl PyWorkspaceScopeRef {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let title = "WorkspaceScopeRef";
        let fields = merge_args_kwargs(py, title, SCOPE_REF_FIELDS, args, kwargs)?;
        let scope = extract_scope(py, title, &require_field(py, title, &fields, "scope")?)?;
        let scope_key: String = require_field(py, title, &fields, "scope_key")?.extract()?;
        let inner = WorkspaceScopeRef { scope, scope_key };
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Self {
            inner,
            given: GivenFields::from_py(fields.as_any())?,
        })
    }

    #[getter]
    fn scope(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_scope(py, self.inner.scope)
    }

    #[getter]
    fn scope_key(&self) -> String {
        self.inner.scope_key.clone()
    }

    fn as_tuple(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(
            py,
            [self.inner.scope.as_str(), self.inner.scope_key.as_str()],
        )?
        .unbind()
        .into_any())
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_with(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            |py, mode| {
                let d = PyDict::new(py);
                if matches!(mode, Some("json")) {
                    d.set_item("scope", slf.inner.scope.as_str())?;
                } else {
                    d.set_item("scope", intern_scope(py, slf.inner.scope)?)?;
                }
                d.set_item("scope_key", slf.inner.scope_key.as_str())?;
                Ok(d.unbind().into_any())
            },
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let title = "WorkspaceScopeRef";
        if let Ok(fields) = obj.cast::<PyDict>() {
            let scope = extract_scope(py, title, &require_field(py, title, fields, "scope")?)?;
            let scope_key: String = require_field(py, title, fields, "scope_key")?.extract()?;
            let inner = WorkspaceScopeRef { scope, scope_key };
            inner.validate().map_err(|e| ve(py, title, &e.0))?;
            return Ok(Py::new(
                py,
                Self {
                    inner,
                    given: GivenFields::from_py(&obj)?,
                },
            )?);
        }
        let inner: WorkspaceScopeRef =
            load_value(py_to_value(&obj)?).map_err(|e| ve(py, title, &e))?;
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Py::new(
            py,
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let inner: WorkspaceScopeRef =
            load_json(text).map_err(|e| ve(py, "WorkspaceScopeRef", &e))?;
        inner
            .validate()
            .map_err(|e| ve(py, "WorkspaceScopeRef", &e.0))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(py, Self { inner, given })?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceUnit",
    module = "protocore.contracts.workspace"
)]
#[derive(Clone)]
struct PyWorkspaceUnit {
    inner: WorkspaceUnit,
    given: GivenFields,
}

impl PyWorkspaceUnit {
    fn from_fields(py: Python<'_>, fields: &Bound<'_, PyDict>) -> PyResult<Self> {
        let title = "WorkspaceUnit";
        let id: String = require_field(py, title, fields, "id")?.extract()?;
        let tenant_id: String = require_field(py, title, fields, "tenant_id")?.extract()?;
        let scope = extract_scope(py, title, &require_field(py, title, fields, "scope")?)?;
        let scope_key: String = require_field(py, title, fields, "scope_key")?.extract()?;
        let path: String = require_field(py, title, fields, "path")?.extract()?;
        let lifecycle = match optional_field(fields, "lifecycle")? {
            Some(v) => extract_lifecycle(py, title, &v)?,
            None => DEFAULT_WORKSPACE_LIFECYCLE,
        };
        let size_bytes = extract_i64(&require_field(py, title, fields, "size_bytes")?)?;
        let sha256: String = require_field(py, title, fields, "sha256")?.extract()?;
        let content_type = match optional_field(fields, "content_type")? {
            Some(v) => v.extract()?,
            None => "text/plain; charset=utf-8".into(),
        };
        let searchable_text = match optional_field(fields, "searchable_text")? {
            Some(v) => v.extract()?,
            None => String::new(),
        };
        let summary = match optional_field(fields, "summary")? {
            Some(v) => Some(v.extract()?),
            None => None,
        };
        let metadata = match optional_field(fields, "metadata")? {
            Some(v) => extract_metadata(py, title, &v)?,
            None => IndexMap::new(),
        };
        let source_refs = match optional_field(fields, "source_refs")? {
            Some(v) => extract_str_list(&v)?,
            None => vec![],
        };
        let embedding = match optional_field(fields, "embedding")? {
            Some(v) => Some(extract_embedding(&v)?),
            None => None,
        };
        let content = match optional_field(fields, "content")? {
            Some(v) => extract_content(py, title, &v)?,
            None => None,
        };
        let version = match optional_field(fields, "version")? {
            Some(v) => extract_i64(&v)?,
            None => 1,
        };
        let created_at =
            extract_datetime(py, title, &require_field(py, title, fields, "created_at")?)?;
        let updated_at =
            extract_datetime(py, title, &require_field(py, title, fields, "updated_at")?)?;
        let last_accessed_at = match optional_field(fields, "last_accessed_at")? {
            Some(v) => Some(extract_datetime(py, title, &v)?),
            None => None,
        };
        let access_count = match optional_field(fields, "access_count")? {
            Some(v) => extract_i64(&v)?,
            None => 0,
        };
        let inner = WorkspaceUnit {
            id,
            tenant_id,
            scope,
            scope_key,
            path,
            lifecycle,
            size_bytes,
            sha256,
            content_type,
            searchable_text,
            summary,
            metadata,
            source_refs,
            embedding,
            content,
            version,
            created_at,
            updated_at,
            last_accessed_at,
            access_count,
        };
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Self {
            inner,
            given: GivenFields::unrecorded(),
        })
    }
}

#[pymethods]
impl PyWorkspaceUnit {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let fields = merge_args_kwargs(py, "WorkspaceUnit", UNIT_FIELDS, args, kwargs)?;
        let mut built = Self::from_fields(py, &fields)?;
        built.given = GivenFields::from_py(fields.as_any())?;
        Ok(built)
    }

    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn scope(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_scope(py, self.inner.scope)
    }
    #[getter]
    fn scope_key(&self) -> String {
        self.inner.scope_key.clone()
    }
    #[getter]
    fn path(&self) -> String {
        self.inner.path.clone()
    }
    #[getter]
    fn lifecycle(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_lifecycle(py, self.inner.lifecycle)
    }
    #[getter]
    fn size_bytes(&self) -> i64 {
        self.inner.size_bytes
    }
    #[getter]
    fn sha256(&self) -> String {
        self.inner.sha256.clone()
    }
    #[getter]
    fn content_type(&self) -> String {
        self.inner.content_type.clone()
    }
    #[getter]
    fn searchable_text(&self) -> String {
        self.inner.searchable_text.clone()
    }
    #[getter]
    fn summary(&self) -> Option<String> {
        self.inner.summary.clone()
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }
    #[getter]
    fn source_refs(&self) -> Vec<String> {
        self.inner.source_refs.clone()
    }
    #[getter]
    fn embedding(&self) -> Option<Vec<f64>> {
        self.inner.embedding.clone()
    }
    #[getter]
    fn content(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.inner.content {
            None => Ok(py.None()),
            Some(b) => Ok(PyBytes::new(py, b).unbind().into_any()),
        }
    }
    #[getter]
    fn version(&self) -> i64 {
        self.inner.version
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[getter]
    fn updated_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.updated_at)
    }
    #[getter]
    fn last_accessed_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.inner.last_accessed_at {
            Some(dt) => datetime_to_py(py, dt),
            None => Ok(py.None()),
        }
    }
    #[getter]
    fn access_count(&self) -> i64 {
        self.inner.access_count
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_with(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            |py, mode| dump_unit(py, &slf.inner, matches!(mode, Some("json"))),
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        if let Ok(d) = obj.cast::<PyDict>() {
            return Ok(Py::new(cls.py(), Self::from_fields(cls.py(), &d)?)?);
        }
        let inner: WorkspaceUnit =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "WorkspaceUnit", &e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "WorkspaceUnit", &e.0))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: WorkspaceUnit =
            load_json(text).map_err(|e| ve(cls.py(), "WorkspaceUnit", &e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "WorkspaceUnit", &e.0))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }

    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut inner = self.inner.clone();
        if let Some(update) = update {
            apply_unit_update(py, &mut inner, update)?;
        }
        inner
            .validate()
            .map_err(|e| ve(py, "WorkspaceUnit", &e.0))?;
        wrap_unit(py, inner)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }

    /// Render a body as the base64 string JSON carries it as.
    ///
    /// A unit documents a binary body as supported, and decoding one as UTF-8
    /// to put it in a JSON string fails on exactly the bytes that are not
    /// text. So the body is encoded, behind the prefix the decode side is
    /// anchored on, and a manifest-only unit with no body stays empty. The
    /// unit's own JSON dump already writes it this way; this is the same
    /// rendering under the name the reference gives it.
    #[pyo3(name = "_serialize_content")]
    fn serialize_content(
        &self,
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        _info: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        if value.is_none() {
            return Ok(py.None());
        }
        let body: Vec<u8> = value.extract()?;
        Ok(encode_content_json(&body)
            .into_pyobject(py)?
            .into_any()
            .unbind())
    }
}

fn apply_unit_update(
    py: Python<'_>,
    inner: &mut WorkspaceUnit,
    update: &Bound<'_, PyDict>,
) -> PyResult<()> {
    let title = "WorkspaceUnit";
    for (k, v) in update.iter() {
        let name: String = k.extract()?;
        match name.as_str() {
            "id" => inner.id = v.extract()?,
            "tenant_id" => inner.tenant_id = v.extract()?,
            "scope" => inner.scope = extract_scope(py, title, &v)?,
            "scope_key" => inner.scope_key = v.extract()?,
            "path" => inner.path = v.extract()?,
            "lifecycle" => inner.lifecycle = extract_lifecycle(py, title, &v)?,
            "size_bytes" => inner.size_bytes = extract_i64(&v)?,
            "sha256" => inner.sha256 = v.extract()?,
            "content_type" => inner.content_type = v.extract()?,
            "searchable_text" => inner.searchable_text = v.extract()?,
            "summary" => {
                inner.summary = if v.is_none() {
                    None
                } else {
                    Some(v.extract()?)
                }
            }
            "metadata" => inner.metadata = extract_metadata(py, title, &v)?,
            "source_refs" => inner.source_refs = extract_str_list(&v)?,
            "embedding" => {
                inner.embedding = if v.is_none() {
                    None
                } else {
                    Some(extract_embedding(&v)?)
                }
            }
            "content" => inner.content = extract_content(py, title, &v)?,
            "version" => inner.version = extract_i64(&v)?,
            "created_at" => inner.created_at = extract_datetime(py, title, &v)?,
            "updated_at" => inner.updated_at = extract_datetime(py, title, &v)?,
            "last_accessed_at" => {
                inner.last_accessed_at = if v.is_none() {
                    None
                } else {
                    Some(extract_datetime(py, title, &v)?)
                }
            }
            "access_count" => inner.access_count = extract_i64(&v)?,
            other => {
                return Err(ve(
                    py,
                    title,
                    &format!("Extra inputs are not permitted [{other}]"),
                ));
            }
        }
    }
    Ok(())
}

fn dump_unit(py: Python<'_>, inner: &WorkspaceUnit, json_mode: bool) -> PyResult<Py<PyAny>> {
    let d = PyDict::new(py);
    d.set_item("id", inner.id.as_str())?;
    d.set_item("tenant_id", inner.tenant_id.as_str())?;
    if json_mode {
        d.set_item("scope", inner.scope.as_str())?;
    } else {
        d.set_item("scope", intern_scope(py, inner.scope)?)?;
    }
    d.set_item("scope_key", inner.scope_key.as_str())?;
    d.set_item("path", inner.path.as_str())?;
    if json_mode {
        d.set_item("lifecycle", inner.lifecycle.as_str())?;
    } else {
        d.set_item("lifecycle", intern_lifecycle(py, inner.lifecycle)?)?;
    }
    d.set_item("size_bytes", inner.size_bytes)?;
    d.set_item("sha256", inner.sha256.as_str())?;
    d.set_item("content_type", inner.content_type.as_str())?;
    d.set_item("searchable_text", inner.searchable_text.as_str())?;
    d.set_item("summary", inner.summary.clone())?;
    d.set_item("metadata", json_to_py(py, &dump_value(&inner.metadata)?)?)?;
    d.set_item("source_refs", inner.source_refs.clone())?;
    d.set_item("embedding", inner.embedding.clone())?;
    // The body is the one field a document cannot carry as it is: bytes travel
    // as text in JSON and as themselves everywhere else.
    match (&inner.content, json_mode) {
        (None, _) => d.set_item("content", py.None())?,
        (Some(body), true) => d.set_item("content", encode_content_json(body))?,
        (Some(body), false) => d.set_item("content", PyBytes::new(py, body))?,
    }
    d.set_item("version", inner.version)?;
    if json_mode {
        d.set_item("created_at", inner.created_at.to_rfc3339())?;
        d.set_item("updated_at", inner.updated_at.to_rfc3339())?;
        match inner.last_accessed_at {
            Some(moment) => d.set_item("last_accessed_at", moment.to_rfc3339())?,
            None => d.set_item("last_accessed_at", py.None())?,
        }
    } else {
        d.set_item("created_at", datetime_to_py(py, inner.created_at)?)?;
        d.set_item("updated_at", datetime_to_py(py, inner.updated_at)?)?;
        match inner.last_accessed_at {
            Some(moment) => d.set_item("last_accessed_at", datetime_to_py(py, moment)?)?,
            None => d.set_item("last_accessed_at", py.None())?,
        }
    }
    d.set_item("access_count", inner.access_count)?;
    Ok(d.unbind().into_any())
}

fn extract_unit(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<WorkspaceUnit> {
    if let Ok(own) = v.cast::<PyWorkspaceUnit>() {
        return Ok(own.get().inner.clone());
    }
    if let Ok(d) = v.cast::<PyDict>() {
        return Ok(PyWorkspaceUnit::from_fields(py, &d)?.inner);
    }
    let inner: WorkspaceUnit = load_value(py_to_value(v)?).map_err(|e| ve(py, title, &e))?;
    inner.validate().map_err(|e| ve(py, title, &e.0))?;
    Ok(inner)
}

#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceWriteOutcome",
    module = "protocore.contracts.workspace"
)]
#[derive(Clone)]
struct PyWorkspaceWriteOutcome {
    inner: WorkspaceWriteOutcome,
    given: GivenFields,
}

#[pymethods]
impl PyWorkspaceWriteOutcome {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let title = "WorkspaceWriteOutcome";
        let fields = merge_args_kwargs(py, title, OUTCOME_FIELDS, args, kwargs)?;
        let unit = extract_unit(py, title, &require_field(py, title, &fields, "unit")?)?;
        let decision =
            extract_decision(py, title, &require_field(py, title, &fields, "decision")?)?;
        let evicted_paths = match optional_field(&fields, "evicted_paths")? {
            Some(v) => extract_str_list(&v)?,
            None => vec![],
        };
        let inner = WorkspaceWriteOutcome {
            unit,
            decision,
            evicted_paths,
        };
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Self {
            inner,
            given: GivenFields::from_py(fields.as_any())?,
        })
    }

    #[getter]
    fn unit(&self, py: Python<'_>) -> PyResult<Py<PyWorkspaceUnit>> {
        wrap_unit(py, self.inner.unit.clone())
    }

    #[getter]
    fn decision(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_decision(py, self.inner.decision)
    }

    #[getter]
    fn evicted_paths(&self) -> Vec<String> {
        self.inner.evicted_paths.clone()
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_with(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            |py, mode| {
                let json_mode = matches!(mode, Some("json"));
                let d = PyDict::new(py);
                d.set_item("unit", dump_unit(py, &slf.inner.unit, json_mode)?)?;
                if json_mode {
                    d.set_item("decision", slf.inner.decision.as_str())?;
                } else {
                    d.set_item("decision", intern_decision(py, slf.inner.decision)?)?;
                }
                d.set_item("evicted_paths", slf.inner.evicted_paths.clone())?;
                Ok(d.unbind().into_any())
            },
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let title = "WorkspaceWriteOutcome";
        if let Ok(fields) = obj.cast::<PyDict>() {
            let unit = extract_unit(py, title, &require_field(py, title, fields, "unit")?)?;
            let decision =
                extract_decision(py, title, &require_field(py, title, fields, "decision")?)?;
            let evicted_paths = match optional_field(fields, "evicted_paths")? {
                Some(v) => extract_str_list(&v)?,
                None => vec![],
            };
            let inner = WorkspaceWriteOutcome {
                unit,
                decision,
                evicted_paths,
            };
            inner.validate().map_err(|e| ve(py, title, &e.0))?;
            return Ok(Py::new(
                py,
                Self {
                    inner,
                    given: GivenFields::from_py(&obj)?,
                },
            )?);
        }
        let inner: WorkspaceWriteOutcome =
            load_value(py_to_value(&obj)?).map_err(|e| ve(py, title, &e))?;
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Py::new(
            py,
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let inner: WorkspaceWriteOutcome =
            load_json(text).map_err(|e| ve(py, "WorkspaceWriteOutcome", &e))?;
        inner
            .validate()
            .map_err(|e| ve(py, "WorkspaceWriteOutcome", &e.0))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(py, Self { inner, given })?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceHit",
    module = "protocore.contracts.workspace"
)]
#[derive(Clone)]
struct PyWorkspaceHit {
    inner: WorkspaceHit,
    given: GivenFields,
}

#[pymethods]
impl PyWorkspaceHit {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let title = "WorkspaceHit";
        let fields = merge_args_kwargs(py, title, HIT_FIELDS, args, kwargs)?;
        let unit = extract_unit(py, title, &require_field(py, title, &fields, "unit")?)?;
        let score = extract_f64(&require_field(py, title, &fields, "score")?)?;
        let inner = WorkspaceHit { unit, score };
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Self {
            inner,
            given: GivenFields::from_py(fields.as_any())?,
        })
    }

    #[getter]
    fn unit(&self, py: Python<'_>) -> PyResult<Py<PyWorkspaceUnit>> {
        wrap_unit(py, self.inner.unit.clone())
    }

    #[getter]
    fn score(&self) -> f64 {
        self.inner.score
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_with(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            |py, mode| {
                let json_mode = matches!(mode, Some("json"));
                let d = PyDict::new(py);
                d.set_item("unit", dump_unit(py, &slf.inner.unit, json_mode)?)?;
                d.set_item("score", slf.inner.score)?;
                Ok(d.unbind().into_any())
            },
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let title = "WorkspaceHit";
        if let Ok(fields) = obj.cast::<PyDict>() {
            let unit = extract_unit(py, title, &require_field(py, title, fields, "unit")?)?;
            let score = extract_f64(&require_field(py, title, fields, "score")?)?;
            let inner = WorkspaceHit { unit, score };
            inner.validate().map_err(|e| ve(py, title, &e.0))?;
            return Ok(Py::new(
                py,
                Self {
                    inner,
                    given: GivenFields::from_py(&obj)?,
                },
            )?);
        }
        let inner: WorkspaceHit = load_value(py_to_value(&obj)?).map_err(|e| ve(py, title, &e))?;
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Py::new(
            py,
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let inner: WorkspaceHit = load_json(text).map_err(|e| ve(py, "WorkspaceHit", &e))?;
        inner.validate().map_err(|e| ve(py, "WorkspaceHit", &e.0))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(py, Self { inner, given })?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = register_submodule(parent, "workspace", "protocore._native.contracts.workspace")?;
    m.add_class::<PyWorkspaceScope>()?;
    m.add_class::<PyWorkspaceLifecycle>()?;
    m.add_class::<PyWorkspaceWriteDecision>()?;
    m.add_class::<PyWorkspaceScopeRef>()?;
    m.add_class::<PyWorkspaceUnit>()?;
    m.add_class::<PyWorkspaceWriteOutcome>()?;
    m.add_class::<PyWorkspaceHit>()?;
    m.add(
        "_WORKSPACE_CONTENT_B64_PREFIX",
        protocore::contracts::workspace::WORKSPACE_CONTENT_B64_PREFIX,
    )?;

    let scope_cls = m.getattr("WorkspaceScope")?;
    for inner in WorkspaceScope::ALL {
        scope_cls.setattr(inner.as_str(), Py::new(py, PyWorkspaceScope { inner })?)?;
    }
    let life_cls = m.getattr("WorkspaceLifecycle")?;
    for inner in WorkspaceLifecycle::ALL {
        life_cls.setattr(inner.as_str(), Py::new(py, PyWorkspaceLifecycle { inner })?)?;
    }
    let decision_cls = m.getattr("WorkspaceWriteDecision")?;
    for inner in WorkspaceWriteDecision::ALL {
        decision_cls.setattr(
            inner.as_str(),
            Py::new(py, PyWorkspaceWriteDecision { inner })?,
        )?;
    }

    m.add(
        "DEFAULT_WORKSPACE_LIFECYCLE",
        life_cls.getattr(DEFAULT_WORKSPACE_LIFECYCLE.as_str())?,
    )?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyWorkspaceHit, "WorkspaceHit");
crate::model_class_copy!(PyWorkspaceHit, "WorkspaceHit", WorkspaceHit);
crate::model_class_meta!(PyWorkspaceScopeRef, "WorkspaceScopeRef");
crate::model_class_copy!(PyWorkspaceScopeRef, "WorkspaceScopeRef", WorkspaceScopeRef);
crate::model_class_meta!(PyWorkspaceUnit, "WorkspaceUnit");
crate::model_class_meta!(PyWorkspaceWriteOutcome, "WorkspaceWriteOutcome");
crate::model_class_copy!(
    PyWorkspaceWriteOutcome,
    "WorkspaceWriteOutcome",
    WorkspaceWriteOutcome
);
