// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The coroutines of `protocore.runtime.query` that hand back a value: the
//! crate's function runs as a drive of the engine and its value becomes the
//! host's object when the host takes it (`engine_gens::Value`). Beside
//! them the two adapters a host awaits or iterates itself:
//! `_durable_dispatch_start`'s step and `_as_provider_deltas`.

use protocore::contracts::types::ToolCall;
use protocore::ports::PortError;
use protocore::runtime::query::{dispatch, recovery, skills};
use protocore::runtime::query_engine::TurnError;
use protocore::runtime::turn_policies::{await_port, effort_classifier};
use pyo3::prelude::*;
use pyo3::types::{PyByteArray, PyBytes, PyList, PyMemoryView, PyString};

use super::common::{MODULE, model, native};
use crate::bind::leaves::facade_attr;
use crate::bind::stream::driven::{Machine, Next, coroutine};
use crate::bind::terminal::engine_gens::{self, made};
use crate::compat::convert::model_to_host;
use crate::compat::detect;
use crate::rt::host_error::port_error_from_py;

const SKILL_BUNDLE: &str = "protocore.contracts.skills.SkillBundle";

/// `await _admit_fresh_result(engine, outcome)`: the outcome cut to the
/// per-result limit and fenced when untrusted - the object given when
/// neither changed it.
#[pyfunction]
fn _admit_fresh_result(
    engine: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    let read = crate::bind::dispatch::outcome_from_py(outcome)?;
    let given = outcome.clone().unbind();
    let call = outcome.getattr("tool_call")?.unbind();
    engine_gens::awaitable(
        engine,
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let changed = dispatch::admit_fresh_result_changed(&engine, &cx, &read).await?;
                Ok(Some(made(move |py| match changed {
                    Some(changed) => crate::bind::dispatch::outcome_to_py(py, &call, changed),
                    None => Ok(given),
                })))
            })
        }),
    )
}

/// `await _classify_reasoning_effort(engine)`: the `state_changed` naming
/// the effort the host's classifier chose for this turn, or `None`.
#[pyfunction]
fn _classify_reasoning_effort(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    engine_gens::awaitable(
        engine,
        native,
        Box::new(|engine, cx| {
            Box::pin(async move {
                let chosen = effort_classifier::classify_reasoning_effort(&cx, &engine).await?;
                Ok(chosen.map(|event| made(move |py| super::common::event(py, event))))
            })
        }),
    )
}

/// What `re.findall` makes of a `user_text` that is not a `str`.
fn not_text(text: &Bound<'_, PyAny>) -> PyResult<String> {
    if text.is_instance_of::<PyBytes>()
        || text.is_instance_of::<PyByteArray>()
        || text.is_instance_of::<PyMemoryView>()
    {
        return Ok("cannot use a string pattern on a bytes-like object".to_owned());
    }
    Ok(format!(
        "expected string or bytes-like object, got '{}'",
        text.get_type().name()?
    ))
}

/// `await _load_triggered_skill_bodies(engine, store, user_text)`: the
/// bundles of the skills `user_text` names in `<command-name>` tags, read
/// from `store`.
#[pyfunction]
fn _load_triggered_skill_bodies(
    engine: &Bound<'_, PyAny>,
    store: &Bound<'_, PyAny>,
    user_text: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine)?;
    // `if not user_text: return []`, then `findall(user_text)`.
    let text: Result<Option<String>, String> = if !user_text.is_truthy()? {
        Ok(None)
    } else if let Ok(text) = user_text.cast::<PyString>() {
        Ok(Some(text.to_str()?.to_owned()))
    } else {
        Err(not_text(user_text)?)
    };
    // The engine's own store is the port its turn reads; any other is the
    // host's object, read as a store.
    let own = engine.getattr("skills")?;
    let port = if store.is(&own) {
        None
    } else {
        Some(detect::skill_store(store))
    };
    engine_gens::awaitable(
        engine,
        native,
        Box::new(move |engine, mut cx| {
            Box::pin(async move {
                let bundles = match text {
                    Err(message) => {
                        return Err(PortError::exception(
                            [
                                "builtins.TypeError",
                                "builtins.Exception",
                                "builtins.BaseException",
                            ],
                            message,
                        )
                        .into());
                    }
                    Ok(None) => Vec::new(),
                    Ok(Some(text)) => {
                        let store = port.unwrap_or_else(|| cx.ports().skills.clone());
                        skills::triggered_skill_bodies(&engine, &mut cx, store, &text).await?
                    }
                };
                Ok(Some(made(move |py| {
                    let list = PyList::empty(py);
                    for bundle in &bundles {
                        list.append(model_to_host(py, SKILL_BUNDLE, bundle)?)?;
                    }
                    Ok(list.into_any().unbind())
                })))
            })
        }),
    )
}

/// `await _advance_provider_chain(engine, exc, *, kind)`: the name of the
/// model the run moved to, or `""`.
#[pyfunction]
#[pyo3(signature = (engine, exc, *, kind))]
fn _advance_provider_chain(
    engine: &Bound<'_, PyAny>,
    exc: &Bound<'_, PyAny>,
    kind: String,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine)?;
    let error = port_error_from_py(py, PyErr::from_value(exc.clone()));
    engine_gens::awaitable(
        engine,
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let advance = recovery::advance_provider_chain(&engine);
                let state = engine.turn_state();
                let name = await_port(&cx, advance(&cx, &*state, &error, &kind))
                    .await
                    .map_err(TurnError::from)?;
                Ok(Some(made(move |py| {
                    Ok(PyString::new(py, &name).into_any().unbind())
                })))
            })
        }),
    )
}

/// The callable `_durable_dispatch_start(engine, intent)` returns: awaited
/// with the call, it marks the intent dispatched, puts the call on record
/// as started and writes the snapshot.
#[pyclass(name = "_start", module = "protocore.runtime.query", frozen)]
struct DurableStart {
    engine: Py<PyAny>,
    intent: Py<PyAny>,
}

crate::gc::gc_class!(DurableStart {
    traverse: [engine, intent]
});

struct StartStep {
    engine: Py<PyAny>,
    intent: Py<PyAny>,
    call: Py<PyAny>,
}

impl Machine for StartStep {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        let engine = self.engine.bind(py);
        let intent = self.intent.bind(py);
        // `mark_dispatched(intent)`, on the host's own record.
        facade_attr(py, "protocore.runtime.intent", "mark_dispatched")?.call1((intent,))?;
        let native = native(engine)?;
        let record = crate::bind::dispatch::intent_record_of(intent)?;
        let call: ToolCall = model(self.call.bind(py))?;
        Ok(Next::Await(engine_gens::awaitable(
            engine,
            native,
            Box::new(move |engine, cx| {
                Box::pin(async move {
                    dispatch::durable_dispatch_start_with(&engine, &cx, &call, &record)
                        .await
                        .map(|()| None)
                })
            }),
        )?))
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        result.map(|_| Next::Return(py.None()))
    }
}

#[pymethods]
impl DurableStart {
    fn __call__(&self, py: Python<'_>, call: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Ok(coroutine(
            py,
            "_durable_dispatch_start.<locals>._start",
            StartStep {
                engine: self.engine.clone_ref(py),
                intent: self.intent.clone_ref(py),
                call: call.clone().unbind(),
            },
        )?
        .into_any())
    }
}

/// `_durable_dispatch_start(engine, intent)`: `None` for a tool whose
/// repeat is harmless, else the step the dispatcher awaits before the tool
/// runs.
#[pyfunction]
fn _durable_dispatch_start(
    engine: &Bound<'_, PyAny>,
    intent: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    if intent.getattr("repeat_is_safe")?.is_truthy()? {
        return Ok(py.None());
    }
    Ok(Py::new(
        py,
        DurableStart {
            engine: engine.clone().unbind(),
            intent: intent.clone().unbind(),
        },
    )?
    .into_any())
}

/// `async for delta in _as_provider_deltas(upstream)`: a stream of
/// `ProviderDelta` or of `LLMStreamEvent` as `ProviderDelta`s.
#[pyfunction]
fn _as_provider_deltas(upstream: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    use crate::bind::policies::plan_stream::{Flavour, adapted_deltas};
    Ok(adapted_deltas(upstream, Flavour::Query)?.into_any())
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    for function in [
        wrap_pyfunction!(_admit_fresh_result, ns)?,
        wrap_pyfunction!(_classify_reasoning_effort, ns)?,
        wrap_pyfunction!(_load_triggered_skill_bodies, ns)?,
        wrap_pyfunction!(_advance_provider_chain, ns)?,
        wrap_pyfunction!(_durable_dispatch_start, ns)?,
        wrap_pyfunction!(_as_provider_deltas, ns)?,
    ] {
        crate::bind::leaves::add_function(ns, MODULE, function)?;
    }
    Ok(())
}
