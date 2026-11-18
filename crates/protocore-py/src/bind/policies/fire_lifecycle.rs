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

/// `fire_lifecycle` of the reference (`correctness_bind.py:69-106`) for an
/// engine that is not the wheel's, or when the host replaced
/// `correctness_bind.lifecycle_registry`: the registry is what
/// `correctness_bind.lifecycle_registry(engine)` answers, looked up by its
/// module name at the call as the reference does, a coordinate nobody
/// registered for is the payload back with no event, and a registry's
/// dispatch is awaited as the reference awaits it.
fn other_engine(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _fire_lifecycle_other(engine, point, payload):
    from protocore.contracts.middleware import LifecycleContext, LifecycleOutcome, LifecycleVerdict
    from protocore.runtime import correctness_bind
    from protocore.runtime.events import EventType, TurnEvent

    registry = correctness_bind.lifecycle_registry(engine)
    if registry is None:
        return LifecycleOutcome(payload=dict(payload)), None
    if not registry.registrations(point):
        return LifecycleOutcome(payload=dict(payload)), None
    outcome = await registry.dispatch(
        LifecycleContext(
            point=point,
            run_id=engine.config.run_id,
            session_id=str(getattr(engine.config, 'session_id', '') or ''),
            tenant_id=str(getattr(engine.config, 'tenant_id', '') or ''),
            payload=dict(payload),
        )
    )
    event_payload = {'hook': point.value, 'decision': outcome.verdict.value}
    if outcome.verdict is not LifecycleVerdict.allow:
        event_payload['reason'] = outcome.reason
        event_payload['decided_by'] = outcome.decided_by
    if outcome.failures:
        event_payload['failures'] = [item.error for item in outcome.failures]
    evt = TurnEvent(type=EventType.HOOK_FIRED, run_id=engine.config.run_id, payload=event_payload)
    return outcome, evt
";
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, code, &file, c"protocore._rs._fire_lifecycle_other")?;
        Ok(module.getattr("_fire_lifecycle_other")?.unbind())
    })?;
    Ok(made.bind(py).clone())
}

#[pyfunction]
fn fire_lifecycle(
    engine: &Bound<'_, PyAny>,
    point: &Bound<'_, PyAny>,
    payload: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    // The reference takes any engine (`engine: Any`): another engine is read
    // the way the reference reads it, through its own attributes.
    let Ok(core) = engine.cast::<QueryEngineCore>() else {
        return Ok(other_engine(py)?.call1((engine, point, payload))?.unbind());
    };
    // The reference asks `lifecycle_registry` by its module name: a host's
    // replacement is called, through the reference's steps.
    if registry_replaced(py)? {
        return Ok(other_engine(py)?.call1((engine, point, payload))?.unbind());
    }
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

/// `lifecycle_registry(engine)` (`correctness_bind.py:55-66`): the run's
/// lifecycle registry, or `None` when the seam is not live - no registry
/// on the engine, or the run's `typed_hooks_enabled` off.
#[pyfunction]
fn lifecycle_registry(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let registry = match engine.getattr(pyo3::intern!(py, "lifecycle_hooks")) {
        Ok(found) => found,
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            return Ok(py.None());
        }
        Err(err) => return Err(err),
    };
    if registry.is_none()
        || !engine
            .getattr("config")?
            .getattr("rc")?
            .getattr("typed_hooks_enabled")?
            .is_truthy()?
    {
        return Ok(py.None());
    }
    Ok(registry.unbind())
}

/// Whether `correctness_bind.lifecycle_registry` is not the extension's.
pub(crate) fn registry_replaced(py: Python<'_>) -> PyResult<bool> {
    Ok(!py
        .import(MODULE)?
        .getattr("lifecycle_registry")?
        .is(&py
            .import("protocore._rs.runtime.correctness_bind")?
            .getattr("lifecycle_registry")?))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(fire_lifecycle, &ns)?)?;
    ns.add_function(wrap_pyfunction!(lifecycle_registry, &ns)?)?;
    Ok(())
}
