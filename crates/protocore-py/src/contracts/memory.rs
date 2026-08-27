// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyTuple, PyType};
use serde_json::Value;

use protocore::contracts::memory::{
    blocked_memory_placeholder as native_blocked, MemoryHit, MemoryRecord, MemoryScope,
    MemoryWriteDecision, MemoryWriteResult, ScopeRef, DEFAULT_RECALL_SCOPES, MEMORY_BLOCKED_PLACEHOLDER,
    MEMORY_KINDS,
};

use crate::compat::{
    GivenFields, datetime_to_py, dump_value, extract_datetime, extract_f64, extract_i64,
    intern_enum_hash, intern_enum_iter, json_from_py, json_to_py, load_json, load_value,
    merge_args_kwargs, optional_field, py_to_value, pydantic_validation_error,
    register_submodule, require_field,
};

fn ve(py: Python<'_>, title: &str, msg: &str) -> PyErr {
    pydantic_validation_error(py, title, msg)
}

const MEMORY_SCOPE_ATTRS: &[&str] = &["global_", "user", "project", "session", "agent", "custom"];
const WRITE_DECISION_ATTRS: &[&str] = &["created", "merged", "skipped"];

const SCOPE_REF_FIELDS: &[&str] = &["scope", "scope_key"];
const MEMORY_RECORD_FIELDS: &[&str] = &[
    "id",
    "tenant_id",
    "scope",
    "scope_key",
    "kind",
    "text",
    "metadata",
    "source_refs",
    "salience",
    "embedding",
    "version",
    "created_at",
    "updated_at",
    "last_accessed_at",
    "access_count",
];
const WRITE_RESULT_FIELDS: &[&str] = &["record", "decision", "similarity"];
const HIT_FIELDS: &[&str] = &["record", "score"];

fn intern_attr(py: Python<'_>, module: &str, cls_name: &str, attr: &str) -> PyResult<Py<PyAny>> {
    let cls = py.import(module)?.getattr(cls_name)?;
    Ok(cls.getattr(attr)?.unbind())
}

fn intern_scope(py: Python<'_>, scope: MemoryScope) -> PyResult<Py<PyAny>> {
    intern_attr(
        py,
        "protocore.contracts.memory",
        "MemoryScope",
        scope.attr_name(),
    )
    .or_else(|_| {
        intern_attr(
            py,
            "protocore._native.contracts.memory",
            "MemoryScope",
            scope.attr_name(),
        )
    })
}

fn intern_decision(py: Python<'_>, decision: MemoryWriteDecision) -> PyResult<Py<PyAny>> {
    intern_attr(
        py,
        "protocore.contracts.memory",
        "MemoryWriteDecision",
        decision.as_str(),
    )
    .or_else(|_| {
        intern_attr(
            py,
            "protocore._native.contracts.memory",
            "MemoryWriteDecision",
            decision.as_str(),
        )
    })
}

fn extract_scope(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<MemoryScope> {
    if let Ok(own) = v.cast::<PyMemoryScope>() {
        return Ok(own.get().inner);
    }
    let s: String = v
        .extract()
        .map_err(|_| ve(py, title, "Input should be a valid MemoryScope"))?;
    MemoryScope::from_wire(&s).ok_or_else(|| ve(py, title, &format!("{s:?} is not a valid MemoryScope")))
}

fn extract_decision(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<MemoryWriteDecision> {
    if let Ok(own) = v.cast::<PyMemoryWriteDecision>() {
        return Ok(own.get().inner);
    }
    let s: String = v
        .extract()
        .map_err(|_| ve(py, title, "Input should be a valid MemoryWriteDecision"))?;
    MemoryWriteDecision::from_wire(&s)
        .ok_or_else(|| ve(py, title, &format!("{s:?} is not a valid MemoryWriteDecision")))
}

fn extract_str_list(v: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    v.extract()
}

fn extract_metadata(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<IndexMap<String, Value>> {
    load_value(json_from_py(v)?).map_err(|e| ve(py, title, &e))
}

fn extract_embedding(v: &Bound<'_, PyAny>) -> PyResult<Vec<f64>> {
    let mut out = Vec::new();
    for item in v.try_iter()? {
        out.push(extract_f64(&item?)?);
    }
    Ok(out)
}

fn wrap_record(py: Python<'_>, inner: MemoryRecord) -> PyResult<Py<PyMemoryRecord>> {
    Py::new(py, PyMemoryRecord { inner, given: GivenFields::unrecorded() })
}

#[pyclass(frozen, name = "MemoryScope", module = "protocore.contracts.memory")]
#[derive(Clone, Copy)]
struct PyMemoryScope {
    inner: MemoryScope,
}

#[pymethods]
impl PyMemoryScope {
    #[new]
    fn new(cls: &Bound<'_, PyType>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return Ok(cls
                .getattr(own.get().inner.attr_name())?
                .cast::<Self>()?
                .clone()
                .unbind());
        }
        let s: String = value.extract().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err(format!("{value} is not a valid MemoryScope"))
        })?;
        let attr = MemoryScope::from_wire(&s)
            .map(|m| m.attr_name())
            .ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err(format!("{s:?} is not a valid MemoryScope"))
            })?;
        Ok(cls.getattr(attr)?.cast::<Self>()?.clone().unbind())
    }

    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }

    fn __repr__(&self) -> String {
        format!(
            "<MemoryScope.{}: '{}'>",
            self.inner.attr_name(),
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

    #[getter]
    fn name(&self) -> &'static str {
        self.inner.attr_name()
    }

    #[classmethod]
    fn __iter__<'py>(cls: &Bound<'py, PyType>) -> PyResult<Bound<'py, PyAny>> {
        intern_enum_iter(cls, MEMORY_SCOPE_ATTRS)
    }

    #[classmethod]
    fn __len__(_cls: &Bound<'_, PyType>) -> usize {
        MemoryScope::ALL.len()
    }
}

#[pyclass(frozen, name = "MemoryWriteDecision", module = "protocore.contracts.memory")]
#[derive(Clone, Copy)]
struct PyMemoryWriteDecision {
    inner: MemoryWriteDecision,
}

#[pymethods]
impl PyMemoryWriteDecision {
    #[new]
    fn new(cls: &Bound<'_, PyType>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return Ok(cls
                .getattr(own.get().inner.as_str())?
                .cast::<Self>()?
                .clone()
                .unbind());
        }
        let s: String = value.extract().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "{value} is not a valid MemoryWriteDecision"
            ))
        })?;
        let attr = MemoryWriteDecision::from_wire(&s)
            .map(|m| m.as_str())
            .ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err(format!(
                    "{s:?} is not a valid MemoryWriteDecision"
                ))
            })?;
        Ok(cls.getattr(attr)?.cast::<Self>()?.clone().unbind())
    }

    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }

    fn __repr__(&self) -> String {
        format!("<MemoryWriteDecision.{}: '{}'>", self.inner.as_str(), self.inner.as_str())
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

#[pyclass(frozen, name = "ScopeRef", module = "protocore.contracts.memory")]
#[derive(Clone)]
struct PyScopeRef {
    inner: ScopeRef,
    given: GivenFields,
}

#[pymethods]
impl PyScopeRef {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let fields = merge_args_kwargs(py, "ScopeRef", SCOPE_REF_FIELDS, args, kwargs)?;
        let scope = extract_scope(py, "ScopeRef", &require_field(py, "ScopeRef", &fields, "scope")?)?;
        let scope_key = match optional_field(&fields, "scope_key")? {
            Some(v) => v.extract()?,
            None => String::new(),
        };
        Ok(Self {
            inner: ScopeRef { scope, scope_key },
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
        &self,
        py: Python<'_>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        crate::compat::model_dump_with(py, &self.inner, &self.given, args, kwargs, |py, mode| {
            dump_scope_ref(py, &self.inner, matches!(mode, Some("json")))
        })
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        &self,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        crate::compat::model_dump_json(&self.inner, &self.given, args, kwargs)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ScopeRef =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "ScopeRef", &e))?;
        Ok(Py::new(cls.py(), Self { inner, given: GivenFields::from_py(&obj)? })?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

fn dump_scope_ref(py: Python<'_>, inner: &ScopeRef, json_mode: bool) -> PyResult<Py<PyAny>> {
    let d = PyDict::new(py);
    if json_mode {
        d.set_item("scope", inner.scope.as_str())?;
    } else {
        d.set_item("scope", intern_scope(py, inner.scope)?)?;
    }
    d.set_item("scope_key", inner.scope_key.as_str())?;
    Ok(d.unbind().into_any())
}

#[pyclass(frozen, name = "MemoryRecord", module = "protocore.contracts.memory")]
#[derive(Clone)]
struct PyMemoryRecord {
    inner: MemoryRecord,
    given: GivenFields,
}

impl PyMemoryRecord {
    fn from_fields(py: Python<'_>, fields: &Bound<'_, PyDict>) -> PyResult<Self> {
        let title = "MemoryRecord";
        let id: String = require_field(py, title, fields, "id")?.extract()?;
        let tenant_id: String = require_field(py, title, fields, "tenant_id")?.extract()?;
        let scope = extract_scope(py, title, &require_field(py, title, fields, "scope")?)?;
        let scope_key = match optional_field(fields, "scope_key")? {
            Some(v) => v.extract()?,
            None => String::new(),
        };
        let kind = match optional_field(fields, "kind")? {
            Some(v) => v.extract()?,
            None => "fact".into(),
        };
        let text: String = require_field(py, title, fields, "text")?.extract()?;
        let metadata = match optional_field(fields, "metadata")? {
            Some(v) => extract_metadata(py, title, &v)?,
            None => IndexMap::new(),
        };
        let source_refs = match optional_field(fields, "source_refs")? {
            Some(v) => extract_str_list(&v)?,
            None => vec![],
        };
        let salience = match optional_field(fields, "salience")? {
            Some(v) => extract_f64(&v)?,
            None => 0.0,
        };
        let embedding = match optional_field(fields, "embedding")? {
            Some(v) => Some(extract_embedding(&v)?),
            None => None,
        };
        let version = match optional_field(fields, "version")? {
            Some(v) => extract_i64(&v)?,
            None => 1,
        };
        let created_at = extract_datetime(py, title, &require_field(py, title, fields, "created_at")?)?;
        let updated_at = extract_datetime(py, title, &require_field(py, title, fields, "updated_at")?)?;
        let last_accessed_at = match optional_field(fields, "last_accessed_at")? {
            Some(v) => Some(extract_datetime(py, title, &v)?),
            None => None,
        };
        let access_count = match optional_field(fields, "access_count")? {
            Some(v) => extract_i64(&v)?,
            None => 0,
        };
        let inner = MemoryRecord {
            id,
            tenant_id,
            scope,
            scope_key,
            kind,
            text,
            metadata,
            source_refs,
            salience,
            embedding,
            version,
            created_at,
            updated_at,
            last_accessed_at,
            access_count,
        };
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Self { inner, given: GivenFields::unrecorded() })
    }
}

#[pymethods]
impl PyMemoryRecord {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let fields = merge_args_kwargs(py, "MemoryRecord", MEMORY_RECORD_FIELDS, args, kwargs)?;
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
    fn kind(&self) -> String {
        self.inner.kind.clone()
    }
    #[getter]
    fn text(&self) -> String {
        self.inner.text.clone()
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
    fn salience(&self) -> f64 {
        self.inner.salience
    }
    #[getter]
    fn embedding(&self) -> Option<Vec<f64>> {
        self.inner.embedding.clone()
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
        &self,
        py: Python<'_>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        crate::compat::model_dump_with(py, &self.inner, &self.given, args, kwargs, |py, mode| {
            dump_record(py, &self.inner, matches!(mode, Some("json")))
        })
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        &self,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        crate::compat::model_dump_json(&self.inner, &self.given, args, kwargs)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        if let Ok(d) = obj.cast::<PyDict>() {
            let mut built = Self::from_fields(cls.py(), &d)?;
            built.given = GivenFields::from_py(d.as_any())?;
            return Ok(Py::new(cls.py(), built)?);
        }
        let inner: MemoryRecord =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "MemoryRecord", &e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "MemoryRecord", &e.0))?;
        Ok(Py::new(cls.py(), Self { inner, given: GivenFields::from_py(&obj)? })?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: MemoryRecord =
            load_json(text).map_err(|e| ve(cls.py(), "MemoryRecord", &e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "MemoryRecord", &e.0))?;
        let given = GivenFields::from_value(
            &serde_json::from_str(text).unwrap_or(serde_json::Value::Null),
        );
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
            apply_record_update(py, &mut inner, update)?;
        }
        inner
            .validate()
            .map_err(|e| ve(py, "MemoryRecord", &e.0))?;
        Py::new(py, Self { inner, given: self.given.with(update)? })
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

fn apply_record_update(
    py: Python<'_>,
    inner: &mut MemoryRecord,
    update: &Bound<'_, PyDict>,
) -> PyResult<()> {
    let title = "MemoryRecord";
    for (k, v) in update.iter() {
        let name: String = k.extract()?;
        match name.as_str() {
            "id" => inner.id = v.extract()?,
            "tenant_id" => inner.tenant_id = v.extract()?,
            "scope" => inner.scope = extract_scope(py, title, &v)?,
            "scope_key" => inner.scope_key = v.extract()?,
            "kind" => inner.kind = v.extract()?,
            "text" => inner.text = v.extract()?,
            "metadata" => inner.metadata = extract_metadata(py, title, &v)?,
            "source_refs" => inner.source_refs = extract_str_list(&v)?,
            "salience" => inner.salience = extract_f64(&v)?,
            "embedding" => {
                inner.embedding = if v.is_none() {
                    None
                } else {
                    Some(extract_embedding(&v)?)
                }
            }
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

fn dump_record(py: Python<'_>, inner: &MemoryRecord, json_mode: bool) -> PyResult<Py<PyAny>> {
    let d = PyDict::new(py);
    d.set_item("id", inner.id.as_str())?;
    d.set_item("tenant_id", inner.tenant_id.as_str())?;
    if json_mode {
        d.set_item("scope", inner.scope.as_str())?;
        d.set_item("created_at", inner.created_at.to_rfc3339())?;
        d.set_item("updated_at", inner.updated_at.to_rfc3339())?;
        match inner.last_accessed_at {
            Some(dt) => d.set_item("last_accessed_at", dt.to_rfc3339())?,
            None => d.set_item("last_accessed_at", py.None())?,
        }
    } else {
        d.set_item("scope", intern_scope(py, inner.scope)?)?;
        d.set_item("created_at", datetime_to_py(py, inner.created_at)?)?;
        d.set_item("updated_at", datetime_to_py(py, inner.updated_at)?)?;
        match inner.last_accessed_at {
            Some(dt) => d.set_item("last_accessed_at", datetime_to_py(py, dt)?)?,
            None => d.set_item("last_accessed_at", py.None())?,
        }
    }
    d.set_item("scope_key", inner.scope_key.as_str())?;
    d.set_item("kind", inner.kind.as_str())?;
    d.set_item("text", inner.text.as_str())?;
    d.set_item("metadata", json_to_py(py, &dump_value(&inner.metadata)?)?)?;
    d.set_item("source_refs", inner.source_refs.clone())?;
    d.set_item("salience", inner.salience)?;
    d.set_item("embedding", inner.embedding.clone())?;
    d.set_item("version", inner.version)?;
    d.set_item("access_count", inner.access_count)?;
    Ok(d.unbind().into_any())
}

fn extract_record(py: Python<'_>, title: &str, v: &Bound<'_, PyAny>) -> PyResult<MemoryRecord> {
    if let Ok(own) = v.cast::<PyMemoryRecord>() {
        return Ok(own.get().inner.clone());
    }
    if let Ok(d) = v.cast::<PyDict>() {
        return Ok(PyMemoryRecord::from_fields(py, &d)?.inner);
    }
    let inner: MemoryRecord = load_value(py_to_value(v)?).map_err(|e| ve(py, title, &e))?;
    inner.validate().map_err(|e| ve(py, title, &e.0))?;
    Ok(inner)
}

#[pyclass(frozen, name = "MemoryWriteResult", module = "protocore.contracts.memory")]
#[derive(Clone)]
struct PyMemoryWriteResult {
    inner: MemoryWriteResult,
    given: GivenFields,
}

#[pymethods]
impl PyMemoryWriteResult {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let title = "MemoryWriteResult";
        let fields = merge_args_kwargs(py, title, WRITE_RESULT_FIELDS, args, kwargs)?;
        let record = extract_record(py, title, &require_field(py, title, &fields, "record")?)?;
        let decision =
            extract_decision(py, title, &require_field(py, title, &fields, "decision")?)?;
        let similarity = match optional_field(&fields, "similarity")? {
            Some(v) => extract_f64(&v)?,
            None => 0.0,
        };
        let inner = MemoryWriteResult {
            record,
            decision,
            similarity,
        };
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Self { inner, given: GivenFields::from_py(fields.as_any())? })
    }

    #[getter]
    fn record(&self, py: Python<'_>) -> PyResult<Py<PyMemoryRecord>> {
        wrap_record(py, self.inner.record.clone())
    }

    #[getter]
    fn decision(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_decision(py, self.inner.decision)
    }

    #[getter]
    fn similarity(&self) -> f64 {
        self.inner.similarity
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        crate::compat::model_dump_with(py, &self.inner, &self.given, args, kwargs, |py, mode| {
            let json_mode = matches!(mode, Some("json"));
            let d = PyDict::new(py);
            d.set_item("record", dump_record(py, &self.inner.record, json_mode)?)?;
            if json_mode {
                d.set_item("decision", self.inner.decision.as_str())?;
            } else {
                d.set_item("decision", intern_decision(py, self.inner.decision)?)?;
            }
            d.set_item("similarity", self.inner.similarity)?;
            Ok(d.unbind().into_any())
        })
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        &self,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        crate::compat::model_dump_json(&self.inner, &self.given, args, kwargs)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: MemoryWriteResult =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "MemoryWriteResult", &e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "MemoryWriteResult", &e.0))?;
        Ok(Py::new(cls.py(), Self { inner, given: GivenFields::from_py(&obj)? })?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(frozen, name = "MemoryHit", module = "protocore.contracts.memory")]
#[derive(Clone)]
struct PyMemoryHit {
    inner: MemoryHit,
    given: GivenFields,
}

#[pymethods]
impl PyMemoryHit {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let title = "MemoryHit";
        let fields = merge_args_kwargs(py, title, HIT_FIELDS, args, kwargs)?;
        let record = extract_record(py, title, &require_field(py, title, &fields, "record")?)?;
        let score = extract_f64(&require_field(py, title, &fields, "score")?)?;
        let inner = MemoryHit { record, score };
        inner.validate().map_err(|e| ve(py, title, &e.0))?;
        Ok(Self { inner, given: GivenFields::from_py(fields.as_any())? })
    }

    #[getter]
    fn record(&self, py: Python<'_>) -> PyResult<Py<PyMemoryRecord>> {
        wrap_record(py, self.inner.record.clone())
    }

    #[getter]
    fn score(&self) -> f64 {
        self.inner.score
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        crate::compat::model_dump_with(py, &self.inner, &self.given, args, kwargs, |py, mode| {
            let json_mode = matches!(mode, Some("json"));
            let d = PyDict::new(py);
            d.set_item("record", dump_record(py, &self.inner.record, json_mode)?)?;
            d.set_item("score", self.inner.score)?;
            Ok(d.unbind().into_any())
        })
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        &self,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        crate::compat::model_dump_json(&self.inner, &self.given, args, kwargs)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: MemoryHit =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "MemoryHit", &e))?;
        inner.validate().map_err(|e| ve(cls.py(), "MemoryHit", &e.0))?;
        Ok(Py::new(cls.py(), Self { inner, given: GivenFields::from_py(&obj)? })?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyfunction]
#[pyo3(signature = (text, *, reason=None))]
fn blocked_memory_placeholder(text: &str, reason: Option<&str>) -> String {
    native_blocked(text, reason)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = register_submodule(parent, "memory", "protocore._native.contracts.memory")?;
    m.add_class::<PyMemoryScope>()?;
    m.add_class::<PyMemoryWriteDecision>()?;
    m.add_class::<PyScopeRef>()?;
    m.add_class::<PyMemoryRecord>()?;
    m.add_class::<PyMemoryWriteResult>()?;
    m.add_class::<PyMemoryHit>()?;
    m.add_function(wrap_pyfunction!(blocked_memory_placeholder, &m)?)?;

    let scope_cls = m.getattr("MemoryScope")?;
    for inner in MemoryScope::ALL {
        scope_cls.setattr(inner.attr_name(), Py::new(py, PyMemoryScope { inner })?)?;
    }
    let decision_cls = m.getattr("MemoryWriteDecision")?;
    for inner in MemoryWriteDecision::ALL {
        decision_cls.setattr(inner.as_str(), Py::new(py, PyMemoryWriteDecision { inner })?)?;
    }

    let mut recall = Vec::new();
    for scope in DEFAULT_RECALL_SCOPES {
        recall.push(scope_cls.getattr(scope.attr_name())?);
    }
    m.add("DEFAULT_RECALL_SCOPES", PyTuple::new(py, recall)?)?;
    m.add(
        "MEMORY_KINDS",
        PyTuple::new(py, MEMORY_KINDS.iter().copied())?,
    )?;
    m.add("MEMORY_BLOCKED_PLACEHOLDER", MEMORY_BLOCKED_PLACEHOLDER)?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyMemoryHit, "MemoryHit");
crate::model_class_copy!(PyMemoryHit, "MemoryHit", MemoryHit);
crate::model_class_validate_json!(PyMemoryHit, "MemoryHit", MemoryHit);
crate::model_class_meta!(PyMemoryRecord, "MemoryRecord");
crate::model_class_meta!(PyMemoryWriteResult, "MemoryWriteResult");
crate::model_class_copy!(PyMemoryWriteResult, "MemoryWriteResult", MemoryWriteResult);
crate::model_class_validate_json!(PyMemoryWriteResult, "MemoryWriteResult", MemoryWriteResult);
crate::model_class_meta!(PyScopeRef, "ScopeRef");
crate::model_class_copy!(PyScopeRef, "ScopeRef", ScopeRef);
crate::model_class_validate_json!(PyScopeRef, "ScopeRef", ScopeRef);
