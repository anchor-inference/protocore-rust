// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private attributes of the pin's engine (`query_engine.py:__init__`) the
//! turn keeps, as slots over the crate's state (`slot_attrs`):
//!
//! * over `EngineState`: `_identical_tool_counts`, `_loop_guard_nudge_count`,
//!   `_last_dispatched_prompt`, `_idle_compaction_probe`, `_tool_call_ledger`,
//!   `_verification_lifecycle`;
//! * over the round slot (`query::dispatch::RoundState`):
//!   `_unadmitted_tool_calls`, `_message_calls_admitted`,
//!   `_message_calls_carried`, `_rules_first_tool_call_ids`,
//!   `_truncation_recovery_prompt_counts`;
//! * over their own slots: `_pending_tool_call_names`
//!   (`query::stream::PendingToolCallNames`), `_skill_loaded_bundles`
//!   (`query::skills::SkillLoadedBundles`).
//!
//! None is in `_REARM_PRESERVED_ATTRS`; a re-arm starts each over with the
//! state it lives in. A container reads as a new `dict` / `list` / `set` of
//! the state, and a write is an assignment.
//!
//! Five more are what the pin's turn keeps for paths the native turn does
//! not take, so they never move from the value the pin's `__init__` gives
//! them: the reader-envelope hold of a gated candidate delivery
//! (`_pending_public_message_start`, `_pending_public_reader_turn_events`,
//! `_holding_reader_message`; the native turn refuses a gated delivery,
//! `query::project_public_turn_event`), the rules a filesystem touch newly
//! activated (`_pending_rules_activated`; rules discovery is refused on) and
//! the delivery gate itself (`_candidate_delivery_gate`, a value of the
//! config, which the native turn reads instead). Each reads as that value;
//! assigning the same value is a no-op, and anything else is held by the
//! engine object as a value the state cannot hold (`core::HELD`), so the
//! engine refuses to be used until `del` or a re-arm lets go of it.

use std::collections::{BTreeMap, HashMap};

use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple};
use serde_json::{Map, Value};

use protocore::runtime::query::dispatch::RoundState;
use protocore::runtime::query::skills::SkillLoadedBundles;
use protocore::runtime::query::stream::PendingToolCallNames;
use protocore::runtime::query_engine::QueryEngine;

use super::slot_attrs::{SlotAttr, SlotGet, SlotSet, register};
use crate::bind::leaves::facade_attr;
use crate::compat::convert::{FromHost, ToHost, model_from_host, model_to_host};

const AREA: &str = "engine-surface";

fn round<R>(engine: &QueryEngine, f: impl FnOnce(&mut RoundState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

fn text(value: &Bound<'_, PyAny>) -> PyResult<String> {
    match value.cast::<PyString>() {
        Ok(text) => Ok(text.to_str()?.to_owned()),
        Err(_) => Err(PyTypeError::new_err("not a str")),
    }
}

/// An `int` that is not a `bool`.
fn int(value: &Bound<'_, PyAny>) -> PyResult<i64> {
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err("a bool, not an int"));
    }
    value.extract()
}

/// A `dict` of `str` to `int`, in its order.
fn str_int_pairs(value: &Bound<'_, PyAny>) -> PyResult<Vec<(String, i64)>> {
    let dict = value.cast::<PyDict>()?;
    dict.iter()
        .map(|(k, v)| Ok((text(&k)?, int(&v)?)))
        .collect()
}

// --- over EngineState ----------------------------------------------------------

fn get_identical(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let counts = engine.with_state_host(|s| s.identical_tool_counts.clone());
    let dict = PyDict::new(py);
    for (key, count) in counts {
        dict.set_item(key, count)?;
    }
    Ok(dict.into_any().unbind())
}

fn set_identical(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let counts = str_int_pairs(value)?;
    engine.with_state_host(|s| s.identical_tool_counts = counts);
    Ok(())
}

fn get_nudges(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.loop_guard_nudge_count)
        .into_py_any(py)
}

fn set_nudges(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let count = int(value)?;
    engine.with_state_host(|s| s.loop_guard_nudge_count = count);
    Ok(())
}

/// `_last_dispatched_prompt`: `(model, raw_tokens)` or `None`.
fn get_dispatched(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    match engine.with_state_host(|s| s.last_dispatched_prompt.clone()) {
        None => Ok(py.None()),
        Some((model, tokens)) => Ok(PyTuple::new(
            py,
            [
                PyString::new(py, &model).into_any(),
                tokens.into_bound_py_any(py)?,
            ],
        )?
        .into_any()
        .unbind()),
    }
}

fn set_dispatched(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let prompt = if value.is_none() {
        None
    } else {
        let pair = value.cast::<PyTuple>()?;
        if pair.len() != 2 {
            return Err(PyValueError::new_err("not a pair"));
        }
        Some((text(&pair.get_item(0)?)?, int(&pair.get_item(1)?)?))
    };
    engine.with_state_host(|s| s.last_dispatched_prompt = prompt);
    Ok(())
}

// `_idle_compaction_probe` is the context area's (bind/context/engine_state.rs):
// it reads the probe as the pin's tuple.

/// `_tool_call_ledger`: the run's tool-call rows, as dicts.
fn get_ledger(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let rows = engine.with_state_host(|s| s.tool_call_ledger.clone());
    let rows = rows
        .iter()
        .map(|row| crate::types::pydantic::to_py(py, row))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PyList::new(py, rows)?.into_any().unbind())
}

fn set_ledger(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    if !value.is_instance_of::<PyList>() {
        return Err(PyTypeError::new_err("not a list"));
    }
    let rows = value
        .try_iter()?
        .map(|row| {
            let row = row?;
            if !row.is_instance_of::<PyDict>() {
                return Err(PyTypeError::new_err("a row that is not a dict"));
            }
            crate::types::pydantic::depythonize::<Map<String, Value>>(&row)
                .map_err(|e| PyTypeError::new_err(e.to_string()))
        })
        .collect::<PyResult<Vec<_>>>()?;
    engine.with_state_host(|s| s.tool_call_ledger = rows);
    Ok(())
}

const LIFECYCLE: &str = "protocore.contracts.evidence.VerificationLifecycle";

/// `_verification_lifecycle`: the engine's verification state, the same
/// value `verification_lifecycle` reads.
fn get_lifecycle(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    model_to_host(py, LIFECYCLE, &engine.verification_lifecycle())
}

/// `self._verification_lifecycle = value`: the pin's plain assignment.
fn set_lifecycle(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    if !value.is_instance(&facade_attr(
        value.py(),
        "protocore.contracts.evidence",
        "VerificationLifecycle",
    )?)? {
        return Err(PyTypeError::new_err("not a VerificationLifecycle"));
    }
    let lifecycle = model_from_host(value, LIFECYCLE)?;
    engine.with_state_host(|s| s.verification_lifecycle = lifecycle);
    Ok(())
}

// --- over the round slot ------------------------------------------------------

fn get_unadmitted(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let calls = round(engine, |r| r.unadmitted_tool_calls.clone());
    let dict = PyDict::new(py);
    for (id, reason) in calls {
        dict.set_item(id, reason)?;
    }
    Ok(dict.into_any().unbind())
}

fn set_unadmitted(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let calls = value
        .cast::<PyDict>()?
        .iter()
        .map(|(k, v)| Ok((text(&k)?, text(&v)?)))
        .collect::<PyResult<indexmap::IndexMap<_, _>>>()?;
    round(engine, |r| r.unadmitted_tool_calls = calls);
    Ok(())
}

fn get_message_calls_admitted(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    round(engine, |r| r.message_calls_admitted).into_py_any(py)
}

fn set_message_calls_admitted(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let count = int(value)?;
    round(engine, |r| r.message_calls_admitted = count);
    Ok(())
}

fn get_message_calls_carried(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(PyBool::new(py, round(engine, |r| r.message_calls_carried))
        .to_owned()
        .into_any()
        .unbind())
}

fn set_message_calls_carried(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let flag = value
        .cast::<PyBool>()
        .map_err(|_| PyTypeError::new_err("not a bool"))?
        .is_true();
    round(engine, |r| r.message_calls_carried = flag);
    Ok(())
}

fn get_rules_first(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let ids = round(engine, |r| r.rules_first_tool_call_ids.clone());
    let dict = PyDict::new(py);
    for (id, group) in ids {
        dict.set_item(id, group)?;
    }
    Ok(dict.into_any().unbind())
}

fn set_rules_first(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let ids = value
        .cast::<PyDict>()?
        .iter()
        .map(|(k, v)| Ok((text(&k)?, text(&v)?)))
        .collect::<PyResult<BTreeMap<_, _>>>()?;
    round(engine, |r| r.rules_first_tool_call_ids = ids);
    Ok(())
}

fn get_truncation_counts(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let counts = round(engine, |r| r.truncation_recovery_prompt_counts.clone());
    let dict = PyDict::new(py);
    for (key, count) in counts {
        dict.set_item(key, count)?;
    }
    Ok(dict.into_any().unbind())
}

fn set_truncation_counts(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let counts = str_int_pairs(value)?
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    round(engine, |r| r.truncation_recovery_prompt_counts = counts);
    Ok(())
}

// --- their own slots ----------------------------------------------------------

fn get_names(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let names = engine
        .slots()
        .with_unwitnessed(|n: &mut PendingToolCallNames| n.0.clone());
    let dict = PyDict::new(py);
    for (id, name) in names {
        dict.set_item(id, name)?;
    }
    Ok(dict.into_any().unbind())
}

fn set_names(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let names = value
        .cast::<PyDict>()?
        .iter()
        .map(|(k, v)| Ok((text(&k)?, text(&v)?)))
        .collect::<PyResult<HashMap<_, _>>>()?;
    engine
        .slots()
        .with_unwitnessed(|n: &mut PendingToolCallNames| n.0 = names);
    Ok(())
}

fn get_bundles(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let bundles = protocore::runtime::query::skills::skill_loaded_bundles(engine);
    let objects = bundles
        .into_iter()
        .map(|b| b.to_host(py))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, objects)?.into_any().unbind())
}

fn set_bundles(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    if !value.is_instance_of::<PyList>() {
        return Err(PyTypeError::new_err("not a list"));
    }
    let class = facade_attr(value.py(), "protocore.contracts.skills", "SkillBundle")?;
    let bundles = value
        .try_iter()?
        .map(|item| {
            let item = item?;
            if !item.is_instance(&class)? {
                return Err(PyTypeError::new_err("not a SkillBundle"));
            }
            FromHost::from_host(&item)
        })
        .collect::<PyResult<Vec<_>>>()?;
    engine
        .slots()
        .with_unwitnessed(|loaded: &mut SkillLoadedBundles| loaded.0 = bundles);
    Ok(())
}

// --- what the native turn never moves -------------------------------------------

/// The pin's `__init__` value of each, as the engine reads it now.
fn fresh(engine: &QueryEngine, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    Ok(match name {
        "_pending_public_message_start" => py.None(),
        "_pending_public_reader_turn_events" | "_pending_rules_activated" => {
            PyList::empty(py).into_any().unbind()
        }
        "_holding_reader_message" => false.into_py_any(py)?,
        "_candidate_delivery_gate" => delivery_gate(engine, py)?,
        "_exact_token_counts" => facade_attr(
            py,
            "protocore.runtime.request_budget",
            "ExactTokenCountCache",
        )?
        .call0()?
        .unbind(),
        _ => unreachable!("a fixed attribute of this module"),
    })
}

/// `CandidateDeliveryGate(config.verification_delivery, expected_run_id=…,
/// expected_root_run_id=…)` (`query_engine.py:1240-1246`).
fn delivery_gate(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use protocore::contracts::evidence::VerificationDelivery;
    let config = engine.config();
    let delivery = match config.verification_delivery {
        None => py.None(),
        Some(delivery) => {
            let value: String = crate::types::pydantic::depythonize(
                &crate::types::pydantic::to_py(py, &delivery)?,
            )?;
            facade_attr(py, "protocore.contracts.evidence", "VerificationDelivery")?
                .call1((value,))?
                .unbind()
        }
    };
    let gated = config.verification_delivery == Some(VerificationDelivery::Gated);
    let kwargs = PyDict::new(py);
    kwargs.set_item("expected_run_id", gated.then(|| config.run_id.clone()))?;
    kwargs.set_item(
        "expected_root_run_id",
        gated.then(|| config.root_run_id.clone()),
    )?;
    Ok(facade_attr(
        py,
        "protocore.runtime.candidate_delivery",
        "CandidateDeliveryGate",
    )?
    .call((delivery,), Some(&kwargs))?
    .unbind())
}

/// A write of the value the attribute has is no change; any other value is
/// one the state cannot hold.
fn same_as_fresh(engine: &QueryEngine, value: &Bound<'_, PyAny>, name: &str) -> PyResult<()> {
    let py = value.py();
    let now = fresh(engine, py, name)?;
    let now = now.bind(py);
    if value.get_type().is(now.get_type()) && value.eq(now)? {
        Ok(())
    } else {
        Err(PyTypeError::new_err(
            "a value of an attribute the native turn does not move",
        ))
    }
}

macro_rules! fixed {
    ($get:ident, $set:ident, $name:literal) => {
        fn $get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
            fresh(engine, py, $name)
        }
        fn $set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
            same_as_fresh(engine, value, $name)
        }
    };
}

fixed!(
    get_message_start,
    set_message_start,
    "_pending_public_message_start"
);
fixed!(
    get_reader_events,
    set_reader_events,
    "_pending_public_reader_turn_events"
);
fixed!(get_holding, set_holding, "_holding_reader_message");
fixed!(
    get_rules_activated,
    set_rules_activated,
    "_pending_rules_activated"
);
fixed!(get_gate, set_gate, "_candidate_delivery_gate");
fixed!(get_exact_counts, set_exact_counts, "_exact_token_counts");

/// `last_heartbeat_ms` (`:1235`): the host's liveness stamp, held by the
/// state so a snapshot carries it.
fn get_heartbeat(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.last_heartbeat_ms)
        .into_py_any(py)
}

fn set_heartbeat(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let stamp = int(value)?;
    engine.with_state_host(|s| s.last_heartbeat_ms = stamp);
    Ok(())
}

// --- preserved state of the engine ---------------------------------------------

fn get_live_model(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.live_model_name.clone())
        .into_py_any(py)
}

fn set_live_model(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let model = if value.is_none() {
        None
    } else {
        Some(text(value)?)
    };
    engine.with_state_host(|s| s.live_model_name = model);
    Ok(())
}

fn get_overhead(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.request_overhead_tokens_raw)
        .into_py_any(py)
}

fn set_overhead(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let tokens = int(value)?;
    engine.with_state_host(|s| s.request_overhead_tokens_raw = tokens);
    Ok(())
}

/// `_restored_model_change`: `(seated_on, persisted_rung)` or `None`.
fn get_model_change(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    match engine.with_state_host(|s| s.restored_model_change.clone()) {
        None => Ok(py.None()),
        Some((seated, persisted)) => Ok(PyTuple::new(py, [seated, persisted])?.into_any().unbind()),
    }
}

fn set_model_change(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let change = if value.is_none() {
        None
    } else {
        let pair = value.cast::<PyTuple>()?;
        if pair.len() != 2 {
            return Err(PyValueError::new_err("not a pair"));
        }
        Some((text(&pair.get_item(0)?)?, text(&pair.get_item(1)?)?))
    };
    engine.with_state_host(|s| s.restored_model_change = change);
    Ok(())
}

/// `_last_request_manifest`: the reference of the last request, a dict or
/// `None`. The dict is made of the engine's map and read-only
/// (`frozen`): the turn replaces the map with each request it makes, so a
/// dict changed in place would change nothing the engine reads, and the
/// change is refused rather than lost; a changed copy is assigned.
fn get_manifest(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    match engine.with_state_host(|s| s.last_request_manifest.clone()) {
        None => Ok(py.None()),
        Some(manifest) => Ok(super::frozen::freeze(
            crate::types::pydantic::to_py(py, &manifest)?,
            "protocore.runtime.query_engine.QueryEngine._last_request_manifest",
        )?
        .unbind()),
    }
}

fn set_manifest(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    // `value` is the interpreter's operand, borrowed through `__setattr__`.
    let kept = value.is_exact_instance_of::<PyDict>()
        && !crate::surface::unbuilt::is_callers_temporary(value);
    let manifest = if value.is_none() {
        None
    } else {
        if !value.is_instance_of::<PyDict>() {
            return Err(PyTypeError::new_err("not a dict"));
        }
        Some(
            crate::types::pydantic::depythonize::<Map<String, Value>>(value)
                .map_err(|e| PyTypeError::new_err(e.to_string()))?,
        )
    };
    engine.with_state_host(|s| s.last_request_manifest = manifest);
    if kept {
        crate::surface::unbuilt::warn_copied(
            value.py(),
            "the dict assigned to engine._last_request_manifest",
            "assign a changed dict again",
        )?;
    }
    Ok(())
}

const STEP_SETTINGS: &str = "protocore.contracts.step_settings.StepSettings";

/// `_last_step_settings`: the settings the newest request was built with.
fn get_step_settings(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    match engine.with_state_host(|s| s.last_step_settings.clone()) {
        None => Ok(py.None()),
        Some(settings) => model_to_host(py, STEP_SETTINGS, &settings),
    }
}

fn set_step_settings(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let settings = if value.is_none() {
        None
    } else {
        if !value.is_instance(&facade_attr(
            value.py(),
            "protocore.contracts.step_settings",
            "StepSettings",
        )?)? {
            return Err(PyTypeError::new_err("not a StepSettings"));
        }
        Some(model_from_host(value, STEP_SETTINGS)?)
    };
    engine.with_state_host(|s| s.last_step_settings = settings);
    Ok(())
}

/// A field of weak references to the history's messages (`_dispatched_history`,
/// `_persisted_history`, `_prompt_anchor`): the crate keeps the messages
/// themselves. `None` reads as `None`; what the native engine recorded is
/// not handed out, loudly.
fn history_reference(name: &str) -> PyErr {
    crate::surface::unbuilt::UnbuiltError::new_err(format!(
        "protocore.runtime.query_engine.QueryEngine.{name} of a history the native engine \
         recorded is not built yet: the crate keeps the messages, not weak references to them"
    ))
}

macro_rules! history_reference_slot {
    ($get:ident, $set:ident, $field:ident, $name:literal) => {
        fn $get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
            if engine.with_state_host(|s| s.$field.is_none()) {
                Ok(py.None())
            } else {
                Err(history_reference($name))
            }
        }
        /// Only `None` is the state's: the reference's code writes nothing
        /// else from the host's side.
        fn $set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
            if !value.is_none() {
                return Err(PyTypeError::new_err(
                    "a history the native engine did not record",
                ));
            }
            engine.with_state_host(|s| s.$field = None);
            Ok(())
        }
    };
}

history_reference_slot!(
    get_dispatched_history,
    set_dispatched_history,
    dispatched_history,
    "_dispatched_history"
);
history_reference_slot!(
    get_persisted_history,
    set_persisted_history,
    persisted_history,
    "_persisted_history"
);
history_reference_slot!(
    get_prompt_anchor,
    set_prompt_anchor,
    prompt_anchor,
    "_prompt_anchor"
);

pub(crate) fn register_all(py: Python<'_>) -> PyResult<()> {
    let slots: [(&'static str, SlotGet, SlotSet); 27] = [
        ("_exact_token_counts", get_exact_counts, set_exact_counts),
        ("last_heartbeat_ms", get_heartbeat, set_heartbeat),
        ("_live_model_name", get_live_model, set_live_model),
        ("_request_overhead_tokens_raw", get_overhead, set_overhead),
        ("_restored_model_change", get_model_change, set_model_change),
        ("_last_request_manifest", get_manifest, set_manifest),
        ("_last_step_settings", get_step_settings, set_step_settings),
        (
            "_dispatched_history",
            get_dispatched_history,
            set_dispatched_history,
        ),
        (
            "_persisted_history",
            get_persisted_history,
            set_persisted_history,
        ),
        ("_prompt_anchor", get_prompt_anchor, set_prompt_anchor),
        ("_identical_tool_counts", get_identical, set_identical),
        ("_loop_guard_nudge_count", get_nudges, set_nudges),
        ("_last_dispatched_prompt", get_dispatched, set_dispatched),
        ("_tool_call_ledger", get_ledger, set_ledger),
        ("_verification_lifecycle", get_lifecycle, set_lifecycle),
        ("_unadmitted_tool_calls", get_unadmitted, set_unadmitted),
        (
            "_message_calls_admitted",
            get_message_calls_admitted,
            set_message_calls_admitted,
        ),
        (
            "_message_calls_carried",
            get_message_calls_carried,
            set_message_calls_carried,
        ),
        (
            "_rules_first_tool_call_ids",
            get_rules_first,
            set_rules_first,
        ),
        (
            "_truncation_recovery_prompt_counts",
            get_truncation_counts,
            set_truncation_counts,
        ),
        ("_pending_tool_call_names", get_names, set_names),
        ("_skill_loaded_bundles", get_bundles, set_bundles),
        (
            "_pending_public_message_start",
            get_message_start,
            set_message_start,
        ),
        (
            "_pending_public_reader_turn_events",
            get_reader_events,
            set_reader_events,
        ),
        ("_holding_reader_message", get_holding, set_holding),
        (
            "_pending_rules_activated",
            get_rules_activated,
            set_rules_activated,
        ),
        ("_candidate_delivery_gate", get_gate, set_gate),
    ];
    for (name, get, set) in slots {
        register(
            py,
            SlotAttr {
                name,
                area: AREA,
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}
