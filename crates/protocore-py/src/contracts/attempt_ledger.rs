// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyString, PyTuple, PyType};

use protocore::constants::MAX_DATA_NESTING_DEPTH;
use protocore::contracts::attempt_ledger::{
    AttemptLedger, AttemptRecord, DeliverableDeclaration, LedgerOutcome, VerificationRecord,
};

use serde_json::Value;

use crate::compat::{
    GivenFields, datetime_to_py, dump_value, json_to_py, load_json, load_value, py_to_value,
    pydantic_validation_error,
};

/// Report a rejected value the way the models it replaces report one.
fn ve(py: Python<'_>, title: &str, message: &str) -> PyErr {
    let restated = match message.strip_prefix("unknown field `") {
        Some(rest) => match rest.find('`') {
            Some(end) => format!("Extra inputs are not permitted [{}]", &rest[..end]),
            None => message.to_string(),
        },
        None => message.to_string(),
    };
    pydantic_validation_error(py, title, &restated)
}

/// Convert one Python argument into the JSON these models deserialize from.
///
/// The shared conversion has no reading for a ``datetime``, and every model
/// here carries a moment a caller may hand over as one, so a timestamp is
/// passed on in the ISO form the field persists. Containers recurse so a
/// moment nested inside one is treated the same way; everything else defers to
/// the shared conversion, which already knows about nested models and members
/// of a string enum.
fn model_input(py: Python<'_>, title: &str, obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    model_input_at(py, title, obj, "$", 0)
}

fn model_input_at(
    py: Python<'_>,
    title: &str,
    obj: &Bound<'_, PyAny>,
    path: &str,
    depth: usize,
) -> PyResult<Value> {
    // A container that holds itself has no bottom, so the walk is bounded
    // rather than trusted to end. Without this the recursion runs off the
    // stack and takes the interpreter with it.
    if depth >= MAX_DATA_NESTING_DEPTH {
        return Err(ve(
            py,
            title,
            &format!("nested deeper than {MAX_DATA_NESTING_DEPTH} levels — gave up at {path}"),
        ));
    }
    if !obj.is_instance_of::<PyString>() && obj.hasattr("isoformat")? {
        let moment: String = obj.call_method0("isoformat")?.extract()?;
        return Ok(Value::String(moment));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut map = serde_json::Map::new();
        for (key, value) in dict.iter() {
            let Ok(name) = key.extract::<String>() else {
                return Err(ve(
                    py,
                    title,
                    &format!("Input should be a valid string [key at {path}]"),
                ));
            };
            let value = model_input_at(py, title, &value, &format!("{path}.{name}"), depth + 1)?;
            map.insert(name, value);
        }
        return Ok(Value::Object(map));
    }
    if let Ok(list) = obj.cast::<PyList>() {
        let mut items = Vec::with_capacity(list.len());
        for (index, item) in list.iter().enumerate() {
            items.push(model_input_at(
                py,
                title,
                &item,
                &format!("{path}[{index}]"),
                depth + 1,
            )?);
        }
        return Ok(Value::Array(items));
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        let mut items = Vec::with_capacity(tuple.len());
        for (index, item) in tuple.iter().enumerate() {
            items.push(model_input_at(
                py,
                title,
                &item,
                &format!("{path}[{index}]"),
                depth + 1,
            )?);
        }
        return Ok(Value::Array(items));
    }
    py_to_value(obj)
}

fn model_input_kwargs(
    py: Python<'_>,
    title: &str,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Value> {
    match kwargs {
        Some(dict) => model_input(py, title, dict.as_any()),
        None => Ok(Value::Object(serde_json::Map::new())),
    }
}

macro_rules! ledger_model {
    (
        $pystruct:ident, $pyname:literal, $ty:ty,
        { $($field:ident : $spec:tt),* $(,)? }
    ) => {
        #[pyclass(subclass, name = $pyname, module = "protocore.contracts.attempt_ledger")]
        #[derive(Clone)]
        struct $pystruct {
            inner: $ty,
            given: GivenFields,
        }

        #[pymethods]
        impl $pystruct {
            #[new]
            #[pyo3(signature = (**kwargs))]
            fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
                let inner: $ty =
                    load_value(model_input_kwargs(py, $pyname, kwargs)?).map_err(|e| ve(py, $pyname, &e))?;
                inner.validate().map_err(|e| ve(py, $pyname, &e))?;
                Ok(Self {
                    inner,
                    given: GivenFields::from_kwargs(kwargs)?,
                })
            }

            $(
                #[getter]
                fn $field(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                    ledger_read!(py, self.inner.$field, $spec)
                }
            )*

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
                let py = cls.py();
                if let Ok(own) = obj.cast::<Self>() {
                    return Ok(own.borrow().clone().into_pyobject(py)?.unbind());
                }
                let inner: $ty =
                    load_value(model_input(py, $pyname, &obj)?).map_err(|e| ve(py, $pyname, &e))?;
                inner.validate().map_err(|e| ve(py, $pyname, &e))?;
                let given = GivenFields::from_py(&obj)?;
                Ok(Py::new(py, Self { inner, given })?)
            }

            #[classmethod]
            fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
                let py = cls.py();
                let inner: $ty = load_json(text).map_err(|e| ve(py, $pyname, &e))?;
                inner.validate().map_err(|e| ve(py, $pyname, &e))?;
                let given = GivenFields::from_value(
                    &serde_json::from_str(text).unwrap_or(Value::Null),
                );
                Ok(Py::new(py, Self { inner, given })?)
            }

            /// Copy the model, replacing named fields without revalidating.
            #[pyo3(signature = (*, update=None, deep=false))]
            fn model_copy(
                &self,
                py: Python<'_>,
                update: Option<&Bound<'_, PyDict>>,
                deep: bool,
            ) -> PyResult<Self> {
                let _ = deep;
                let mut payload = dump_value(&self.inner)?;
                if let Some(update) = update {
                    let map = payload
                        .as_object_mut()
                        .ok_or_else(|| ve(py, $pyname, "model is not an object"))?;
                    for (key, value) in update.iter() {
                        map.insert(key.extract::<String>()?, model_input(py, $pyname, &value)?);
                    }
                }
                let inner: $ty = load_value(payload).map_err(|e| ve(py, $pyname, &e))?;
                Ok(Self { inner, given: self.given.with(update)? })
            }

            /// Assign one declared field, as an ordinary mutable record does.
            fn __setattr__(
                &mut self,
                py: Python<'_>,
                name: &str,
                value: Bound<'_, PyAny>,
            ) -> PyResult<()> {
                let mut payload = dump_value(&self.inner)?;
                let map = payload
                    .as_object_mut()
                    .ok_or_else(|| ve(py, $pyname, "model is not an object"))?;
                if !map.contains_key(name) {
                    return Err(pyo3::exceptions::PyAttributeError::new_err(
                        name.to_string(),
                    ));
                }
                map.insert(name.to_string(), model_input(py, $pyname, &value)?);
                self.inner = load_value(payload).map_err(|e| ve(py, $pyname, &e))?;
                Ok(())
            }

            fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
                other
                    .cast::<Self>()
                    .map(|o| self.inner == o.borrow().inner)
                    .unwrap_or(false)
            }
        }

        $crate::model_class_meta!($pystruct, $pyname);
    };
}

macro_rules! ledger_read {
    ($py:expr, $value:expr, [json]) => {
        json_to_py($py, &dump_value(&$value)?)
    };
    ($py:expr, $value:expr, [dt]) => {
        datetime_to_py($py, $value)
    };
    ($py:expr, $value:expr, [optdt]) => {
        match $value {
            Some(moment) => datetime_to_py($py, moment),
            None => Ok($py.None()),
        }
    };
    ($py:expr, $value:expr, [liststr]) => {
        Ok(PyList::new($py, $value.iter().map(String::as_str))?
            .unbind()
            .into_any())
    };
}

ledger_model!(PyDeliverableDeclaration, "DeliverableDeclaration", DeliverableDeclaration, {
    path: [json],
    kind: [json],
    required: [json],
    min_size_bytes: [json],
    sha256_expected: [json],
    declared_by_agent: [json],
    declared_at: [dt],
    summary: [json],
});

ledger_model!(PyVerificationRecord, "VerificationRecord", VerificationRecord, {
    when: [dt],
    deliverable_path: [json],
    exists: [json],
    size_bytes: [json],
    content_hash: [json],
    valid_by_schema: [json],
    schema_kind: [json],
    verifier_id: [json],
    error: [json],
});

ledger_model!(PyAttemptRecord, "AttemptRecord", AttemptRecord, {
    agent_id: [json],
    parent_call_id: [json],
    started_at: [dt],
    ended_at: [optdt],
    iteration_count: [json],
    self_reported_status: [json],
    runtime_status: [json],
    deliverables_touched: [liststr],
    failure_class: [json],
});

fn declaration_of(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<DeliverableDeclaration> {
    if let Ok(own) = obj.cast::<PyDeliverableDeclaration>() {
        return Ok(own.borrow().inner.clone());
    }
    load_value(model_input(py, "DeliverableDeclaration", obj)?)
        .map_err(|e| ve(py, "DeliverableDeclaration", &e))
}

fn declaration_list(
    py: Python<'_>,
    declarations: Vec<&DeliverableDeclaration>,
) -> PyResult<Py<PyAny>> {
    let items: Vec<Py<PyDeliverableDeclaration>> = declarations
        .into_iter()
        .map(|declaration| {
            Py::new(
                py,
                PyDeliverableDeclaration {
                    inner: declaration.clone(),
                    given: GivenFields::unrecorded(),
                },
            )
        })
        .collect::<PyResult<_>>()?;
    Ok(PyList::new(py, items)?.unbind().into_any())
}

/// Read a declaration off whatever the caller passed.
///
/// The native class itself, or anything that validates into one — a host that
/// keeps its own record still reaches every reader here.
pub(crate) fn read_declaration(
    py: Python<'_>,
    obj: &Bound<'_, PyAny>,
) -> PyResult<DeliverableDeclaration> {
    declaration_of(py, obj)
}

/// Hand a verification back as the class this module publishes.
pub(crate) fn wrap_verification(py: Python<'_>, inner: VerificationRecord) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyVerificationRecord {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// Hand a list of declarations back as the class this module publishes.
///
/// A caller that reads a declaration out of a parsed contract gets the very
/// class it would have constructed, not a mapping that merely dumps the same
/// way.
pub(crate) fn wrap_declarations(
    py: Python<'_>,
    declarations: Vec<DeliverableDeclaration>,
) -> PyResult<Py<PyList>> {
    let items: Vec<Py<PyDeliverableDeclaration>> = declarations
        .into_iter()
        .map(|inner| {
            Py::new(
                py,
                PyDeliverableDeclaration {
                    inner,
                    given: GivenFields::unrecorded(),
                },
            )
        })
        .collect::<PyResult<_>>()?;
    Ok(PyList::new(py, items)?.unbind())
}

/// Per-run ledger of declarations, attempts, and verifications.
#[pyclass(
    subclass,
    name = "AttemptLedger",
    module = "protocore.contracts.attempt_ledger"
)]
#[derive(Clone)]
struct PyAttemptLedger {
    inner: AttemptLedger,
    given: GivenFields,
}

#[pymethods]
impl PyAttemptLedger {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: AttemptLedger = load_value(model_input_kwargs(py, "AttemptLedger", kwargs)?)
            .map_err(|e| ve(py, "AttemptLedger", &e))?;
        inner.validate().map_err(|e| ve(py, "AttemptLedger", &e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }

    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }

    /// The declarations recorded so far, keyed by path.
    ///
    /// This reads the ledger rather than lending it out: the mapping is the
    /// field's declared type holding the field's current content, and a write
    /// into it does not reach the ledger. Add a declaration through `declare`.
    #[getter]
    fn declared_deliverables(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let dict = PyDict::new(py);
        for (path, declaration) in &self.inner.declared_deliverables {
            dict.set_item(
                path,
                Py::new(
                    py,
                    PyDeliverableDeclaration {
                        inner: declaration.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )?,
            )?;
        }
        Ok(dict.unbind().into_any())
    }

    /// The attempts recorded so far, in the order they were recorded.
    ///
    /// Read rather than lent out, for the reason given on
    /// `declared_deliverables`; add one through `record_attempt`.
    #[getter]
    fn attempts(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAttemptRecord>> = self
            .inner
            .attempts
            .iter()
            .map(|record| {
                Py::new(
                    py,
                    PyAttemptRecord {
                        inner: record.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }

    /// The verifications recorded so far, in the order they were recorded.
    ///
    /// Read rather than lent out, for the reason given on
    /// `declared_deliverables`; add one through `record_verification`.
    #[getter]
    fn verifications(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyVerificationRecord>> = self
            .inner
            .verifications
            .iter()
            .map(|record| {
                Py::new(
                    py,
                    PyVerificationRecord {
                        inner: record.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }

    /// Record a declared deliverable.
    #[pyo3(signature = (declaration, *, order=None, group=None))]
    fn declare(
        &mut self,
        py: Python<'_>,
        declaration: Bound<'_, PyAny>,
        order: Option<i64>,
        group: Option<&str>,
    ) -> PyResult<()> {
        let declaration = declaration_of(py, &declaration)?;
        self.inner.declare(declaration, order, group);
        Ok(())
    }

    fn record_attempt(&mut self, py: Python<'_>, record: Bound<'_, PyAny>) -> PyResult<()> {
        let record: AttemptRecord = match record.cast::<PyAttemptRecord>() {
            Ok(own) => own.borrow().inner.clone(),
            Err(_) => load_value(model_input(py, "AttemptRecord", &record)?)
                .map_err(|e| ve(py, "AttemptRecord", &e))?,
        };
        self.inner.record_attempt(record);
        Ok(())
    }

    fn record_verification(&mut self, py: Python<'_>, record: Bound<'_, PyAny>) -> PyResult<()> {
        let record: VerificationRecord = match record.cast::<PyVerificationRecord>() {
            Ok(own) => own.borrow().inner.clone(),
            Err(_) => load_value(model_input(py, "VerificationRecord", &record)?)
                .map_err(|e| ve(py, "VerificationRecord", &e))?,
        };
        self.inner.record_verification(record);
        Ok(())
    }

    fn latest_verification_for(&self, py: Python<'_>, path: &str) -> PyResult<Py<PyAny>> {
        match self.inner.latest_verification_for(path) {
            Some(record) => Ok(Py::new(
                py,
                PyVerificationRecord {
                    inner: record.clone(),
                    given: GivenFields::unrecorded(),
                },
            )?
            .into_any()),
            None => Ok(py.None()),
        }
    }

    fn required_declarations(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        declaration_list(py, self.inner.required_declarations())
    }

    /// True iff every required declared deliverable verifies as existing.
    fn required_verified_exists(&self) -> bool {
        self.inner.required_verified_exists()
    }

    /// True iff every required deliverable with a schema check also passed it.
    fn required_verified_valid(&self) -> bool {
        self.inner.required_verified_valid()
    }

    /// Number of required declarations not yet verified as existing.
    fn unresolved_required_count(&self) -> usize {
        self.inner.unresolved_required_count()
    }

    /// All declarations made by a given agent, in insertion order.
    fn declarations_by_agent(&self, py: Python<'_>, agent_id: &str) -> PyResult<Py<PyAny>> {
        declaration_list(py, self.inner.declarations_by_agent(agent_id))
    }

    fn any_self_reported_success(&self) -> bool {
        self.inner.any_self_reported_success()
    }

    fn any_partial_deliverable_exists(&self) -> bool {
        self.inner.any_partial_deliverable_exists()
    }

    /// Decide the run's outcome from declarations and verifications.
    fn compute_outcome(&self) -> String {
        match self.inner.compute_outcome() {
            LedgerOutcome::Completed => "completed".into(),
            LedgerOutcome::Partial => "partial".into(),
            LedgerOutcome::Failed => "failed".into(),
            LedgerOutcome::Unknown => "unknown".into(),
        }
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
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.borrow().clone().into_pyobject(py)?.unbind());
        }
        let inner: AttemptLedger = load_value(model_input(py, "AttemptLedger", &obj)?)
            .map_err(|e| ve(py, "AttemptLedger", &e))?;
        inner.validate().map_err(|e| ve(py, "AttemptLedger", &e))?;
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
        let inner: AttemptLedger = load_json(text).map_err(|e| ve(py, "AttemptLedger", &e))?;
        inner.validate().map_err(|e| ve(py, "AttemptLedger", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(py, Self { inner, given })?)
    }

    /// Copy the ledger, replacing named fields without revalidating.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Self> {
        let _ = deep;
        let mut payload = dump_value(&self.inner)?;
        if let Some(update) = update {
            let map = payload
                .as_object_mut()
                .ok_or_else(|| ve(py, "AttemptLedger", "model is not an object"))?;
            for (key, value) in update.iter() {
                map.insert(
                    key.extract::<String>()?,
                    model_input(py, "AttemptLedger", &value)?,
                );
            }
        }
        let inner: AttemptLedger = load_value(payload).map_err(|e| ve(py, "AttemptLedger", &e))?;
        Ok(Self {
            inner,
            given: self.given.with(update)?,
        })
    }

    /// Assign one declared field, as an ordinary mutable record does.
    fn __setattr__(&mut self, py: Python<'_>, name: &str, value: Bound<'_, PyAny>) -> PyResult<()> {
        let mut payload = dump_value(&self.inner)?;
        let map = payload
            .as_object_mut()
            .ok_or_else(|| ve(py, "AttemptLedger", "model is not an object"))?;
        if !map.contains_key(name) {
            return Err(pyo3::exceptions::PyAttributeError::new_err(
                name.to_string(),
            ));
        }
        map.insert(name.to_string(), model_input(py, "AttemptLedger", &value)?);
        self.inner = load_value(payload).map_err(|e| ve(py, "AttemptLedger", &e))?;
        Ok(())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false)
    }
}

/// The moment an entry is stamped with when nobody states one.
#[pyfunction]
#[pyo3(name = "_utc_now")]
fn utc_now_py(py: Python<'_>) -> PyResult<Py<PyAny>> {
    datetime_to_py(py, protocore::contracts::types::utc_now())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "attempt_ledger",
        "protocore._native.contracts.attempt_ledger",
    )?;
    m.add_class::<PyDeliverableDeclaration>()?;
    m.add_class::<PyVerificationRecord>()?;
    m.add_class::<PyAttemptRecord>()?;
    m.add_class::<PyAttemptLedger>()?;
    m.add_function(wrap_pyfunction!(utc_now_py, &m)?)?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyAttemptLedger, "AttemptLedger");
