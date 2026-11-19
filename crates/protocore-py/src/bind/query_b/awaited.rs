// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `async def`s of the query module: coroutines over the crate's async
//! functions (the request manifest, the live-control store, the skill
//! store, the outcome store, the hooks, the turn context, the background
//! pool) and async generators of the events the crate's functions emit (a
//! call over the cap, a salvaged write, the interrupted intents, the
//! projected turn).

use std::sync::Arc;

use protocore::contracts::skills::SkillIndexEntry;
use protocore::contracts::types::{HookEvent, Message};
use protocore::ports::drive::Delivery;
use protocore::runtime::query as core;
use protocore::runtime::query::background::maybe_place_background_wakes;
use protocore::runtime::query::dispatch::{
    RoundSink, record_outcome_finished, record_outcome_started, refuse_call_over_cap,
};
use protocore::runtime::query::resume::{persist_live_control, reload_live_control};
use protocore::runtime::query::skills::{
    merge_pinned_skills, populate_discovered_rules, resolve_skill_bundle,
};
use protocore::runtime::query::stream::manifest_request;
use protocore::runtime::query::terminal::salvage_truncated_write_to_disk;
use protocore::runtime::query_engine::TurnError;
use protocore::runtime::turn_policies::DriveSink;
use protocore::runtime::turn_policies::turn_context::with_turn_context;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};
use serde_json::{Map, Value as Json};

use super::common::{module, native, tool_call as call_of};
use super::driven::{Value, awaitable, events, publish_generator};
use crate::bind::context_manager::common::{message_of, message_to_py};
use crate::bind::dispatch::{intent_record_of, outcome_from_py};
use crate::compat::convert::{FromHost, ToHost, facade_class};
use crate::compat::detect;

/// A skill store argument must be the engine's own: the crate reaches the
/// store through the engine's ports.
fn engines_store(engine: &Bound<'_, PyAny>, store: &Bound<'_, PyAny>, name: &str) -> PyResult<()> {
    if store.is(&engine.getattr("skills")?) {
        return Ok(());
    }
    Err(PyTypeError::new_err(format!(
        "{name} reads the engine's own skill store; a different store is not driven natively"
    )))
}

/// `await _manifest_request(engine, request, *, call_purpose)`.
#[pyfunction]
#[pyo3(name = "_manifest_request", signature = (engine, request, *, call_purpose))]
fn manifest_request_py(
    engine: &Bound<'_, PyAny>,
    request: &Bound<'_, PyAny>,
    call_purpose: String,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_manifest_request")?;
    let request = protocore::contracts::llm::LLMRequest::from_host(request)?;
    awaitable(
        engine.py(),
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let manifest = manifest_request(&engine, &cx, &request, &call_purpose).await?;
                Ok(Value::new(move |py| match manifest {
                    Some(manifest) => manifest.to_host(py),
                    None => Ok(py.None()),
                }))
            })
        }),
    )
}

/// `await _maybe_place_background_wakes(engine)`: the facade's
/// `_BackgroundWakeOutcome`.
#[pyfunction]
#[pyo3(name = "_maybe_place_background_wakes")]
fn maybe_place_background_wakes_py(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_maybe_place_background_wakes")?;
    awaitable(
        engine.py(),
        native,
        Box::new(|engine, mut cx| {
            Box::pin(async move {
                let outcome = maybe_place_background_wakes(&engine, &mut cx).await?;
                Ok(Value::new(move |py| {
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("task_ids", PyTuple::new(py, &outcome.task_ids)?)?;
                    kwargs.set_item("detached_reason", outcome.detached_reason)?;
                    Ok(
                        facade_class(py, "protocore.runtime.query._BackgroundWakeOutcome")?
                            .call((), Some(&kwargs))?
                            .unbind(),
                    )
                }))
            })
        }),
    )
}

/// `await _merge_pinned_skills(engine, store, entries)`.
#[pyfunction]
#[pyo3(name = "_merge_pinned_skills")]
fn merge_pinned_skills_py(
    engine: &Bound<'_, PyAny>,
    store: &Bound<'_, PyAny>,
    entries: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_merge_pinned_skills")?;
    engines_store(engine, store, "_merge_pinned_skills")?;
    let entries = Vec::<SkillIndexEntry>::from_host(entries)?;
    awaitable(
        engine.py(),
        native,
        Box::new(|engine, mut cx| {
            Box::pin(async move {
                let merged = merge_pinned_skills(&engine, &mut cx, entries).await?;
                Ok(Value::new(move |py| {
                    let items = merged
                        .into_iter()
                        .map(|entry| entry.to_host(py))
                        .collect::<PyResult<Vec<_>>>()?;
                    Ok(PyList::new(py, items)?.into_any().unbind())
                }))
            })
        }),
    )
}

/// `await _resolve_skill_bundle(engine, store, skill_name)`.
#[pyfunction]
#[pyo3(name = "_resolve_skill_bundle")]
fn resolve_skill_bundle_py(
    engine: &Bound<'_, PyAny>,
    store: &Bound<'_, PyAny>,
    skill_name: String,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_resolve_skill_bundle")?;
    // The engine's own store is the port its turn reads; any other is the
    // host's object, read as a store.
    let port = if store.is(&engine.getattr("skills")?) {
        None
    } else {
        Some(detect::skill_store(store))
    };
    awaitable(
        engine.py(),
        native,
        Box::new(move |engine, mut cx| {
            Box::pin(async move {
                let store = port.unwrap_or_else(|| cx.ports().skills.clone());
                let bundle = resolve_skill_bundle(&engine, &mut cx, &*store, &skill_name).await?;
                Ok(Value::new(move |py| match bundle {
                    Some(bundle) => bundle.to_host(py),
                    None => Ok(py.None()),
                }))
            })
        }),
    )
}

macro_rules! unit_coroutines {
    ($($fn_name:ident = $name:literal => $call:path;)*) => {
        $(
            #[pyfunction]
            #[pyo3(name = $name)]
            fn $fn_name(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
                let native = native(engine, $name)?;
                awaitable(
                    engine.py(),
                    native,
                    Box::new(|engine, mut cx| {
                        Box::pin(async move {
                            $call(&engine, &mut cx).await?;
                            Ok(Value::none())
                        })
                    }),
                )
            }
        )*

        fn register_unit(ns: &Bound<'_, PyModule>) -> PyResult<()> {
            $(ns.add_function(wrap_pyfunction!($fn_name, ns)?)?;)*
            Ok(())
        }
    };
}

unit_coroutines! {
    persist_live_control_py = "_persist_live_control" => persist_live_control;
    reload_live_control_py = "_reload_live_control" => reload_live_control;
    populate_discovered_rules_py = "_populate_discovered_rules" => populate_discovered_rules;
}

/// `await _record_outcome_started(engine, tool_call, intent)`.
#[pyfunction]
#[pyo3(name = "_record_outcome_started")]
fn record_outcome_started_py(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    intent: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_record_outcome_started")?;
    let call = call_of(tool_call)?;
    let intent = intent_record_of(intent)?;
    awaitable(
        engine.py(),
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                record_outcome_started(&engine, &cx, &call, &intent).await?;
                Ok(Value::none())
            })
        }),
    )
}

/// `await _record_outcome_finished(engine, tool_call, intent, outcome)`.
#[pyfunction]
#[pyo3(name = "_record_outcome_finished")]
fn record_outcome_finished_py(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    intent: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_record_outcome_finished")?;
    let call = call_of(tool_call)?;
    let intent = intent_record_of(intent)?;
    let outcome = outcome_from_py(outcome)?;
    awaitable(
        engine.py(),
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                record_outcome_finished(&engine, &cx, &call, &intent, &outcome).await?;
                Ok(Value::none())
            })
        }),
    )
}

/// `await _safe_hook_invoke(engine, event, payload)`.
#[pyfunction]
#[pyo3(name = "_safe_hook_invoke")]
fn safe_hook_invoke_py(
    engine: &Bound<'_, PyAny>,
    event: &Bound<'_, PyAny>,
    payload: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_safe_hook_invoke")?;
    let event = HookEvent::from_host(event)?;
    let payload = Map::<String, Json>::from_host(payload)?;
    awaitable(
        engine.py(),
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let result = core::safe_hook_invoke(&engine, &cx, event, payload).await?;
                Ok(Value::new(move |py| result.to_host(py)))
            })
        }),
    )
}

/// `await _with_turn_context(engine, messages)`: `(messages, added)`, the
/// given message objects first.
#[pyfunction]
#[pyo3(name = "_with_turn_context")]
fn with_turn_context_py(
    engine: &Bound<'_, PyAny>,
    messages: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine, "_with_turn_context")?;
    let given: Vec<Py<PyAny>> = messages
        .try_iter()?
        .map(|m| m.map(Bound::unbind))
        .collect::<PyResult<_>>()?;
    let original = messages.clone().unbind();
    let crate_messages = given
        .iter()
        .map(|m| message_of(m.bind(py)))
        .collect::<PyResult<Vec<Arc<Message>>>>()?;
    awaitable(
        py,
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let count = crate_messages.len();
                let (all, added) = with_turn_context(&engine, &cx, crate_messages).await?;
                Ok(Value::new(move |py| {
                    // Nothing added: the list given, itself.
                    if added == 0 {
                        return Ok(PyTuple::new(
                            py,
                            [original, 0i64.into_pyobject(py)?.into_any().unbind()],
                        )?
                        .into_any()
                        .unbind());
                    }
                    let mut items = given;
                    for message in all.iter().skip(count) {
                        items.push(message_to_py(py, message)?);
                    }
                    let list = PyList::new(py, items)?;
                    Ok(PyTuple::new(
                        py,
                        [
                            list.into_any().unbind(),
                            added.into_pyobject(py)?.into_any().unbind(),
                        ],
                    )?
                    .into_any()
                    .unbind())
                }))
            })
        }),
    )
}

// ---- async generators ------------------------------------------------------

/// The stream `_refuse_call_over_cap(engine, tool_call)` iterates.
#[pyfunction]
fn _open_refuse_call_over_cap(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_refuse_call_over_cap")?;
    let call = call_of(tool_call)?;
    events(
        engine.py(),
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let mut sink = RoundSink::new();
                refuse_call_over_cap(&engine, &cx, &call, &mut sink).await?;
                Ok(Value::none())
            })
        }),
    )
}

/// The stream `_salvage_truncated_write_to_disk(engine, tool_call,
/// salvaged_content)` iterates.
#[pyfunction]
fn _open_salvage_truncated_write(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    salvaged_content: String,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_salvage_truncated_write_to_disk")?;
    let call = call_of(tool_call)?;
    events(
        engine.py(),
        native,
        Box::new(move |engine, cx| {
            Box::pin(async move {
                let mut sink = DriveSink::new(&cx);
                salvage_truncated_write_to_disk(&engine, &cx, &call, &salvaged_content, &mut sink)
                    .await
                    .map_err(TurnError::from)?;
                Ok(Value::none())
            })
        }),
    )
}

/// The stream `_settle_interrupted_tool_intents(engine)` iterates.
#[pyfunction]
fn _open_settle_interrupted_tool_intents(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_settle_interrupted_tool_intents")?;
    events(
        engine.py(),
        native,
        Box::new(|engine, mut cx| {
            Box::pin(async move {
                core::dispatch::settle_interrupted_tool_intents(&engine, &mut cx).await?;
                Ok(Value::none())
            })
        }),
    )
}

/// The stream `_projected_turn_events(engine)` iterates: the prepared turn
/// through the public delivery boundary, the per-turn reset left to the
/// caller (`_query`).
#[pyfunction]
fn _open_projected_turn_events(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    Ok(
        crate::engine::query_names::open_prepared_turn(engine, false, Delivery::Projected)?
            .into_any(),
    )
}

/// The stream `_query_raw(engine)` iterates: the prepared turn and its
/// `run_finalize`, each event as the turn yields it, before the public
/// delivery boundary (`_projected_turn_events` is the one that projects).
#[pyfunction]
fn _open_query_raw(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    Ok(crate::engine::query_names::open_prepared_turn(engine, false, Delivery::Raw)?.into_any())
}

/// The stream `_stream_one_assistant_message(engine, context)` iterates: the
/// loop of assistant messages for `context`, each event raw.
#[pyfunction]
fn _open_stream_one_assistant_message(
    engine: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    Ok(crate::engine::query_names::open_assistant_messages(engine, context)?.into_any())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = module(m)?;
    ns.add_function(wrap_pyfunction!(manifest_request_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(maybe_place_background_wakes_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(merge_pinned_skills_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(resolve_skill_bundle_py, &ns)?)?;
    register_unit(&ns)?;
    ns.add_function(wrap_pyfunction!(record_outcome_started_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(record_outcome_finished_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(safe_hook_invoke_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(with_turn_context_py, &ns)?)?;
    for (opener, name) in [
        ("_open_refuse_call_over_cap", "_refuse_call_over_cap"),
        (
            "_open_salvage_truncated_write",
            "_salvage_truncated_write_to_disk",
        ),
        (
            "_open_settle_interrupted_tool_intents",
            "_settle_interrupted_tool_intents",
        ),
        ("_open_projected_turn_events", "_projected_turn_events"),
        ("_open_query_raw", "_query_raw"),
        (
            "_open_stream_one_assistant_message",
            "_stream_one_assistant_message",
        ),
    ] {
        match opener {
            "_open_refuse_call_over_cap" => {
                ns.add_function(wrap_pyfunction!(_open_refuse_call_over_cap, &ns)?)?
            }
            "_open_salvage_truncated_write" => {
                ns.add_function(wrap_pyfunction!(_open_salvage_truncated_write, &ns)?)?
            }
            "_open_settle_interrupted_tool_intents" => ns.add_function(wrap_pyfunction!(
                _open_settle_interrupted_tool_intents,
                &ns
            )?)?,
            "_open_query_raw" => ns.add_function(wrap_pyfunction!(_open_query_raw, &ns)?)?,
            "_open_stream_one_assistant_message" => {
                ns.add_function(wrap_pyfunction!(_open_stream_one_assistant_message, &ns)?)?
            }
            _ => ns.add_function(wrap_pyfunction!(_open_projected_turn_events, &ns)?)?,
        }
        // `_query_raw` catches what its own `yield` raises (`except
        // Exception`, then `run_finalize`); `_stream_one_assistant_message`
        // yields the turn's events from its own frame, inside the attempt's
        // `try`. The others yield what they iterate, or nothing a host
        // throws into.
        let throws = matches!(name, "_query_raw" | "_stream_one_assistant_message");
        publish_generator(m, &ns, opener, name, throws)?;
    }
    Ok(())
}
