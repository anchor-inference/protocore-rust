// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::types::Event;
use protocore::runtime::events::envelope::{TurnEvent, utcnow_ms};
use protocore::runtime::events::types::EventType;

use crate::compat::{
    GivenFields, dump_value, facade_member, frozen_error, json_to_py, load_value, py_to_value,
    pydantic_validation_error, register_submodule,
};

fn ve(py: Python<'_>, message: &str) -> PyErr {
    pydantic_validation_error(py, "TurnEvent", message)
}

/// Read an event type off whatever the caller passed; the facade's members are
/// strings, so anything that reads as one is accepted.
fn extract_event_type(obj: &Bound<'_, PyAny>) -> PyResult<EventType> {
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    EventType::parse(&text).map_err(|e| ve(obj.py(), &e))
}

/// Resolve the facade's interned member for one event type.
pub(crate) fn intern_event_type(py: Python<'_>, kind: EventType) -> PyResult<Py<PyAny>> {
    facade_member(
        py,
        "protocore.runtime.events.types",
        "EventType",
        kind.attr_name(),
    )
}

/// Per-turn streaming envelope produced by one turn of the loop.
///
/// The payload shape is discriminated by `type`. A caller treats an envelope as
/// immutable once yielded — the loop owns its lifetime.
#[pyclass(
    frozen,
    subclass,
    name = "TurnEvent",
    module = "protocore.runtime.events.envelope"
)]
#[derive(Clone)]
pub(crate) struct PyTurnEvent {
    pub(crate) inner: TurnEvent,
    given: GivenFields,
}

#[pymethods]
impl PyTurnEvent {
    #[new]
    #[pyo3(signature = (r#type, run_id, payload=None, id=None, schema_version=None, server_ts_ms=None, **kwargs))]
    fn new(
        py: Python<'_>,
        r#type: Bound<'_, PyAny>,
        run_id: String,
        payload: Option<Bound<'_, PyAny>>,
        id: Option<String>,
        schema_version: Option<i64>,
        server_ts_ms: Option<i64>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("type", &r#type),
                ("run_id", &run_id),
                ("payload", &payload),
                ("id", &id),
                ("schema_version", &schema_version),
                ("server_ts_ms", &server_ts_ms),
            ],
            kwargs,
        )?;
        let schema_version = schema_version.unwrap_or(1);

        crate::compat::forbid_extra(
            py,
            "TurnEvent",
            kwargs,
            &[
                "type",
                "run_id",
                "payload",
                "id",
                "schema_version",
                "server_ts_ms",
            ],
        )?;
        let kind = extract_event_type(&r#type)?;
        let payload = match payload {
            None => serde_json::Map::new(),
            Some(value) => match py_to_value(&value)? {
                serde_json::Value::Object(map) => map,
                _ => return Err(ve(py, "payload must be a mapping")),
            },
        };
        Ok(Self {
            inner: TurnEvent {
                id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                kind,
                run_id,
                payload,
                schema_version,
                server_ts_ms: server_ts_ms.unwrap_or_else(utcnow_ms),
            },
            given,
        })
    }

    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }

    #[getter]
    #[pyo3(name = "type")]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_event_type(py, self.inner.kind)
    }

    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }

    #[getter]
    fn payload(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &serde_json::Value::Object(self.inner.payload.clone()))
    }

    #[getter]
    fn schema_version(&self) -> i64 {
        self.inner.schema_version
    }

    #[getter]
    fn server_ts_ms(&self) -> i64 {
        self.inner.server_ts_ms
    }

    /// Convert to the durable event record a host persists.
    ///
    /// The payload is preserved verbatim; the envelope's own `id` and `run_id`
    /// flow to the record's top-level fields.
    fn to_event(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let durable: Event = self.inner.to_event();
        let module = py.import("protocore.contracts.types")?;
        let cls = module.getattr("Event")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("id", durable.id)?;
        kwargs.set_item("run_id", durable.run_id)?;
        kwargs.set_item("name", durable.name)?;
        kwargs.set_item("payload", json_to_py(py, &dump_value(&durable.payload)?)?)?;
        Ok(cls.call((), Some(&kwargs))?.unbind())
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "TurnEvent"))
    }

    /// A copy of this envelope with some fields replaced.
    ///
    /// A caller rewriting a payload keeps everything else the envelope already
    /// carried, including the id and the moment it was stamped.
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
            for (key, value) in update.iter() {
                let name: String = key.extract()?;
                match name.as_str() {
                    "id" => inner.id = value.extract()?,
                    "type" => inner.kind = extract_event_type(&value)?,
                    "run_id" => inner.run_id = value.extract()?,
                    "payload" => {
                        inner.payload = match py_to_value(&value)? {
                            serde_json::Value::Object(map) => map,
                            _ => return Err(ve(py, "payload must be a mapping")),
                        }
                    }
                    "schema_version" => inner.schema_version = value.extract()?,
                    "server_ts_ms" => inner.server_ts_ms = value.extract()?,
                    _ => {}
                }
            }
        }
        Py::new(
            py,
            Self {
                inner,
                given: self.given.with(update)?,
            },
        )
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
        let inner: TurnEvent = load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), &e))?;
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
        let inner: TurnEvent = crate::compat::load_json(text).map_err(|e| ve(cls.py(), &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }
}

/// Hand a turn event back as the native class.
pub(crate) fn turn_event_to_py(py: Python<'_>, event: TurnEvent) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyTurnEvent {
            inner: event,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// Read a turn event off whatever the caller passed.
pub(crate) fn turn_event_from_py(obj: &Bound<'_, PyAny>) -> PyResult<TurnEvent> {
    if let Ok(own) = obj.cast::<PyTurnEvent>() {
        return Ok(own.get().inner.clone());
    }
    load_value(py_to_value(obj)?).map_err(|e| ve(obj.py(), &e))
}

/// Milliseconds since the epoch, the stamp a client sorts a stream by.
#[pyfunction]
#[pyo3(name = "_utcnow_ms")]
fn utcnow_ms_py() -> i64 {
    protocore::runtime::events::envelope::utcnow_ms()
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "envelope",
        "protocore._native.runtime.events.envelope",
    )?;
    m.add_class::<PyTurnEvent>()?;
    m.add_function(wrap_pyfunction!(utcnow_ms_py, &m)?)?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyTurnEvent, "TurnEvent");
