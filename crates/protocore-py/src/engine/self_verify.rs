// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `QueryEngineConfig.pre_terminal_self_verify_trigger` as the crate calls
//! it.
//!
//! The reference calls `trigger(engine)` synchronously at the terminal
//! (`query.py:8073-8085`): an exception declines (it is logged and the run
//! finalises), and a falsy value declines. Here the trigger is a [`HostFn`]
//! called with the engine object itself, held by a weak reference so the
//! crate's config does not keep its engine alive (the engine holds the
//! config). What it returns: `None` or a falsy value is `None`, a non-empty
//! `str` is the corrective instruction, anything else truthy is a
//! `TypeError` (the reference would fail building the message from it). An
//! exception of the trigger is the `PortError` it raised.

use std::sync::Arc;

use pyo3::exceptions::PyReferenceError;
use pyo3::prelude::*;

use protocore::ports::drive::CallCx;

use crate::compat::convert::{Args, ToHost};
use crate::rt::callable::{Convert, HostFn};
use crate::rt::host_error::port_error_from_py;

/// The crate's trigger: `trigger(engine)` with a corrective instruction or
/// `None`.
pub(crate) use protocore::runtime::query::terminal::SelfVerifyTrigger as SelfVerifyCall;

/// The engine as the trigger's argument: dereferenced from its weak
/// reference at the call.
#[derive(Clone)]
struct WeakEngine(Arc<Py<PyAny>>);

impl ToHost for WeakEngine {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let engine = self.0.bind(py).call0()?;
        if engine.is_none() {
            return Err(PyReferenceError::new_err(
                "the engine of this pre-terminal self-verify trigger is gone",
            ));
        }
        Ok(engine.unbind())
    }
}

/// What the trigger returned as the crate's answer.
fn corrective() -> Convert<Option<String>> {
    corrective_of("pre_terminal_self_verify_trigger")
}

/// What a verify trigger named `trigger` returned, as the crate's answer.
fn corrective_of(trigger: &'static str) -> Convert<Option<String>> {
    Box::new(move |py, value| {
        if value.is_none() {
            return Ok(None);
        }
        if let Ok(text) = value.extract::<String>() {
            return Ok((!text.is_empty()).then_some(text));
        }
        match value.is_truthy() {
            Ok(false) => Ok(None),
            Ok(true) => Err(port_error_from_py(
                py,
                pyo3::exceptions::PyTypeError::new_err(format!(
                    "{trigger} returned {}, not a str",
                    value
                        .get_type()
                        .name()
                        .map(|n| n.to_string())
                        .unwrap_or_default()
                )),
            )),
            Err(err) => Err(port_error_from_py(py, err)),
        }
    })
}

/// `config.pre_terminal_self_verify_trigger` of the Python config `config`
/// for the engine behind `weak` (`weakref.ref(engine)`); `None` when the
/// config has none.
pub(crate) fn self_verify_call(
    config: &Bound<'_, PyAny>,
    weak: &Py<PyAny>,
) -> PyResult<Option<SelfVerifyCall>> {
    let trigger = config.getattr("pre_terminal_self_verify_trigger")?;
    if trigger.is_none() {
        return Ok(None);
    }
    let trigger = HostFn::new(&trigger);
    let engine = WeakEngine(Arc::new(weak.clone_ref(config.py())));
    Ok(Some(Arc::new(move |cx: &CallCx| {
        trigger.call(Some(cx), Args::new().pos(engine.clone()), corrective())
    })))
}

/// The un-submitted call the pre-dispatch trigger is handed, as the
/// facade's `ToolCall`.
#[derive(Clone)]
struct HostToolCall(protocore::contracts::types::ToolCall);

impl ToHost for HostToolCall {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::compat::convert::model_to_host(py, "protocore.contracts.types.ToolCall", &self.0)
    }
}

/// `config.pre_dispatch_terminal_verify_trigger` (`query.py:9536`):
/// `trigger(engine, tool_call)`, the engine behind `weak`, read as the
/// self-verify trigger is; `None` when the config has none.
pub(crate) fn pre_dispatch_call(
    config: &Bound<'_, PyAny>,
    weak: &Py<PyAny>,
) -> PyResult<Option<protocore::runtime::query::terminal::PreDispatchVerifyTrigger>> {
    let trigger = config.getattr("pre_dispatch_terminal_verify_trigger")?;
    if trigger.is_none() {
        return Ok(None);
    }
    let trigger = HostFn::new(&trigger);
    let engine = WeakEngine(Arc::new(weak.clone_ref(config.py())));
    Ok(Some(Arc::new(
        move |cx: &CallCx, call: &protocore::contracts::types::ToolCall| {
            trigger.call(
                Some(cx),
                Args::new()
                    .pos(engine.clone())
                    .pos(HostToolCall(call.clone())),
                corrective_of("pre_dispatch_terminal_verify_trigger"),
            )
        },
    )))
}

/// For the binding's tests: the trigger of the engine's config called as
/// the crate calls it, from a drive on a worker.
#[cfg(feature = "rt-testing")]
pub(crate) mod testing {
    use futures::future::BoxFuture;
    use protocore::ports::DriveScope;
    use protocore::runtime::query_engine::QueryEngine;

    use super::*;
    use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};

    struct Answer(Option<String>);

    impl IntoPy for Answer {
        fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
            use pyo3::IntoPyObjectExt;
            self.0.into_py_any(py)
        }
    }

    pub(crate) struct CallTrigger {
        pub(crate) engine: QueryEngine,
        pub(crate) call: SelfVerifyCall,
    }

    impl TurnBody for CallTrigger {
        fn events(&self) -> EventToPy {
            crate::bind::leaves::events::turn_event_to_py
        }

        fn is_turn(&self) -> bool {
            false
        }

        fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
            Box::pin(async move {
                let scope: Arc<dyn DriveScope> = drive.clone();
                let cx = self.engine.call_cx(scope, drive.id());
                match (self.call)(&cx) {
                    Ok(answer) => Ok(Some(Box::new(Answer(answer)) as Box<dyn IntoPy>)),
                    Err(err) => Err(TurnFailure::Port(err)),
                }
            })
        }
    }
}
