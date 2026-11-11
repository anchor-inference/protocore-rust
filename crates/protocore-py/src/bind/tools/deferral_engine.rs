// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The functions of `protocore.runtime.tool_deferral` that take the engine,
//! and the engine attributes the module keeps.
//!
//! The engine object is the native `QueryEngine`; the functions run over the
//! crate's engine under it (`SurfaceEngine`), so what one writes is what the
//! next turn reads. The tools and the registry behind it may be the host's
//! own objects: they are called through the contract's ports with a call
//! context of their own, detached from any drive, as these functions are
//! called outside one.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use protocore::contracts::tool_registry::{ToolGroup, ToolVisibilityPolicy};
use protocore::contracts::types::{ToolCall, ToolDefinition};
use protocore::ports::CallCx;
use protocore::ports::drive::{DriveId, DriveScope, NativeDrive};
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::tool_deferral::{self as core, DeferralSlots};
use protocore::runtime::tool_dispatch::{DispatchErrorKind, DispatchOutcome};
use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyFrozenSet, PyList, PyModule, PyTuple};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::deferral::{PyToolDeferral, decision_of, deferral_object, groups_of, read, tool_of};
use crate::bind::leaves::events::turn_event_to_py;
use crate::bind::leaves::{add_function, facade_attr};
use crate::engine::slot_attrs::{self, SlotAttr, SlotGet, SlotSet};
use crate::engine::view::native_engine;
use crate::rt::host_error::port_error_into_py;
use crate::types::pydantic::{json_from_py, json_to_py};
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.tool_deferral";
const TYPES: &str = "protocore.contracts.types";

/// The crate engine under `engine` and a call context for the ports it
/// calls. The drive's event pull is kept alive for the call.
fn engine_cx(engine: &Bound<'_, PyAny>) -> PyResult<(QueryEngine, CallCx, Box<dyn std::any::Any>)> {
    let native = native_engine(engine)?;
    let (drive, pull) = NativeDrive::open();
    let scope: Arc<dyn DriveScope> = drive;
    let cx = native.call_cx(scope, DriveId::next());
    Ok((native, cx, Box::new(pull)))
}

fn port<T>(py: Python<'_>, result: Result<T, protocore::ports::PortError>) -> PyResult<T> {
    result.map_err(|error| port_error_into_py(py, &error))
}

fn strings(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    value.try_iter()?.map(|item| item?.extract()).collect()
}

fn definition_object<'py>(
    py: Python<'py>,
    definition: &ToolDefinition,
) -> PyResult<Bound<'py, PyAny>> {
    let document = serde_json::to_value(definition)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    facade_attr(py, TYPES, "ToolDefinition")?
        .call_method1("model_validate", (json_to_py(py, &document)?,))
}

fn group_object<'py>(py: Python<'py>, group: &ToolGroup) -> PyResult<Bound<'py, PyAny>> {
    let document = serde_json::to_value(group)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    facade_attr(py, "protocore.contracts.tool_registry", "ToolGroup")?
        .call_method1("model_validate", (json_to_py(py, &document)?,))
}

fn definitions_list<'py>(
    py: Python<'py>,
    definitions: &[ToolDefinition],
) -> PyResult<Bound<'py, PyList>> {
    let list = PyList::empty(py);
    for definition in definitions {
        list.append(definition_object(py, definition)?)?;
    }
    Ok(list)
}

fn events_list(
    py: Python<'_>,
    events: Vec<protocore::runtime::events::TurnEvent>,
) -> PyResult<Py<PyAny>> {
    let list = PyList::empty(py);
    for event in events {
        list.append(turn_event_to_py(py, event)?)?;
    }
    Ok(list.into_any().unbind())
}

fn model<T: DeserializeOwned>(obj: &Bound<'_, PyAny>) -> PyResult<T> {
    read(obj)
}

// ---- the helpers --------------------------------------------------------------

/// `_definition_tokens(definition, rc)`.
#[pyfunction]
fn _definition_tokens(definition: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    let rc = snapshot_of(rc)?;
    let definition: ToolDefinition = model(definition)?;
    Ok(core::definition_tokens(&definition, &rc))
}

fn declared_of(groups: &[ToolGroup]) -> HashMap<&str, &ToolGroup> {
    groups
        .iter()
        .map(|group| (group.name.as_str(), group))
        .collect()
}

fn declared_groups(declared: &Bound<'_, PyAny>) -> PyResult<Vec<ToolGroup>> {
    let mut groups = Vec::new();
    for pair in declared.call_method0("items")?.try_iter()? {
        let pair = pair?;
        let mut group: ToolGroup = model(&pair.get_item(1)?)?;
        group.name = pair.get_item(0)?.extract()?;
        groups.push(group);
    }
    Ok(groups)
}

fn string_map(value: &Bound<'_, PyAny>) -> PyResult<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for pair in value.call_method0("items")?.try_iter()? {
        let pair = pair?;
        map.insert(
            pair.get_item(0)?.extract()?,
            pair.get_item(1)?.str()?.to_string(),
        );
    }
    Ok(map)
}

/// `_load_of(name, declared, loads)`.
#[pyfunction]
fn _load_of(name: &str, declared: &Bound<'_, PyAny>, loads: &Bound<'_, PyAny>) -> PyResult<String> {
    let groups = declared_groups(declared)?;
    Ok(core::load_of(
        name,
        &declared_of(&groups),
        &string_map(loads)?,
    ))
}

/// `_is_dynamic(declared, name)`.
#[pyfunction]
fn _is_dynamic(declared: &Bound<'_, PyAny>, name: &str) -> PyResult<bool> {
    let groups = declared_groups(declared)?;
    Ok(core::is_dynamic(&declared_of(&groups), name))
}

/// `_choose_deferred(*, tools, groups, declared, overrides, protected,
/// discovery_names, rc, restored, restored_reasons)`.
#[pyfunction]
#[pyo3(signature = (*, tools, groups, declared, overrides, protected, discovery_names, rc,
                    restored, restored_reasons))]
#[allow(
    clippy::too_many_arguments,
    reason = "the keyword arguments of the reference's _choose_deferred()"
)]
fn _choose_deferred<'py>(
    py: Python<'py>,
    tools: &Bound<'py, PyAny>,
    groups: &Bound<'py, PyAny>,
    declared: &Bound<'py, PyAny>,
    overrides: &Bound<'py, PyAny>,
    protected: &Bound<'py, PyAny>,
    discovery_names: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    restored: &Bound<'py, PyAny>,
    restored_reasons: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let tools = tools
        .try_iter()?
        .map(|tool| tool_of(&tool?))
        .collect::<PyResult<Vec<_>>>()?;
    let groups = groups_of(groups)?;
    let declared_groups = declared_groups(declared)?;
    let restored = if restored.is_none() {
        None
    } else {
        Some(strings(restored)?)
    };
    let protected: BTreeSet<String> = strings(protected)?.into_iter().collect();
    let discovery: BTreeSet<String> = strings(discovery_names)?.into_iter().collect();
    let rc = snapshot_of(rc)?;
    let (chosen, reasons) = core::choose_deferred(
        &tools,
        &groups,
        &declared_of(&declared_groups),
        &string_map(overrides)?,
        &protected,
        &discovery,
        &rc,
        restored.as_deref(),
        &strings(restored_reasons)?,
    );
    PyTuple::new(
        py,
        [
            PyList::new(py, chosen)?.into_any(),
            PyList::new(py, reasons)?.into_any(),
        ],
    )
}

// ---- over an engine -------------------------------------------------------------

/// `tools_loaded_this_step(engine)`.
#[pyfunction]
fn tools_loaded_this_step<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyFrozenSet>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let names = port(py, core::tools_loaded_this_step(&native, &cx))?;
    PyFrozenSet::new(py, names)
}

/// `_catalogue_key(engine)`.
#[pyfunction]
fn _catalogue_key<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let key = port(py, core::catalogue_key(&native, &cx))?;
    let groups = key
        .groups
        .iter()
        .map(|group| group_object(py, group))
        .collect::<PyResult<Vec<_>>>()?;
    let loads = key
        .loads
        .iter()
        .map(|(group, load)| PyTuple::new(py, [group, load]))
        .collect::<PyResult<Vec<_>>>()?;
    PyTuple::new(
        py,
        [
            PyTuple::new(py, &key.names)?.into_any(),
            PyTuple::new(py, groups)?.into_any(),
            PyTuple::new(py, loads)?.into_any(),
            PyFrozenSet::new(py, &key.visible)?.into_any(),
            PyFrozenSet::new(py, &key.blocked)?.into_any(),
            PyFrozenSet::new(py, &key.pinned)?.into_any(),
            PyFrozenSet::new(py, &key.forced_pinned)?.into_any(),
            key.execution_profile.into_bound_py_any(py)?,
            PyFrozenSet::new(py, &key.subagent_tool_allowlist)?.into_any(),
        ],
    )
}

/// `_unpinned_policy(engine, policy)`.
#[pyfunction]
fn _unpinned_policy<'py>(
    engine: &Bound<'py, PyAny>,
    policy: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let given: ToolVisibilityPolicy = model(policy)?;
    let unpinned = core::unpinned_policy(&native, &given);
    if unpinned.pinned == given.pinned {
        return Ok(policy.clone());
    }
    let update = PyDict::new(py);
    update.set_item("pinned", PyFrozenSet::new(py, &unpinned.pinned)?)?;
    // The pin copies `set(...)`; the model's field is a frozenset either way.
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    policy.call_method("model_copy", (), Some(&kwargs))
}

/// `ensure_tool_deferral(engine, policy=None)`.
#[pyfunction]
#[pyo3(signature = (engine, policy=None))]
fn ensure_tool_deferral(
    engine: &Bound<'_, PyAny>,
    policy: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyToolDeferral>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let given: Option<ToolVisibilityPolicy> = match policy.filter(|p| !p.is_none()) {
        Some(policy) => Some(model(policy)?),
        None => None,
    };
    let decision = port(py, core::ensure_tool_deferral(&native, &cx, given.as_ref()))?;
    deferral_object(py, &decision)
}

/// `note_prompt_prefix_restarted(engine)`.
#[pyfunction]
fn note_prompt_prefix_restarted(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let native = native_engine(engine)?;
    native.with_state_host(|state| state.deferral.note_prompt_prefix_restarted());
    Ok(())
}

/// `_catalogue_follows_load(engine, groups)`.
#[pyfunction]
fn _catalogue_follows_load(engine: &Bound<'_, PyAny>, groups: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    port(
        py,
        core::catalogue_follows_load(&native, &cx, &strings(groups)?),
    )
}

/// `tool_catalogue_block(engine)`.
#[pyfunction]
fn tool_catalogue_block(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::tool_catalogue_block(&native_engine(engine)?))
}

/// `build_tool_surface(engine)`.
#[pyfunction]
fn build_tool_surface<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let surface = port(py, core::build_tool_surface(&native, &cx))?;
    definitions_list(py, &surface)
}

/// `_clip_left_tools_off(engine, present)`.
#[pyfunction]
fn _clip_left_tools_off(engine: &Bound<'_, PyAny>, present: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let present: HashSet<String> = strings(present)?.into_iter().collect();
    port(py, core::clip_left_tools_off(&native, &cx, &present))
}

/// `_fit_loaded(engine, appended, room)`.
#[pyfunction]
fn _fit_loaded<'py>(
    engine: &Bound<'py, PyAny>,
    appended: &Bound<'py, PyAny>,
    room: i64,
) -> PyResult<Bound<'py, PyList>> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let definitions = appended
        .try_iter()?
        .map(|definition| model::<ToolDefinition>(&definition?))
        .collect::<PyResult<Vec<_>>>()?;
    let kept = core::fit_loaded(
        &native,
        definitions,
        usize::try_from(room.max(0)).unwrap_or(0),
    );
    definitions_list(py, &kept)
}

/// `_admits(engine)`: a callable `name -> bool`, over the policy and the
/// declared tool set as they are now.
#[pyfunction]
fn _admits<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyCFunction>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let admitted = port(py, core::admits(&native, &cx))?;
    PyCFunction::new_closure(py, None, None, move |args, _kwargs| -> PyResult<bool> {
        let name: String = args.get_item(0)?.extract()?;
        Ok(admitted(&name))
    })
}

/// `_group_loaded_events(engine, loads)`.
#[pyfunction]
fn _group_loaded_events(
    engine: &Bound<'_, PyAny>,
    loads: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let mut by_group: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for pair in loads.call_method0("items")?.try_iter()? {
        let pair = pair?;
        let entry = pair.get_item(1)?;
        by_group.insert(
            pair.get_item(0)?.extract()?,
            (entry.get_item(0)?.extract()?, strings(&entry.get_item(1)?)?),
        );
    }
    events_list(
        engine.py(),
        core::group_loaded_events(&native.config().run_id, &by_group),
    )
}

/// The crate's view of a dispatch outcome: what `observe_dispatched_tool`
/// reads - the success, the error mark, the kind of error, and the metadata.
fn outcome_of(obj: &Bound<'_, PyAny>) -> PyResult<DispatchOutcome> {
    let call = obj.getattr("tool_call")?;
    let mut tool_call = ToolCall::new(call.getattr("name")?.extract::<String>()?, Map::new());
    tool_call.id = call.getattr("id")?.extract()?;
    let mut outcome = DispatchOutcome::new(
        tool_call,
        obj.getattr("success")?.is_truthy()?,
        obj.getattr("content")?.str()?.to_string(),
        obj.getattr("is_error")?.is_truthy()?,
    );
    let kind = obj.getattr("error_kind")?;
    if !kind.is_none() {
        let value: String = kind.getattr("value")?.extract()?;
        outcome.error_kind = DispatchErrorKind::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value);
    }
    let metadata = obj.getattr("metadata")?;
    if metadata.is_truthy()? {
        let Value::Object(map) = json_from_py(&metadata)? else {
            return Ok(outcome);
        };
        outcome.metadata = Some(map);
    }
    Ok(outcome)
}

/// `observe_dispatched_tool(engine, tool_name, tool_call_id, outcome)`.
#[pyfunction]
fn observe_dispatched_tool(
    engine: &Bound<'_, PyAny>,
    tool_name: &str,
    tool_call_id: &str,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let outcome = outcome_of(outcome)?;
    let events = port(
        py,
        core::observe_dispatched_tool(&native, &cx, tool_name, tool_call_id, &outcome),
    )?;
    events_list(py, events)
}

fn calls_of(calls: &Bound<'_, PyAny>) -> PyResult<Vec<ToolCall>> {
    calls.try_iter()?.map(|call| model(&call?)).collect()
}

/// `calls_held_for_rules(engine, calls)`.
#[pyfunction]
fn calls_held_for_rules<'py>(
    engine: &Bound<'py, PyAny>,
    calls: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let held = port(
        py,
        core::calls_held_for_rules(&native, &cx, &calls_of(calls)?),
    )?;
    let out = PyDict::new(py);
    for (id, group) in held {
        out.set_item(id, group)?;
    }
    Ok(out)
}

/// `hold_call_for_rules(engine, call, group)`.
#[pyfunction]
fn hold_call_for_rules<'py>(
    engine: &Bound<'py, PyAny>,
    call: &Bound<'py, PyAny>,
    group: &str,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let call: ToolCall = model(call)?;
    let (text, events) = port(py, core::hold_call_for_rules(&native, &cx, &call, group))?;
    PyTuple::new(
        py,
        [
            text.into_bound_py_any(py)?,
            events_list(py, events)?.into_bound(py),
        ],
    )
}

/// `seed_tool_groups(engine)`.
#[pyfunction]
fn seed_tool_groups(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    port(py, core::seed_tool_groups(&native, &cx))
}

/// `seed_group_events(engine)`.
#[pyfunction]
fn seed_group_events(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let (native, cx, _pull) = engine_cx(engine)?;
    let events = port(py, core::seed_group_events(&native, &cx))?;
    events_list(py, events)
}

// ---- the engine's attributes -----------------------------------------------------

fn slots_of<R>(engine: &QueryEngine, f: impl FnOnce(&mut DeferralSlots) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

fn names_tuple(py: Python<'_>, names: &[String]) -> PyResult<Py<PyAny>> {
    Ok(PyTuple::new(py, names)?.into_any().unbind())
}

fn optional_names(value: &Bound<'_, PyAny>) -> PyResult<Option<Vec<String>>> {
    if value.is_none() {
        Ok(None)
    } else {
        Ok(Some(strings(value)?))
    }
}

macro_rules! state_slot {
    ($get:ident, $set:ident, |$s:ident, $py:ident| $read:expr, |$w:ident, $value:ident| $write:expr) => {
        fn $get(engine: &QueryEngine, $py: Python<'_>) -> PyResult<Py<PyAny>> {
            engine.with_state_host(|state| {
                let $s = &state.deferral;
                $read
            })
        }
        fn $set(engine: &QueryEngine, $value: &Bound<'_, PyAny>) -> PyResult<()> {
            engine.with_state_host(|state| {
                let $w = &mut state.deferral;
                $write
            })
        }
    };
}

state_slot!(
    get_tool_deferral,
    set_tool_deferral,
    |s, py| match &s.tool_deferral {
        Some(decision) => Ok(deferral_object(py, decision)?.into_any()),
        None => Ok(py.None()),
    },
    |s, value| {
        s.tool_deferral = if value.is_none() {
            None
        } else {
            Some(decision_of(value.cast::<PyToolDeferral>()?)?)
        };
        Ok(())
    }
);

state_slot!(
    get_tool_deferral_key,
    set_tool_deferral_key,
    |s, py| match &s.tool_deferral_key {
        Some(_) => Ok(PyTuple::empty(py).into_any().unbind()),
        None => Ok(py.None()),
    },
    |s, value| {
        if !value.is_none() {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "_tool_deferral_key is made by the engine; only None can be assigned",
            ));
        }
        s.tool_deferral_key = None;
        Ok(())
    }
);

state_slot!(
    get_restored_deferred_groups,
    set_restored_deferred_groups,
    |s, py| match &s.restored_deferred_groups {
        Some(groups) => names_tuple(py, groups),
        None => Ok(py.None()),
    },
    |s, value| {
        s.restored_deferred_groups = optional_names(value)?;
        Ok(())
    }
);

state_slot!(
    get_rules_given,
    set_rules_given,
    |s, py| Ok(pyo3::types::PySet::new(py, &s.tool_group_rules_given)?
        .into_any()
        .unbind()),
    |s, value| {
        s.tool_group_rules_given = strings(value)?.into_iter().collect();
        Ok(())
    }
);

state_slot!(
    get_takes_rules,
    set_takes_rules,
    |s, py| s.catalogue_takes_loaded_rules.into_py_any(py),
    |s, value| {
        s.catalogue_takes_loaded_rules = value.is_truthy()?;
        Ok(())
    }
);

state_slot!(
    get_rules_mark,
    set_rules_mark,
    |s, py| s.tool_rules_mark.clone().into_py_any(py),
    |s, value| {
        s.tool_rules_mark = value.extract()?;
        Ok(())
    }
);

state_slot!(
    get_seeded,
    set_seeded,
    |s, py| names_tuple(py, &s.seeded_tool_names),
    |s, value| {
        s.seeded_tool_names = strings(value)?;
        Ok(())
    }
);

state_slot!(
    get_pending_seed,
    set_pending_seed,
    |s, py| names_tuple(py, &s.pending_seed_tool_groups),
    |s, value| {
        s.pending_seed_tool_groups = strings(value)?;
        Ok(())
    }
);

fn get_advertised(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    match slots_of(engine, |slots| slots.advertised_tool_names.clone()) {
        Some(names) => Ok(PyFrozenSet::new(py, names)?.into_any().unbind()),
        None => Ok(py.None()),
    }
}

fn set_advertised(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let names = optional_names(value)?.map(|names| names.into_iter().collect::<BTreeSet<_>>());
    slots_of(engine, |slots| slots.advertised_tool_names = names);
    Ok(())
}

fn get_discovered_when(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let names = slots_of(engine, |slots| slots.discovered_when_advertised.clone());
    Ok(PyFrozenSet::new(py, names)?.into_any().unbind())
}

fn set_discovered_when(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let names: BTreeSet<String> = strings(value)?.into_iter().collect();
    slots_of(engine, |slots| slots.discovered_when_advertised = names);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add(
        "_PROCESS_RULES_MARK_KEY",
        pyo3::types::PyBytes::new(py, core::process_rules_mark_key()),
    )?;
    for function in [
        wrap_pyfunction!(_definition_tokens, &ns)?,
        wrap_pyfunction!(_load_of, &ns)?,
        wrap_pyfunction!(_is_dynamic, &ns)?,
        wrap_pyfunction!(_choose_deferred, &ns)?,
        wrap_pyfunction!(tools_loaded_this_step, &ns)?,
        wrap_pyfunction!(_catalogue_key, &ns)?,
        wrap_pyfunction!(_unpinned_policy, &ns)?,
        wrap_pyfunction!(ensure_tool_deferral, &ns)?,
        wrap_pyfunction!(note_prompt_prefix_restarted, &ns)?,
        wrap_pyfunction!(_catalogue_follows_load, &ns)?,
        wrap_pyfunction!(tool_catalogue_block, &ns)?,
        wrap_pyfunction!(build_tool_surface, &ns)?,
        wrap_pyfunction!(_clip_left_tools_off, &ns)?,
        wrap_pyfunction!(_fit_loaded, &ns)?,
        wrap_pyfunction!(_admits, &ns)?,
        wrap_pyfunction!(_group_loaded_events, &ns)?,
        wrap_pyfunction!(observe_dispatched_tool, &ns)?,
        wrap_pyfunction!(calls_held_for_rules, &ns)?,
        wrap_pyfunction!(hold_call_for_rules, &ns)?,
        wrap_pyfunction!(seed_tool_groups, &ns)?,
        wrap_pyfunction!(seed_group_events, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    let slots: [(&'static str, SlotGet, SlotSet); 10] = [
        ("_tool_deferral", get_tool_deferral, set_tool_deferral),
        (
            "_tool_deferral_key",
            get_tool_deferral_key,
            set_tool_deferral_key,
        ),
        (
            "_restored_deferred_groups",
            get_restored_deferred_groups,
            set_restored_deferred_groups,
        ),
        ("_tool_group_rules_given", get_rules_given, set_rules_given),
        (
            "_catalogue_takes_loaded_rules",
            get_takes_rules,
            set_takes_rules,
        ),
        ("_tool_rules_mark", get_rules_mark, set_rules_mark),
        ("_seeded_tool_names", get_seeded, set_seeded),
        (
            "_pending_seed_tool_groups",
            get_pending_seed,
            set_pending_seed,
        ),
        ("_advertised_tool_names", get_advertised, set_advertised),
        (
            "_discovered_when_advertised",
            get_discovered_when,
            set_discovered_when,
        ),
    ];
    for (name, get, set) in slots {
        slot_attrs::register(
            py,
            SlotAttr {
                name,
                area: "tools",
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}
