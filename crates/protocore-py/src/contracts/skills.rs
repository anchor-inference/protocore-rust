// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::skills::{
    SKILL_ENTRY_MIME_TYPE, SKILL_ENTRY_PATH, SkillBundle, SkillFileRef, SkillIndexEntry,
    SkillUpsertInput,
};
use protocore::contracts::types::SkillManifest;

use crate::compat::{
    GivenFields, frozen_error, kwargs_to_value, load_value, py_to_value, pydantic_validation_error,
};

fn ve(py: Python<'_>, title: &str, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, title, &msg.to_string())
}

fn skill_manifest_from_obj(obj: &Bound<'_, PyAny>) -> PyResult<SkillManifest> {
    if obj.hasattr("model_dump")? {
        if let Ok(dumped) = crate::compat::read_document(obj) {
            return load_value(py_to_value(&dumped)?).map_err(|e| ve(obj.py(), "SkillManifest", e));
        }
    }
    if let Ok(id) = obj.getattr("id") {
        if let Ok(id) = id.extract::<String>() {
            let opt_str = |name: &str| -> PyResult<Option<String>> {
                match obj.getattr(name) {
                    Ok(v) if v.is_none() => Ok(None),
                    Ok(v) => Ok(Some(v.extract()?)),
                    Err(_) => Ok(None),
                }
            };
            return Ok(SkillManifest {
                id,
                name: obj.getattr("name")?.extract()?,
                description: obj.getattr("description")?.extract()?,
                tenant_id: opt_str("tenant_id")?,
                bundle_ref: opt_str("bundle_ref")?,
            });
        }
    }
    load_value(py_to_value(obj)?).map_err(|e| ve(obj.py(), "SkillManifest", e))
}

fn wrap_types_manifest(py: Python<'_>, inner: &SkillManifest) -> PyResult<Py<PyAny>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("SkillManifest")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tenant_id", inner.tenant_id.clone())?;
    kwargs.set_item("bundle_ref", inner.bundle_ref.clone())?;
    Ok(cls
        .call(
            (
                inner.id.clone(),
                inner.name.clone(),
                inner.description.clone(),
            ),
            Some(&kwargs),
        )?
        .unbind())
}

#[pyclass(
    subclass,
    name = "SkillIndexEntry",
    module = "protocore.contracts.skills"
)]
#[derive(Clone)]
struct PySkillIndexEntry {
    inner: SkillIndexEntry,
    given: GivenFields,
}

#[pymethods]
impl PySkillIndexEntry {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: SkillIndexEntry =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "SkillIndexEntry", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "SkillIndexEntry"))
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn description(&self) -> String {
        self.inner.description.clone()
    }
    #[getter]
    fn enabled(&self) -> bool {
        self.inner.enabled
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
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
        let inner: SkillIndexEntry =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "SkillIndexEntry", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(subclass, name = "SkillBundle", module = "protocore.contracts.skills")]
#[derive(Clone)]
struct PySkillBundle {
    inner: SkillBundle,
    given: GivenFields,
}

#[pymethods]
impl PySkillBundle {
    /// Two of these are equal when their content is, the way the reference
    /// compares a record rather than an address.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        Ok(crate::compat::dump_value(&self.inner)?
            == crate::compat::dump_value(&own.borrow().inner)?)
    }

    /// Hash the same content the comparison reads, so an equal one lands
    /// where its equal does.
    fn __hash__(&self) -> PyResult<isize> {
        Ok(crate::compat::dump_json(&self.inner)?
            .as_bytes()
            .iter()
            .fold(0isize, |acc, b| {
                acc.wrapping_mul(31).wrapping_add(*b as isize)
            }))
    }

    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let Some(kw) = kwargs else {
            return Err(ve(py, "SkillBundle", "manifest and body are required"));
        };
        let manifest_obj = kw
            .get_item("manifest")?
            .ok_or_else(|| ve(py, "SkillBundle", "manifest is required"))?;
        let body: String = kw
            .get_item("body")?
            .ok_or_else(|| ve(py, "SkillBundle", "body is required"))?
            .extract()?;
        let manifest = skill_manifest_from_obj(&manifest_obj)?;
        Ok(Self {
            inner: SkillBundle { manifest, body },
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "SkillBundle"))
    }
    #[getter]
    fn manifest(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        wrap_types_manifest(py, &self.inner.manifest)
    }
    #[getter]
    fn body(&self) -> String {
        self.inner.body.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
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
        let value = py_to_value(&obj)?;
        let inner: SkillBundle = load_value(value).map_err(|e| ve(cls.py(), "SkillBundle", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
}

#[pyclass(
    subclass,
    name = "SkillUpsertInput",
    module = "protocore.contracts.skills"
)]
#[derive(Clone)]
struct PySkillUpsertInput {
    inner: SkillUpsertInput,
    given: GivenFields,
}

#[pymethods]
impl PySkillUpsertInput {
    /// Two of these are equal when their content is, the way the reference
    /// compares a record rather than an address.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        Ok(crate::compat::dump_value(&self.inner)?
            == crate::compat::dump_value(&own.borrow().inner)?)
    }

    /// Hash the same content the comparison reads, so an equal one lands
    /// where its equal does.
    fn __hash__(&self) -> PyResult<isize> {
        Ok(crate::compat::dump_json(&self.inner)?
            .as_bytes()
            .iter()
            .fold(0isize, |acc, b| {
                acc.wrapping_mul(31).wrapping_add(*b as isize)
            }))
    }

    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: SkillUpsertInput =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "SkillUpsertInput", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "SkillUpsertInput"))
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn description(&self) -> String {
        self.inner.description.clone()
    }
    #[getter]
    fn body_md(&self) -> String {
        self.inner.body_md.clone()
    }
    #[getter]
    fn enabled(&self) -> bool {
        self.inner.enabled
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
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
        let inner: SkillUpsertInput =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "SkillUpsertInput", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
}

#[pyclass(subclass, name = "SkillFileRef", module = "protocore.contracts.skills")]
#[derive(Clone)]
struct PySkillFileRef {
    inner: SkillFileRef,
    given: GivenFields,
}

#[pymethods]
impl PySkillFileRef {
    /// Two of these are equal when their content is, the way the reference
    /// compares a record rather than an address.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        Ok(crate::compat::dump_value(&self.inner)?
            == crate::compat::dump_value(&own.borrow().inner)?)
    }

    /// Hash the same content the comparison reads, so an equal one lands
    /// where its equal does.
    fn __hash__(&self) -> PyResult<isize> {
        Ok(crate::compat::dump_json(&self.inner)?
            .as_bytes()
            .iter()
            .fold(0isize, |acc, b| {
                acc.wrapping_mul(31).wrapping_add(*b as isize)
            }))
    }

    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: SkillFileRef =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "SkillFileRef", e))?;
        inner.validate().map_err(|e| ve(py, "SkillFileRef", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "SkillFileRef"))
    }
    #[getter]
    fn path(&self) -> String {
        self.inner.path.clone()
    }
    #[getter]
    fn size_bytes(&self) -> i64 {
        self.inner.size_bytes
    }
    #[getter]
    fn mime_type(&self) -> String {
        self.inner.mime_type.clone()
    }
    #[getter]
    fn content_hash(&self) -> String {
        self.inner.content_hash.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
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
        let inner: SkillFileRef =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "SkillFileRef", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "SkillFileRef", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
}

/// Read a skill bundle off whatever the caller passed.
pub(crate) fn skill_bundle_from_py(obj: &Bound<'_, PyAny>) -> PyResult<SkillBundle> {
    if let Ok(own) = obj.cast::<PySkillBundle>() {
        return Ok(own.borrow().inner.clone());
    }
    load_value(py_to_value(obj)?).map_err(|e| ve(obj.py(), "SkillBundle", e))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m =
        crate::compat::register_submodule(parent, "skills", "protocore._native.contracts.skills")?;
    m.add("SKILL_ENTRY_PATH", SKILL_ENTRY_PATH)?;
    m.add("SKILL_ENTRY_MIME_TYPE", SKILL_ENTRY_MIME_TYPE)?;
    m.add_class::<PySkillIndexEntry>()?;
    m.add_class::<PySkillBundle>()?;
    m.add_class::<PySkillUpsertInput>()?;
    m.add_class::<PySkillFileRef>()?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PySkillBundle, "SkillBundle");
crate::model_class_copy!(PySkillBundle, "SkillBundle", SkillBundle);
crate::model_class_validate_json!(PySkillBundle, "SkillBundle", SkillBundle);
crate::model_class_meta!(PySkillFileRef, "SkillFileRef");
crate::model_class_copy!(PySkillFileRef, "SkillFileRef", SkillFileRef);
crate::model_class_validate_json!(PySkillFileRef, "SkillFileRef", SkillFileRef);
crate::model_class_meta!(PySkillIndexEntry, "SkillIndexEntry");
crate::model_class_copy!(PySkillIndexEntry, "SkillIndexEntry", SkillIndexEntry);
crate::model_class_validate_json!(PySkillIndexEntry, "SkillIndexEntry", SkillIndexEntry);
crate::model_class_meta!(PySkillUpsertInput, "SkillUpsertInput");
crate::model_class_copy!(PySkillUpsertInput, "SkillUpsertInput", SkillUpsertInput);
crate::model_class_validate_json!(PySkillUpsertInput, "SkillUpsertInput", SkillUpsertInput);
