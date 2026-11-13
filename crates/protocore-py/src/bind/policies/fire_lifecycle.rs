// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `await protocore.runtime.correctness_bind.fire_lifecycle(engine, point,
//! payload)` (`correctness_bind.py:69`) on the wheel's engine: the crate's
//! dispatch of one lifecycle coordinate to the run's live registrations, the
//! outcome and the `hook_fired` event (or `None`). A host that replaces the
//! module's function and delegates to the original reaches this.

use futures::future::BoxFuture;
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use serde_json::{Map, Value};

use protocore::contracts::middleware::LifecycleOutcome;
use protocore::contracts::types::HookEvent;
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::query_engine::QueryEngine;

use crate::engine::core::QueryEngineCore;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};

const MODULE: &str = "protocore.runtime.correctness_bind";

struct Fired(LifecycleOutcome, Option<TurnEvent>);

impl IntoPy for Fired {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let outcome = crate::compat::convert::model_to_host(
            py,
            "protocore.contracts.middleware.LifecycleOutcome",
            &self.0,
        )?;
        let event = match self.1 {
            Some(event) => crate::bind::leaves::events::turn_event_to_py(py, event)?,
            None => py.None(),
        };
        Ok(PyTuple::new(py, [outcome, event])?.into_any().unbind())
    }
}

struct Fire {
    engine: QueryEngine,
    point: HookEvent,
    payload: Map<String, Value>,
}

impl TurnBody for Fire {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let Fire {
            engine,
            point,
            payload,
        } = *self;
        Box::pin(async move {
            let scope: std::sync::Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = engine.call_cx(scope, drive.id());
            match protocore::runtime::query::fire_lifecycle_native(&engine, &cx, point, payload)
                .await
            {
                Ok((outcome, event)) => {
                    Ok(Some(Box::new(Fired(outcome, event)) as Box<dyn IntoPy>))
                }
                Err(error) => Err(TurnFailure::Port(error.into())),
            }
        })
    }
}

#[pyfunction]
fn fire_lifecycle(
    engine: &Bound<'_, PyAny>,
    point: &Bound<'_, PyAny>,
    payload: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    // The reference takes any engine (`engine: Any`); the dispatch here is
    // the crate's, over the wheel's engine only.
    let Ok(core) = engine.cast::<QueryEngineCore>() else {
        crate::surface::unbuilt::note_unbuilt_hit();
        return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
            "{MODULE}.fire_lifecycle on an engine that is not the native QueryEngine ({}) is \
             not built yet: the native dispatch reads the native engine's registrations",
            engine.get_type()
        )));
    };
    let native = core.get().engine("fire_lifecycle")?.clone();
    let point: String = point
        .getattr("value")
        .unwrap_or_else(|_| point.clone())
        .extract()?;
    let point: HookEvent = serde_json::from_value(Value::String(point))
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    let payload = match crate::types::pydantic::py_to_value(payload)? {
        Value::Object(map) => map,
        _ => {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "the payload is not a mapping",
            ));
        }
    };
    Ok(crate::rt::host_awaitable::host_awaitable(
        py,
        Box::new(Fire {
            engine: native,
            point,
            payload,
        }),
    )?
    .into_any())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(fire_lifecycle, &ns)?)?;
    Ok(())
}
