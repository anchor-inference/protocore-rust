// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};
use serde_json::Value;

use protocore::contracts::tools::{
    SUBAGENT_DISPATCH_GROUP_METADATA_KEY, SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    SUBAGENT_TREE_PERMIT_METADATA_KEY, ToolContext,
};
use protocore::contracts::verification::{EvidenceProducerBinding, RunTreeOrigin};

use crate::compat::{
    GivenFields, dump_value, frozen_error, json_to_py, load_json, load_value, py_to_value,
    pydantic_validation_error, register_submodule,
};

fn ve(py: Python<'_>, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, "ToolContext", &msg.to_string())
}

fn opt_origin(py: Python<'_>, obj: Option<Bound<'_, PyAny>>) -> PyResult<Option<RunTreeOrigin>> {
    let Some(obj) = obj else {
        return Ok(None);
    };
    if obj.is_none() {
        return Ok(None);
    }
    if obj.hasattr("model_dump")? {
        if let Ok(dumped) = crate::compat::read_document(&obj) {
            return Ok(Some(
                load_value(py_to_value(&dumped)?).map_err(|e| ve(py, e))?,
            ));
        }
    }
    Ok(Some(load_value(py_to_value(&obj)?).map_err(|e| ve(py, e))?))
}

fn opt_binding(
    py: Python<'_>,
    obj: Option<Bound<'_, PyAny>>,
) -> PyResult<Option<EvidenceProducerBinding>> {
    let Some(obj) = obj else {
        return Ok(None);
    };
    if obj.is_none() {
        return Ok(None);
    }
    if obj.hasattr("model_dump")? {
        if let Ok(dumped) = crate::compat::read_document(&obj) {
            let inner: EvidenceProducerBinding =
                load_value(py_to_value(&dumped)?).map_err(|e| ve(py, e))?;
            inner.validate().map_err(|e| ve(py, e))?;
            return Ok(Some(inner));
        }
    }
    let inner: EvidenceProducerBinding = load_value(py_to_value(&obj)?).map_err(|e| ve(py, e))?;
    inner.validate().map_err(|e| ve(py, e))?;
    Ok(Some(inner))
}

/// Hand a nested verification model back as that model, not as a mapping.
///
/// A caller that reaches through one of these fields — the dispatcher stamping
/// a producer onto an observation, a host handing it to a ledger — reads its
/// attributes, and a mapping has none.
fn wrap_verification_model(py: Python<'_>, class_name: &str, value: &Value) -> PyResult<Py<PyAny>> {
    let cls = py
        .import("protocore.contracts.verification")?
        .getattr(class_name)?;
    let fields = json_to_py(py, value)?;
    let fields = fields.bind(py).cast::<PyDict>()?;
    Ok(cls.call((), Some(fields))?.unbind())
}

/// Rebuild the containers of a value, keeping every leaf as it is.
///
/// The reference implementation's dump hands back fresh dictionaries and lists
/// while leaving whatever they hold untouched, which is what lets a bag carry a
/// live object and still be dumped.
/// Per-invocation context the loop injects. A tool treats it as read-only.
///
/// `metadata` is the one field that carries whatever a host put in it — the
/// per-run helper bag, a cancel event, a constants snapshot — so it is kept as
/// the live mapping rather than as data. A caller that reaches into the bag
/// holds the same object the dispatcher writes to, which is the whole point of
/// the bag.
#[pyclass(
    frozen,
    subclass,
    name = "ToolContext",
    module = "protocore.contracts.tools"
)]
struct PyToolContext {
    inner: ToolContext,
    given: GivenFields,
    metadata: Py<PyDict>,
}

impl Clone for PyToolContext {
    fn clone(&self) -> Self {
        Python::attach(|py| Self {
            inner: self.inner.clone(),
            metadata: self.metadata.clone_ref(py),
            given: self.given.clone(),
        })
    }
}

#[pymethods]
impl PyToolContext {
    /// Two of these are equal when their content is, the way the reference
    /// compares a record rather than an address.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        Ok(crate::compat::dump_value(&self.inner)? == crate::compat::dump_value(&own.get().inner)?)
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
    #[pyo3(signature = (tenant_id, run_id, session_id, account_id=None, workspace_id=None, evidence_origin=None, evidence_producer_binding=None, evidence_admission_deferred=None, metadata=None, **_kwargs))]
    fn new(
        py: Python<'_>,
        tenant_id: String,
        run_id: String,
        session_id: String,
        account_id: Option<String>,
        workspace_id: Option<String>,
        evidence_origin: Option<Bound<'_, PyAny>>,
        evidence_producer_binding: Option<Bound<'_, PyAny>>,
        evidence_admission_deferred: Option<bool>,
        metadata: Option<Bound<'_, PyAny>>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("tenant_id", &tenant_id),
                ("run_id", &run_id),
                ("session_id", &session_id),
                ("account_id", &account_id),
                ("workspace_id", &workspace_id),
                ("evidence_origin", &evidence_origin),
                ("evidence_producer_binding", &evidence_producer_binding),
                ("evidence_admission_deferred", &evidence_admission_deferred),
                ("metadata", &metadata),
            ],
            None,
        )?;
        let evidence_admission_deferred = evidence_admission_deferred.unwrap_or(false);

        let bag = PyDict::new(py);
        if let Some(m) = metadata {
            if !m.is_none() {
                bag.update(m.cast::<PyDict>()?.as_mapping())?;
            }
        }
        Ok(Self {
            inner: ToolContext {
                tenant_id,
                account_id: account_id.unwrap_or_default(),
                run_id,
                session_id,
                workspace_id,
                evidence_origin: opt_origin(py, evidence_origin)?,
                evidence_producer_binding: opt_binding(py, evidence_producer_binding)?,
                evidence_admission_deferred,
                metadata: Default::default(),
            },
            metadata: bag.unbind(),
            given,
        })
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "ToolContext"))
    }

    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn account_id(&self) -> String {
        self.inner.account_id.clone()
    }
    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }
    #[getter]
    fn session_id(&self) -> String {
        self.inner.session_id.clone()
    }
    #[getter]
    fn workspace_id(&self) -> Option<String> {
        self.inner.workspace_id.clone()
    }
    #[getter]
    fn evidence_origin(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.inner.evidence_origin {
            Some(origin) => wrap_verification_model(py, "RunTreeOrigin", &dump_value(origin)?),
            None => Ok(py.None()),
        }
    }
    #[getter]
    fn evidence_producer_binding(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.inner.evidence_producer_binding {
            Some(binding) => {
                wrap_verification_model(py, "EvidenceProducerBinding", &dump_value(binding)?)
            }
            None => Ok(py.None()),
        }
    }
    #[getter]
    fn evidence_admission_deferred(&self) -> bool {
        self.inner.evidence_admission_deferred
    }
    #[getter]
    #[pyo3(name = "metadata")]
    fn metadata_py(&self, py: Python<'_>) -> Py<PyAny> {
        self.metadata.clone_ref(py).into_any()
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let subject = slf.subject(py);
        let dumped = crate::compat::model_dump_with(
            py,
            &subject,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            |py, mode| {
                let dumped = json_to_py(py, &dump_value(&slf.inner)?)?;
                let dumped = dumped.bind(py).cast::<PyDict>()?.clone();
                if mode == Some("json") {
                    dumped.set_item("metadata", slf.metadata_as_json(py)?)?;
                } else {
                    dumped.set_item(
                        "metadata",
                        crate::compat::copied_containers(py, slf.metadata.bind(py).as_any())?,
                    )?;
                }
                Ok(dumped.into_any().unbind())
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
        let subject = slf.subject(py);
        let dumped = crate::compat::model_dump_json_with(
            &subject,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            || {
                let mut value = dump_value(&slf.inner)?;
                if let Value::Object(map) = &mut value {
                    map.insert(
                        "metadata".to_string(),
                        py_to_value(slf.metadata.bind(py).as_any())?,
                    );
                }
                Ok(value)
            },
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    /// Read a context back out of the text it was written as.
    ///
    /// The helper bag comes back as a live mapping, so a reader that reaches
    /// into it holds a mapping it can write to, as it would on one the
    /// dispatcher built.
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let mut inner: ToolContext =
            load_json(text).map_err(|e| pydantic_validation_error(py, "ToolContext", &e))?;
        let bag = json_to_py(py, &dump_value(&inner.metadata)?)?;
        let bag = bag.bind(py).cast::<PyDict>()?.clone().unbind();
        inner.metadata = Default::default();
        let given = GivenFields::from_value(&serde_json::from_str(text).unwrap_or(Value::Null));
        Py::new(
            py,
            Self {
                inner,
                metadata: bag,
                given,
            },
        )
    }

    /// A copy of this context with some fields replaced.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut inner = self.inner.clone();
        let mut metadata = self.metadata.clone_ref(py);
        if let Some(update) = update {
            for (key, value) in update.iter() {
                let name: String = key.extract()?;
                match name.as_str() {
                    "tenant_id" => inner.tenant_id = value.extract()?,
                    "account_id" => inner.account_id = value.extract()?,
                    "run_id" => inner.run_id = value.extract()?,
                    "session_id" => inner.session_id = value.extract()?,
                    "workspace_id" => {
                        inner.workspace_id = if value.is_none() {
                            None
                        } else {
                            Some(value.extract()?)
                        }
                    }
                    "evidence_origin" => inner.evidence_origin = opt_origin(py, Some(value))?,
                    "evidence_producer_binding" => {
                        inner.evidence_producer_binding = opt_binding(py, Some(value))?
                    }
                    "evidence_admission_deferred" => {
                        inner.evidence_admission_deferred = value.is_truthy()?
                    }
                    "metadata" => {
                        let bag = PyDict::new(py);
                        if !value.is_none() {
                            bag.update(value.cast::<PyDict>()?.as_mapping())?;
                        }
                        metadata = bag.unbind();
                    }
                    _ => {}
                }
            }
        }
        Py::new(
            py,
            Self {
                inner,
                metadata,
                given: self.given.with(update)?,
            },
        )
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.get().clone().into_pyobject(py)?.unbind());
        }
        if let Ok(fields) = obj.cast::<PyDict>() {
            let bag = PyDict::new(py);
            if let Some(raw) = fields.get_item("metadata")? {
                if !raw.is_none() {
                    bag.update(raw.cast::<PyDict>()?.as_mapping())?;
                }
            }
            // The bag is taken as it is, so it never has to survive being
            // read as data; only the scalars are validated.
            let scalars = PyDict::new(py);
            for (key, value) in fields.iter() {
                if key.extract::<String>().ok().as_deref() == Some("metadata") {
                    continue;
                }
                scalars.set_item(key, value)?;
            }
            let inner: ToolContext =
                load_value(py_to_value(scalars.as_any())?).map_err(|e| ve(py, e))?;
            let given = GivenFields::from_py(&obj)?;
            return Py::new(
                py,
                Self {
                    inner,
                    metadata: bag.unbind(),
                    given,
                },
            );
        }
        let inner: ToolContext = load_value(py_to_value(&obj)?).map_err(|e| ve(py, e))?;
        let metadata = json_to_py(py, &dump_value(&inner.metadata)?)?;
        let metadata = metadata.bind(py).cast::<PyDict>()?.clone().unbind();
        let mut inner = inner;
        inner.metadata = Default::default();
        Py::new(
            py,
            Self {
                inner,
                metadata,
                given: GivenFields::from_py(&obj)?,
            },
        )
    }
}

impl PyToolContext {
    /// The context as it is written out, for a dump to be measured against.
    ///
    /// The bag lives as the mapping a host writes into rather than beside the
    /// rest of the fields, so a dump measured against the rest alone would
    /// read an empty bag and call a full one a field at its default.
    fn subject(&self, py: Python<'_>) -> ToolContext {
        let mut subject = self.inner.clone();
        if let Ok(bag) = crate::compat::lenient_map(self.metadata.bind(py)) {
            subject.metadata = bag.into_iter().collect();
        }
        subject
    }

    /// The bag as JSON, for a dump that has to be serialisable.
    fn metadata_as_json(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let value = py_to_value(self.metadata.bind(py).as_any())?;
        json_to_py(py, &value)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "tools", "protocore._native.contracts.tools")?;
    m.add(
        "SUBAGENT_DISPATCH_ORDER_METADATA_KEY",
        SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    )?;
    m.add(
        "SUBAGENT_DISPATCH_GROUP_METADATA_KEY",
        SUBAGENT_DISPATCH_GROUP_METADATA_KEY,
    )?;
    m.add(
        "SUBAGENT_TREE_PERMIT_METADATA_KEY",
        SUBAGENT_TREE_PERMIT_METADATA_KEY,
    )?;
    m.add_class::<PyToolContext>()?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyToolContext, "ToolContext");
