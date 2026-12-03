// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.run_state`: `RunScopedState`, the per-run state one
//! object carries across tool calls, shared by reference.
//!
//! The streak records and `ToolCallSoftCapState` / `TranscriptOrderedState`
//! are field-only dataclasses the facade copies from the pin; this is the one
//! class with behaviour.
//!
//! **What holds what.** The class is a mutable dataclass of the pin made
//! native: twenty fields, constructed as the dataclass `__init__` does
//! (positional or keyword, the catalog's defaults and factories), read and
//! assigned by name, compared by field (`==`, unhashable), `repr`ed, pickled
//! and copied by field, and seen by `dataclasses` through the declarations
//! `emulate` adds. Every field is the Python object it was given, so identity
//! holds (`state.cancel_event is event`, `state.host is host`) and a
//! container changed in place is the container the state holds.
//!
//! Beside the fields the object holds the crate's handle
//! (`protocore::contracts::run_state::RunScopedState`), one `Arc` for the
//! life of the object. [`native_handle`] refreshes it from the fields and
//! returns it: the host-typed fields (`rc`, the locks, the telemetry sinks,
//! the permit) as host values, `cancel_event` as the crate's port (an
//! `asyncio.Event` of the host, or none), and the plain data (`root_run_id`,
//! the streaks, the preconditions, the soft caps) by value. The copy is
//! one-way, Python to crate: until the crate's own tool dispatch lands, a
//! native writer into the handle would not reach these fields; nothing in the
//! crate writes it today.

use std::collections::BTreeSet;
use std::sync::Arc;

use indexmap::IndexMap;
use protocore::contracts::run_state::{
    ConsecutiveErrorStreak, RunScopedState, SignatureStreak, ToolStreak,
};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::HostValue;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PySet, PyType, PyWeakrefMethods, PyWeakrefReference};

use crate::bind::contracts_core::dataclass::{field, mutable_dataclass};
use crate::bind::contracts_core::support::getattr_opt;
use crate::bind::leaves::{add_function, facade_attr};
use crate::compat::convert::PyHost;

const MODULE: &str = "protocore.contracts.run_state";

// The order of the pin's fields.
const RC: usize = 0;
const ROOT_RUN_ID: usize = 1;
const CANCEL_EVENT: usize = 2;
const TOOL_SHARED_STATE_LOCK: usize = 3;
const RUN_WORK_LEDGER: usize = 4;
const RECOVERY_BUDGET: usize = 5;
const SUBAGENT_TREE_BUDGET: usize = 6;
const SUBAGENT_TREE_PERMIT: usize = 7;
const TOOL_CALL_SOFT_CAPS: usize = 8;
const TOOL_CALL_SOFT_CAP_STATE: usize = 9;
const CONSECUTIVE_ERROR: usize = 10;
const TRANSPORT_DOWN: usize = 11;
const TRANSPORT_DOWN_INJECTION_PENDING: usize = 12;
const STRING_TYPE: usize = 13;
const SATISFIED_PRECONDITIONS: usize = 14;
const SESSION_GRANTS: usize = 15;
const TOOL_ERROR_COUNTER: usize = 16;
const REFUSED_CALL_COUNTER: usize = 17;
const ADAPTIVE_SAFETY_BAND: usize = 18;
const RUN_METADATA: usize = 19;
const HOST: usize = 20;

mutable_dataclass!(
    PyRunScopedState, "RunScopedState", "protocore.contracts.run_state", (dict, native);
    (RC, rc, set_rc),
    (ROOT_RUN_ID, root_run_id, set_root_run_id),
    (CANCEL_EVENT, cancel_event, set_cancel_event),
    (TOOL_SHARED_STATE_LOCK, tool_shared_state_lock, set_tool_shared_state_lock),
    (RUN_WORK_LEDGER, run_work_ledger, set_run_work_ledger),
    (SUBAGENT_TREE_BUDGET, subagent_tree_budget, set_subagent_tree_budget),
    (SUBAGENT_TREE_PERMIT, subagent_tree_permit, set_subagent_tree_permit),
    (TOOL_CALL_SOFT_CAPS, tool_call_soft_caps, set_tool_call_soft_caps),
    (TOOL_CALL_SOFT_CAP_STATE, tool_call_soft_cap_state, set_tool_call_soft_cap_state),
    (CONSECUTIVE_ERROR, consecutive_error, set_consecutive_error),
    (TRANSPORT_DOWN, transport_down, set_transport_down),
    (TRANSPORT_DOWN_INJECTION_PENDING, transport_down_injection_pending, set_transport_down_injection_pending),
    (STRING_TYPE, string_type, set_string_type),
    (SATISFIED_PRECONDITIONS, satisfied_preconditions, set_satisfied_preconditions),
    (SESSION_GRANTS, session_grants, set_session_grants),
    (TOOL_ERROR_COUNTER, tool_error_counter, set_tool_error_counter),
    (REFUSED_CALL_COUNTER, refused_call_counter, set_refused_call_counter),
    (ADAPTIVE_SAFETY_BAND, adaptive_safety_band, set_adaptive_safety_band),
    (RUN_METADATA, run_metadata, set_run_metadata),
    (HOST, host, set_host),
);

mutable_dataclass!(
    PyConsecutiveErrorStreak, "ConsecutiveErrorStreak", "protocore.contracts.run_state", (dict);
    (0, tool_name, set_tool_name),
    (1, signature, set_signature),
    (2, count, set_count),
);

mutable_dataclass!(
    PySignatureStreak, "SignatureStreak", "protocore.contracts.run_state", (dict);
    (0, signature, set_signature),
    (1, count, set_count),
);

mutable_dataclass!(
    PyToolStreak, "ToolStreak", "protocore.contracts.run_state", (dict);
    (0, tool_name, set_tool_name),
    (1, count, set_count),
);

mutable_dataclass!(
    PyToolCallSoftCapState, "ToolCallSoftCapState", "protocore.contracts.run_state", (dict);
    (0, counts, set_counts),
    (1, warnings, set_warnings),
    (2, lock, set_lock),
);

mutable_dataclass!(
    PyTranscriptOrderedState, "TranscriptOrderedState", "protocore.contracts.run_state", (dict);
    (0, consecutive_error, set_consecutive_error),
    (1, transport_down, set_transport_down),
    (2, transport_down_injection_pending, set_transport_down_injection_pending),
    (3, string_type, set_string_type),
    (4, satisfied_preconditions, set_satisfied_preconditions),
    (5, soft_cap_counts, set_soft_cap_counts),
);

/// `is_none`-aware host value of a field.
fn host_value(value: &Bound<'_, PyAny>) -> Option<HostValue> {
    (!value.is_none()).then(|| HostValue::new(PyHost(Arc::new(value.clone().unbind()))))
}

fn strings(value: &Bound<'_, PyAny>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Ok(items) = value.try_iter() {
        for item in items.flatten() {
            if let Ok(text) = item.extract::<String>() {
                out.insert(text);
            }
        }
    }
    out
}

fn counts(value: &Bound<'_, PyAny>) -> IndexMap<String, i64> {
    let mut out = IndexMap::new();
    if let Ok(dict) = value.cast::<PyDict>() {
        for (key, count) in dict.iter() {
            if let (Ok(key), Ok(count)) = (key.extract::<String>(), count.extract::<i64>()) {
                out.insert(key, count);
            }
        }
    }
    out
}

fn text_of(value: &Bound<'_, PyAny>, name: &str) -> Option<String> {
    getattr_opt(value, name)
        .ok()
        .flatten()
        .and_then(|found| found.extract::<String>().ok())
}

fn count_attr(value: &Bound<'_, PyAny>) -> i64 {
    getattr_opt(value, "count")
        .ok()
        .flatten()
        .and_then(|found| found.extract::<i64>().ok())
        .unwrap_or(0)
}

/// What the class keeps beside its fields: the crate's handle, and the soft
/// cap's counts and warnings as the host's object held them when the two
/// were last in step.
struct NativeSide {
    handle: RunScopedState,
    soft_cap_seen: Arc<LevelLock<Option<SoftCapSeen>>>,
}

impl Default for NativeSide {
    fn default() -> Self {
        Self {
            handle: RunScopedState::default(),
            soft_cap_seen: Arc::new(LevelLock::new(Level::Cell, None)),
        }
    }
}

/// The counts and warnings of a `ToolCallSoftCapState`.
#[derive(Clone, Default, PartialEq)]
struct SoftCapSeen {
    counts: IndexMap<String, i64>,
    warnings: Vec<serde_json::Map<String, serde_json::Value>>,
}

/// The counts and warnings the host's `ToolCallSoftCapState` holds now.
fn host_soft_cap(soft: &Bound<'_, PyAny>) -> PyResult<SoftCapSeen> {
    let counts = getattr_opt(soft, "counts")?
        .map(|found| counts(&found))
        .unwrap_or_default();
    let warnings = match getattr_opt(soft, "warnings")? {
        Some(found) if !found.is_none() => found
            .try_iter()?
            .map(|item| {
                item.and_then(|item| {
                    <serde_json::Map<String, serde_json::Value> as crate::compat::convert::FromHost>::from_host(&item)
                })
            })
            .collect::<PyResult<_>>()?,
        _ => Vec::new(),
    };
    Ok(SoftCapSeen { counts, warnings })
}

/// The crate's handle of `state`, refreshed from the fields (see the module
/// notes). The same `Arc` on every call.
pub(crate) fn native_handle(state: &Bound<'_, PyRunScopedState>) -> PyResult<RunScopedState> {
    let py = state.py();
    let this = state.borrow();
    let get = |index: usize| field(&this.values, py, index);
    let rc = host_value(&get(RC));
    let root_run_id = get(ROOT_RUN_ID).extract::<String>().ok();
    let cancel = get(CANCEL_EVENT);
    let cancel_event = (!cancel.is_none()).then(|| crate::compat::detect::cancel_event(&cancel));
    let lock = host_value(&get(TOOL_SHARED_STATE_LOCK));
    let permit_object = get(SUBAGENT_TREE_PERMIT);
    let permit = host_value(&permit_object);
    // The crate drives the same permit the host's object holds; a permit
    // that is not the native class leaves the crate without one.
    let permit_native = permit_object
        .cast::<crate::bind::leaves::budgets::PySubagentTreePermit>()
        .ok()
        .map(|found| {
            found.get().native()
                as Arc<dyn protocore::contracts::run_state::SubagentTreePermitState>
        });
    let counter = get(TOOL_ERROR_COUNTER);
    let counter =
        (!counter.is_none()).then(|| crate::compat::detect::run_tool_error_counter(&counter));
    let refused = get(REFUSED_CALL_COUNTER);
    let refused =
        (!refused.is_none()).then(|| crate::compat::detect::run_refused_call_counter(&refused));
    let band = get(ADAPTIVE_SAFETY_BAND);
    let band = (!band.is_none()).then(|| {
        Arc::new(HostSafetyBand {
            band: Arc::new(band.unbind()),
        }) as Arc<dyn protocore::contracts::run_state::AdaptiveSafetyBandState>
    });
    let pending = get(TRANSPORT_DOWN_INJECTION_PENDING)
        .is_truthy()
        .unwrap_or(false);
    let caps = counts(&get(TOOL_CALL_SOFT_CAPS));
    let soft = get(TOOL_CALL_SOFT_CAP_STATE);
    let SoftCapSeen {
        counts: soft_counts,
        warnings: soft_warnings,
    } = host_soft_cap(&soft)?;
    let soft_lock_object = getattr_opt(&soft, "lock")?.filter(|found| !found.is_none());
    let soft_lock = soft_lock_object.as_ref().and_then(host_value);
    // The lock the counter would take (`cap_state.lock`, else the run's
    // shared lock), when it has one, and whether it can be awaited
    // (`hasattr(lock, "__aenter__")`, `tool_dispatch.py:366`).
    let soft_lock_unusable = match soft_lock_object
        .clone()
        .or_else(|| Some(get(TOOL_SHARED_STATE_LOCK)).filter(|found| !found.is_none()))
    {
        Some(taken) => !taken.hasattr("__aenter__")?,
        None => false,
    };
    let consecutive = get(CONSECUTIVE_ERROR);
    let consecutive = (!consecutive.is_none()).then(|| ConsecutiveErrorStreak {
        tool_name: text_of(&consecutive, "tool_name"),
        signature: text_of(&consecutive, "signature"),
        count: count_attr(&consecutive),
    });
    let down = get(TRANSPORT_DOWN);
    let down = (!down.is_none()).then(|| SignatureStreak {
        signature: text_of(&down, "signature"),
        count: count_attr(&down),
    });
    let string_type = get(STRING_TYPE);
    let string_type = (!string_type.is_none()).then(|| ToolStreak {
        tool_name: text_of(&string_type, "tool_name"),
        count: count_attr(&string_type),
    });
    let preconditions = strings(&get(SATISFIED_PRECONDITIONS));
    let grants: Vec<HostValue> = match get(SESSION_GRANTS).try_iter() {
        Ok(items) => items
            .flatten()
            .map(|item| HostValue::new(PyHost(Arc::new(item.unbind()))))
            .collect(),
        Err(_) => Vec::new(),
    };
    // `run_metadata`: the operator's envelope, each value the host's object.
    let mut run_metadata = protocore::contracts::tools::MetaMap::new();
    if let Ok(envelope) = get(RUN_METADATA).cast::<PyDict>() {
        for (key, value) in envelope.iter() {
            if let Ok(key) = key.extract::<String>() {
                run_metadata.insert(
                    key,
                    protocore::contracts::tools::MetaValue::Host(HostValue::new(PyHost(Arc::new(
                        value.unbind(),
                    )))),
                );
            }
        }
    }
    let side = this.native(py, NativeSide::default);
    let handle = side.handle.clone();
    let soft_seen = side.soft_cap_seen.clone();
    drop(this);
    pull_allowances(state, &handle)?;
    remember(state)?;
    let weak = Arc::new(PyWeakrefReference::new(state)?.into_any().unbind());
    let sync: Arc<dyn protocore::contracts::run_state::RunStateHostSync> = Arc::new(HostSync {
        state: weak.clone(),
    });
    let host_cap = SoftCapSeen {
        counts: soft_counts,
        warnings: soft_warnings,
    };
    let host_changed_cap = soft_seen.with(|seen| {
        (seen.as_ref() != Some(&host_cap)).then(|| {
            *seen = Some(host_cap.clone());
            host_cap
        })
    });
    let budget_held = !field(&state.borrow().values, state.py(), RECOVERY_BUDGET).is_none();
    let budget: Arc<dyn protocore::contracts::run_state::RecoveryBudgetState> =
        Arc::new(HostRecoveryBudget::new(weak));
    let replaced = handle.with(|data| {
        data.rc = rc;
        data.root_run_id = root_run_id;
        data.cancel_event = cancel_event;
        data.tool_shared_state_lock = lock;
        data.subagent_tree_permit = permit;
        data.subagent_tree_permit_native = permit_native;
        data.tool_error_counter = counter;
        data.refused_call_counter = refused;
        data.adaptive_safety_band = band;
        data.transport_down_injection_pending = pending;
        data.tool_call_soft_caps = caps;
        // The soft cap is taken from the host's object only when the host
        // changed it since the two were last in step: what the crate counted
        // and has not written back yet (a call of the run still running
        // while another reads the state in) is kept.
        if let Some(host_cap) = host_changed_cap {
            data.tool_call_soft_cap_state.counts = host_cap.counts;
            data.tool_call_soft_cap_state.warnings = host_cap.warnings;
        }
        // A lock the host's object holds that can be awaited is the one a
        // minted lock became: nothing is left to mint.
        if soft_lock.is_some() && !soft_lock_unusable {
            data.tool_call_soft_cap_state.lock_minted = false;
        }
        data.tool_call_soft_cap_state.lock = soft_lock;
        data.tool_call_soft_cap_state.lock_unusable = soft_lock_unusable;
        data.consecutive_error = consecutive;
        data.transport_down = down;
        data.string_type = string_type;
        data.satisfied_preconditions = preconditions;
        data.session_grants = grants;
        data.run_metadata = run_metadata;
        if data.host_sync.is_none() {
            data.host_sync = Some(sync);
        }
        // A budget the host's object holds lives there: the handle reaches
        // it on every use and keeps no copy. Without one the budget the
        // crate mints is the handle's own, native.
        if budget_held
            && !data
                .recovery_budget
                .as_ref()
                .is_some_and(|slot| slot.held_by_host())
        {
            data.recovery_budget.replace(budget.clone())
        } else {
            None
        }
    });
    // A call still holding the crate's budget goes where it lives now.
    if let Some(replaced) = replaced {
        replaced.hand_over(budget, false);
    }
    Ok(handle)
}

/// The live Python objects whose handle the crate holds, by weak reference:
/// the way back from a handle to the object a host's tool must be handed
/// (`ctx.run_state is engine.run_state`). Nothing is called under the lock.
fn registry(py: Python<'_>) -> &'static LevelLock<Vec<Py<PyAny>>> {
    static REGISTRY: pyo3::sync::PyOnceLock<LevelLock<Vec<Py<PyAny>>>> =
        pyo3::sync::PyOnceLock::new();
    REGISTRY.get_or_init(py, || LevelLock::new(Level::Cell, Vec::new()))
}

/// The objects of the registry still alive.
fn live<'py>(py: Python<'py>) -> Vec<Bound<'py, PyRunScopedState>> {
    let refs: Vec<Py<PyAny>> =
        registry(py).with(|held| held.iter().map(|r| r.clone_ref(py)).collect());
    refs.iter()
        .filter_map(|r| {
            let weak = r.bind(py).cast::<PyWeakrefReference>().ok()?;
            weak.upgrade()?.cast_into::<PyRunScopedState>().ok()
        })
        .collect()
}

/// The `subagent_tree_budget` object a live run state holds over `budget`,
/// if one does: the object `run_state.subagent_tree_budget` reads, the one
/// a permit over the same budget must name.
pub(crate) fn held_tree_budget<'py>(
    py: Python<'py>,
    budget: &Arc<protocore::runtime::subagent_budget::SubagentTreeBudget>,
) -> Option<Bound<'py, PyAny>> {
    use crate::bind::leaves::PySubagentTreeBudget;
    live(py).into_iter().find_map(|state| {
        let held = field(&state.borrow().values, py, SUBAGENT_TREE_BUDGET);
        held.cast::<PySubagentTreeBudget>()
            .is_ok_and(|object| same_object(&object.get().shared(), budget))
            .then_some(held)
    })
}

/// Put `state` in the registry, once; drop the dead entries.
fn remember(state: &Bound<'_, PyRunScopedState>) -> PyResult<()> {
    let py = state.py();
    let alive = live(py);
    if alive.iter().any(|known| known.is(state)) {
        return Ok(());
    }
    let mut refs: Vec<Py<PyAny>> = alive
        .iter()
        .map(|known| PyWeakrefReference::new(known).map(|r| r.into_any().unbind()))
        .collect::<PyResult<_>>()?;
    refs.push(PyWeakrefReference::new(state)?.into_any().unbind());
    registry(py).with(|held| *held = refs);
    Ok(())
}

/// The handle's way back to its Python object (by weak reference: the
/// object holds the handle).
struct HostSync {
    state: Arc<Py<PyAny>>,
}

impl HostSync {
    /// Run `f` on the live object, on the loop's thread when a drive is
    /// running, else here. Its error is the caller's: a run state the two
    /// sides could not agree on is not run on.
    fn on_state(
        &self,
        cx: &protocore::ports::drive::CallCx,
        f: fn(&Bound<'_, PyRunScopedState>) -> PyResult<()>,
    ) -> Result<(), protocore::ports::PortError> {
        let weak = self.state.clone();
        let run = move |py: Python<'_>| -> PyResult<()> {
            let bound = weak.bind(py).cast::<PyWeakrefReference>()?.clone();
            match bound.upgrade() {
                Some(obj) => match obj.cast_into::<PyRunScopedState>() {
                    Ok(state) => f(&state),
                    Err(_) => Ok(()),
                },
                None => Ok(()),
            }
        };
        match crate::compat::host::drive_of(cx) {
            Some(drive) => drive.inline_blocking(
                move |py| {
                    run(py)?;
                    Ok(py.None())
                },
                |_, _| Ok(()),
            ),
            None => crate::rt::gil::py_try_enter(|py| {
                run(py).map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            })
            .map_err(crate::rt::host_error::HostError::into_port)
            .and_then(|r| r),
        }
    }
}

impl protocore::contracts::run_state::RunStateHostSync for HostSync {
    fn pull(
        &self,
        cx: &protocore::ports::drive::CallCx,
    ) -> Result<(), protocore::ports::PortError> {
        self.on_state(cx, |state| native_handle(state).map(|_| ()))
    }
    fn push(
        &self,
        cx: &protocore::ports::drive::CallCx,
    ) -> Result<(), protocore::ports::PortError> {
        self.on_state(cx, |state| {
            let handle = state
                .borrow()
                .native
                .get(state.py())
                .and_then(|held| held.downcast_ref::<NativeSide>())
                .map(|side| side.handle.clone());
            match handle {
                Some(handle) => {
                    push_native_writes(state, &handle)?;
                    adopt_allowances(state, &handle)
                }
                None => Ok(()),
            }
        })
    }
}

/// `run_state.recovery_budget` as the host reads it. A budget the crate
/// minted and drew from (the handle's native one) becomes the host's object
/// here, at the first read: made from its values, put on the field, and the
/// handle reaches it there from then on - one copy at every moment.
pub(crate) fn budget_object<'py>(
    state: &Bound<'py, PyRunScopedState>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = state.py();
    let held = field(&state.borrow().values, py, RECOVERY_BUDGET);
    if !held.is_none() {
        return Ok(held);
    }
    let handle = state
        .borrow()
        .native
        .get(py)
        .and_then(|found| found.downcast_ref::<NativeSide>())
        .map(|side| side.handle.clone());
    let Some(handle) = handle else {
        return Ok(held);
    };
    let slot = handle.with(|data| data.recovery_budget.clone());
    let Some(slot) = slot.filter(|slot| !slot.held_by_host()) else {
        return Ok(held);
    };
    // The values are read and every later call is sent to the host's
    // object in one step under the budget's own lock: a draw the turn makes
    // meanwhile is either in the values or made on the host's object.
    let host = Arc::new(HostRecoveryBudget::new(Arc::new(
        PyWeakrefReference::new(state)?.into_any().unbind(),
    )));
    let protocore::contracts::run_state::HandOver::Handed(Some(values)) =
        slot.hand_over(host.clone(), true)
    else {
        return Ok(held);
    };
    // Set before any Python runs, so a call that reaches the host's object
    // before the field is written makes it from these values.
    let _ = host.seed.values.set(values);
    handle.with(|data| {
        let host: Arc<dyn protocore::contracts::run_state::RecoveryBudgetState> = host.clone();
        data.recovery_budget = Some(host);
    });
    seeded(state, &host.seed)
}

/// The field, or - while it is still `None` - `RecoveryBudget.from_dict` of
/// `seed` put there. The field is looked at again after the Python call, so
/// whoever wrote it first is what both read.
fn seeded<'py>(state: &Bound<'py, PyRunScopedState>, seed: &Seed) -> PyResult<Bound<'py, PyAny>> {
    let py = state.py();
    let Some(values) = seed.pending() else {
        return Ok(field(&state.borrow().values, py, RECOVERY_BUDGET));
    };
    let raw = crate::types::pydantic::to_py(py, &serde_json::Value::Object(values.to_dict()))?;
    let made = facade_attr(py, RECOVERY, "RecoveryBudget")?.call_method1("from_dict", (raw,))?;
    let mut this = state.borrow_mut();
    seed.used.store(true, std::sync::atomic::Ordering::Release);
    let held = field(&this.values, py, RECOVERY_BUDGET);
    if !held.is_none() {
        return Ok(held);
    }
    this.values[RECOVERY_BUDGET] = made.clone().unbind();
    Ok(made)
}

/// `run_state.recovery_budget = value`: the field, and where the handle
/// reaches the budget - the host's object, or a fresh native budget for
/// `None`.
pub(crate) fn put_budget(
    state: &Bound<'_, PyRunScopedState>,
    value: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = state.py();
    state.borrow_mut().values[RECOVERY_BUDGET] = value.clone().unbind();
    let handle = state
        .borrow()
        .native
        .get(py)
        .and_then(|found| found.downcast_ref::<NativeSide>())
        .map(|side| side.handle.clone());
    if let Some(handle) = handle {
        let slot: Arc<dyn protocore::contracts::run_state::RecoveryBudgetState> = if value.is_none()
        {
            protocore::contracts::run_state::NativeRecoveryBudget::new(None)
        } else {
            Arc::new(HostRecoveryBudget::new(Arc::new(
                PyWeakrefReference::new(state)?.into_any().unbind(),
            )))
        };
        let replaced = handle.with(|data| data.recovery_budget.replace(slot.clone()));
        // A call still holding the crate's budget goes to the new one.
        if let Some(replaced) = replaced.filter(|old| !old.held_by_host()) {
            replaced.hand_over(slot, false);
        }
    }
    Ok(())
}

/// The recovery budget the crate holds is read into its field by the
/// field's getter ([`budget_object`]); `repr`, `==`, pickling and copying
/// read the field after the same read.
impl crate::bind::contracts_core::dataclass::HeldFields for PyRunScopedState {
    fn refresh(slf: &Bound<'_, Self>) -> PyResult<()> {
        budget_object(slf).map(|_| ())
    }
}

#[pymethods]
impl PyRunScopedState {
    #[getter]
    fn recovery_budget<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        budget_object(slf)
    }

    #[setter]
    fn set_recovery_budget(slf: &Bound<'_, Self>, value: Bound<'_, PyAny>) -> PyResult<()> {
        put_budget(slf, &value)
    }
}

/// The recovery budget of a host's run state, where the reference keeps it:
/// the object in `run_state.recovery_budget`. Every operation reads that
/// field and calls the object's own method (`permits()`, `draw(kind)`,
/// `settle()`, `to_dict()`) with the GIL, so the host's object - its live
/// `by_kind` dict, fields of any type, a budget the host put there itself -
/// is the only copy. A field still `None` is minted as the reference's
/// `ensure_recovery_budget(rc)` mints it. Called by the turn only when it
/// recovers, and after the run state's lock is let go.
struct HostRecoveryBudget {
    /// `weakref.ref(run_state)`: the object holds the handle that holds this.
    state: Arc<Py<PyAny>>,
    /// The crate's values this object took the budget over with
    /// ([`budget_object`]).
    seed: Arc<Seed>,
}

/// What a field still `None` is made from once, when the host's object took
/// the budget over from the crate: the first write of the field, by
/// whichever side, uses it up.
#[derive(Default)]
struct Seed {
    values: std::sync::OnceLock<protocore::contracts::recovery::RecoveryBudget>,
    used: std::sync::atomic::AtomicBool,
}

impl Seed {
    fn pending(&self) -> Option<&protocore::contracts::recovery::RecoveryBudget> {
        if self.used.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        self.values.get()
    }
}

impl std::fmt::Debug for HostRecoveryBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostRecoveryBudget")
    }
}

const RECOVERY: &str = "protocore.contracts.recovery";

/// What an operation on a host's recovery budget answers: the host's
/// exception is the error.
type BudgetResult<T> = Result<T, protocore::ports::PortError>;

impl HostRecoveryBudget {
    fn new(state: Arc<Py<PyAny>>) -> Self {
        Self {
            state,
            seed: Arc::default(),
        }
    }

    /// Run `f` on the live state with the GIL: on the drive's own way to the
    /// host when `cx` is a drive's (`inline_blocking`), here otherwise. What
    /// the host's object raises is the error, which the turn lets out as the
    /// reference lets the method's exception out; a state the host already
    /// dropped reads as `gone`.
    fn on_state<R: Send + 'static>(
        &self,
        cx: Option<&protocore::ports::drive::CallCx>,
        gone: R,
        f: impl for<'py> FnOnce(&Bound<'py, PyRunScopedState>) -> PyResult<R> + Send + 'static,
    ) -> Result<R, protocore::ports::PortError> {
        let weak = self.state.clone();
        let run = move |py: Python<'_>| -> PyResult<Option<R>> {
            let bound = weak.bind(py).cast::<PyWeakrefReference>()?.clone();
            match bound.upgrade() {
                Some(obj) => match obj.cast_into::<PyRunScopedState>() {
                    Ok(state) => f(&state).map(Some),
                    Err(_) => Ok(None),
                },
                None => Ok(None),
            }
        };
        Ok(on_host(cx, run)?.flatten().unwrap_or(gone))
    }
}

/// Run `run` with the GIL: on the drive's own way to the host when `cx` is
/// a drive's (`inline_blocking`, on the loop's thread), here otherwise. What
/// it raises is the error; `None` when the drive answered without running it.
fn on_host<R: Send + 'static>(
    cx: Option<&protocore::ports::drive::CallCx>,
    run: impl FnOnce(Python<'_>) -> PyResult<R> + Send + 'static,
) -> Result<Option<R>, protocore::ports::PortError> {
    match cx.and_then(crate::compat::host::drive_of) {
        Some(drive) => {
            let (tx, rx) = std::sync::mpsc::channel();
            drive
                .inline_blocking(
                    move |py| {
                        let _ = tx.send(run(py)?);
                        Ok(py.None())
                    },
                    |_, _| Ok(()),
                )
                .map(|()| rx.try_recv().ok())
        }
        None => crate::rt::gil::py_try_enter(|py| {
            run(py).map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
        })
        .map_err(crate::rt::host_error::HostError::into_port)
        .and_then(|r| r.map(Some)),
    }
}

/// The host's adaptive safety band, the object on `run_state.adaptive_safety_band`.
struct HostSafetyBand {
    band: Arc<Py<PyAny>>,
}

impl std::fmt::Debug for HostSafetyBand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostSafetyBand")
    }
}

impl protocore::contracts::run_state::AdaptiveSafetyBandState for HostSafetyBand {
    fn current(
        &self,
        cx: &protocore::ports::drive::CallCx,
    ) -> Result<i64, protocore::ports::PortError> {
        let band = self.band.clone();
        Ok(on_host(Some(cx), move |py| band_current(band.bind(py)))?.unwrap_or(0))
    }
}

/// `int(band.current())`, an `int` past an `i64` taken as the farthest one
/// of its sign (the loop clamps it either way).
pub(crate) fn band_current(band: &Bound<'_, PyAny>) -> PyResult<i64> {
    let py = band.py();
    let value = py
        .get_type::<pyo3::types::PyInt>()
        .call1((band.call_method0("current")?,))?;
    match value.extract::<i64>() {
        Ok(value) => Ok(value),
        Err(_) if value.gt(0)? => Ok(i64::MAX),
        Err(_) => Ok(i64::MIN),
    }
}

/// `run_state.recovery_budget`, minted with `bounds` when it is `None`.
fn ensured<'py>(
    state: &Bound<'py, PyRunScopedState>,
    bounds: &protocore::contracts::recovery::RecoveryBounds,
    seed: &Seed,
) -> PyResult<Bound<'py, PyAny>> {
    let py = state.py();
    let held = field(&state.borrow().values, py, RECOVERY_BUDGET);
    if !held.is_none() {
        return Ok(held);
    }
    if seed.pending().is_some() {
        return seeded(state, seed);
    }
    let minted = protocore::contracts::recovery::mint_recovery_budget(bounds);
    let kwargs = PyDict::new(py);
    kwargs.set_item("max_attempts", minted.max_attempts)?;
    kwargs.set_item("max_seconds", minted.max_seconds)?;
    let made = facade_attr(py, RECOVERY, "RecoveryBudget")?.call((), Some(&kwargs))?;
    state.borrow_mut().values[RECOVERY_BUDGET] = made.clone().unbind();
    Ok(made)
}

/// `RecoveryKind(kind)`, the value the reference draws with.
fn recovery_kind<'py>(py: Python<'py>, kind: &str) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, RECOVERY, "RecoveryKind")?.call1((kind,))
}

impl protocore::contracts::run_state::RecoveryBudgetState for HostRecoveryBudget {
    fn values(
        &self,
        cx: Option<&protocore::ports::drive::CallCx>,
    ) -> BudgetResult<Option<protocore::contracts::recovery::RecoveryBudget>> {
        let seed = self.seed.clone();
        self.on_state(cx, None, move |state| {
            let py = state.py();
            let held = field(&state.borrow().values, py, RECOVERY_BUDGET);
            if held.is_none() {
                return Ok(seed.pending().cloned());
            }
            let raw: serde_json::Value =
                crate::types::pydantic::depythonize(&held.call_method0("to_dict")?)
                    .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
            Ok(protocore::contracts::recovery::RecoveryBudget::from_dict(
                &raw,
            ))
        })
    }

    fn ensure(
        &self,
        cx: Option<&protocore::ports::drive::CallCx>,
        bounds: &protocore::contracts::recovery::RecoveryBounds,
    ) -> BudgetResult<()> {
        let bounds = *bounds;
        let seed = self.seed.clone();
        self.on_state(cx, (), move |state| {
            ensured(state, &bounds, &seed).map(|_| ())
        })
    }

    fn permits(
        &self,
        cx: Option<&protocore::ports::drive::CallCx>,
        bounds: &protocore::contracts::recovery::RecoveryBounds,
        _: Option<f64>,
    ) -> BudgetResult<bool> {
        let bounds = *bounds;
        let seed = self.seed.clone();
        self.on_state(cx, false, move |state| {
            ensured(state, &bounds, &seed)?
                .call_method0("permits")?
                .is_truthy()
        })
    }

    fn draw(
        &self,
        cx: Option<&protocore::ports::drive::CallCx>,
        bounds: &protocore::contracts::recovery::RecoveryBounds,
        kind: &str,
        _: Option<f64>,
    ) -> BudgetResult<bool> {
        let (bounds, kind) = (*bounds, kind.to_owned());
        let seed = self.seed.clone();
        self.on_state(cx, false, move |state| {
            let kind = recovery_kind(state.py(), &kind)?;
            ensured(state, &bounds, &seed)?
                .call_method1("draw", (kind,))?
                .is_truthy()
        })
    }

    fn settle(
        &self,
        cx: Option<&protocore::ports::drive::CallCx>,
        bounds: &protocore::contracts::recovery::RecoveryBounds,
    ) -> BudgetResult<()> {
        let bounds = *bounds;
        let seed = self.seed.clone();
        self.on_state(cx, (), move |state| {
            ensured(state, &bounds, &seed)?
                .call_method0("settle")
                .map(|_| ())
        })
    }

    fn restore(
        &self,
        cx: Option<&protocore::ports::drive::CallCx>,
        budget: protocore::contracts::recovery::RecoveryBudget,
    ) -> BudgetResult<()> {
        self.seed
            .used
            .store(true, std::sync::atomic::Ordering::Release);
        self.on_state(cx, (), move |state| {
            let py = state.py();
            let raw =
                crate::types::pydantic::to_py(py, &serde_json::Value::Object(budget.to_dict()))
                    .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
            let made =
                facade_attr(py, RECOVERY, "RecoveryBudget")?.call_method1("from_dict", (raw,))?;
            put_budget(state, &made)
        })
    }

    fn clear(&self, cx: Option<&protocore::ports::drive::CallCx>) -> BudgetResult<()> {
        self.seed
            .used
            .store(true, std::sync::atomic::Ordering::Release);
        self.on_state(cx, (), |state| {
            put_budget(state, &state.py().None().into_bound(state.py()))
        })
    }

    fn held_by_host(&self) -> bool {
        true
    }
}

/// Whether two `Arc`s, of any pointee type, point at the same object.
fn same_object<A: ?Sized, B: ?Sized>(a: &Arc<A>, b: &Arc<B>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// The tree's allowances (`run_work_ledger`, `subagent_tree_budget`) from
/// the fields into the handle: the native object's own crate value, so a
/// charge the turn makes is the one the host reads and a snapshot states
/// what the host put there. A field left `None` keeps what the crate
/// minted (`ensure_run_work_ledger`), which is put on the field instead,
/// as the reference's `ensure_*` puts it there. A field holding an object
/// of the host's own type is not read: the handle names it
/// (`foreign_allowance`) and a snapshot refuses.
fn pull_allowances(state: &Bound<'_, PyRunScopedState>, handle: &RunScopedState) -> PyResult<()> {
    use crate::bind::leaves::{PyRunWorkLedger, PySubagentTreeBudget};
    let py = state.py();
    let (ledger, budget) = {
        let this = state.borrow();
        (
            field(&this.values, py, RUN_WORK_LEDGER),
            field(&this.values, py, SUBAGENT_TREE_BUDGET),
        )
    };
    let mut foreign = None;
    // A field the host set to `None` over the allowance it was last seen
    // holding: dropped from the handle too (`RunScopedData::allowances_on_host`).
    handle.with(|d| {
        let seen = std::mem::take(&mut d.allowances_on_host);
        if ledger.is_none()
            && let (Some(held), Some(seen)) = (&d.run_work_ledger, &seen.run_work_ledger)
            && same_object(held, seen)
        {
            d.run_work_ledger = None;
        }
        if budget.is_none()
            && let (Some(held), Some(seen)) = (&d.subagent_tree_budget, &seen.subagent_tree_budget)
            && same_object(held, seen)
        {
            d.subagent_tree_budget = None;
        }
    });
    if let Ok(native) = ledger.cast::<PyRunWorkLedger>() {
        let shared = native.get().shared();
        handle.with(|d| {
            if !d
                .run_work_ledger
                .as_ref()
                .is_some_and(|held| same_object(held, &shared))
            {
                d.run_work_ledger = Some(shared);
            }
        });
    } else if !ledger.is_none() {
        foreign = Some("run_work_ledger");
    }
    if let Ok(native) = budget.cast::<PySubagentTreeBudget>() {
        let shared = native.get().shared();
        handle.with(|d| {
            if !d
                .subagent_tree_budget
                .as_ref()
                .is_some_and(|held| same_object(held, &shared))
            {
                d.subagent_tree_budget = Some(shared);
            }
        });
    } else if !budget.is_none() && foreign.is_none() {
        foreign = Some("subagent_tree_budget");
    }
    handle.with(|d| d.foreign_allowance = foreign);
    adopt_allowances(state, handle)
}

/// The tree's allowances from the handle onto the fields, where the field
/// does not already hold the same object: what the crate minted or a
/// resume restored is what `run_state.run_work_ledger` /
/// `run_state.subagent_tree_budget` read. An allowance the handle does not
/// hold leaves the field alone, and so does a field of the host's own type.
pub(crate) fn adopt_allowances(
    state: &Bound<'_, PyRunScopedState>,
    handle: &RunScopedState,
) -> PyResult<()> {
    use crate::bind::leaves::{PyRunWorkLedger, PySubagentTreeBudget};
    use protocore::runtime::run_work_budget::SharedRunWorkLedger;
    use protocore::runtime::subagent_budget::SubagentTreeBudget;
    let py = state.py();
    let (ledger, budget, foreign) = handle.with(|d| {
        (
            d.run_work_ledger.clone(),
            d.subagent_tree_budget.clone(),
            d.foreign_allowance,
        )
    });
    if foreign.is_some() {
        return Ok(());
    }
    let (held_ledger, held_budget) = {
        let this = state.borrow();
        (
            field(&this.values, py, RUN_WORK_LEDGER),
            field(&this.values, py, SUBAGENT_TREE_BUDGET),
        )
    };
    if let Some(ledger) = ledger {
        let same = held_ledger
            .cast::<PyRunWorkLedger>()
            .is_ok_and(|held| same_object(&held.get().shared(), &ledger));
        if !same
            && let Some(shared) = ledger
                .as_any_arc()
                .and_then(|any| any.downcast::<SharedRunWorkLedger>().ok())
        {
            let object = Py::new(py, PyRunWorkLedger::from_shared(shared))?.into_any();
            state.borrow_mut().values[RUN_WORK_LEDGER] = object;
        }
    }
    if let Some(budget) = budget {
        let same = held_budget
            .cast::<PySubagentTreeBudget>()
            .is_ok_and(|held| same_object(&held.get().shared(), &budget));
        if !same
            && let Some(shared) = budget
                .as_any_arc()
                .and_then(|any| any.downcast::<SubagentTreeBudget>().ok())
        {
            let object = Py::new(py, PySubagentTreeBudget::from_shared(py, shared)?)?.into_any();
            state.borrow_mut().values[SUBAGENT_TREE_BUDGET] = object;
        }
    }
    note_allowances_on_host(state, handle);
    Ok(())
}

/// Remember which of the handle's allowances the host's object now holds
/// (the same native object on the field).
fn note_allowances_on_host(state: &Bound<'_, PyRunScopedState>, handle: &RunScopedState) {
    use crate::bind::leaves::{PyRunWorkLedger, PySubagentTreeBudget};
    let py = state.py();
    let (on_ledger, on_budget) = {
        let this = state.borrow();
        (
            field(&this.values, py, RUN_WORK_LEDGER),
            field(&this.values, py, SUBAGENT_TREE_BUDGET),
        )
    };
    let on_ledger = on_ledger
        .cast::<PyRunWorkLedger>()
        .ok()
        .map(|held| held.get().shared());
    let on_budget = on_budget
        .cast::<PySubagentTreeBudget>()
        .ok()
        .map(|held| held.get().shared());
    handle.with(|d| {
        d.allowances_on_host = protocore::contracts::run_state::AllowancesOnHost {
            run_work_ledger: d
                .run_work_ledger
                .clone()
                .filter(|held| on_ledger.as_ref().is_some_and(|on| same_object(held, on))),
            subagent_tree_budget: d
                .subagent_tree_budget
                .clone()
                .filter(|held| on_budget.as_ref().is_some_and(|on| same_object(held, on))),
        };
    });
}

/// The Python object that holds `handle`, when one is alive.
pub(crate) fn host_state<'py>(
    py: Python<'py>,
    handle: &RunScopedState,
) -> Option<Bound<'py, PyRunScopedState>> {
    live(py).into_iter().find(|state| {
        state
            .borrow()
            .native
            .get(py)
            .and_then(|held| held.downcast_ref::<NativeSide>())
            .is_some_and(|held| held.handle.ptr_eq(handle))
    })
}

/// Write into the fields of `state` what the crate's tool dispatch wrote
/// into its handle: the error streaks, the transport-down signal and the
/// satisfied preconditions. Every field of the handle is named here, so a
/// new one does not build until it is classified.
pub(crate) fn push_native_writes(
    state: &Bound<'_, PyRunScopedState>,
    handle: &RunScopedState,
) -> PyResult<()> {
    let py = state.py();
    let (consecutive, down, pending, string_type, satisfied, soft_cap) = handle.with(|data| {
        let protocore::contracts::run_state::RunScopedData {
            // Held by the host and copied one way (`native_handle`): the
            // constants, the cancel event, the locks, the tree's allowances,
            // the permit, the soft caps, the grants, the counters, the
            // envelope and the host's own bag.
            rc: _,
            root_run_id: _,
            cancel_event: _,
            tool_shared_state_lock: _,
            run_work_ledger: _,
            recovery_budget: _,
            subagent_tree_budget: _,
            subagent_tree_permit: _,
            subagent_tree_permit_native: _,
            tool_call_soft_caps: _,
            session_grants: _,
            tool_error_counter: _,
            refused_call_counter: _,
            adaptive_safety_band: _,
            run_metadata: _,
            host: _,
            host_sync: _,
            // Kept in step by `pull_allowances` / `adopt_allowances`.
            foreign_allowance: _,
            allowances_on_host: _,
            // Written by the crate's dispatcher.
            consecutive_error,
            transport_down,
            transport_down_injection_pending,
            string_type,
            satisfied_preconditions,
            // Counted by the per-tool soft cap of the dispatch.
            tool_call_soft_cap_state,
        } = data;
        (
            consecutive_error.clone(),
            transport_down.clone(),
            *transport_down_injection_pending,
            string_type.clone(),
            satisfied_preconditions.clone(),
            tool_call_soft_cap_state.clone(),
        )
    });
    let module = py.import("protocore.contracts.run_state")?;
    let streak = |class: &str, kwargs: Vec<(&str, Py<PyAny>)>| -> PyResult<Py<PyAny>> {
        let dict = PyDict::new(py);
        for (k, v) in kwargs {
            dict.set_item(k, v)?;
        }
        Ok(module.getattr(class)?.call((), Some(&dict))?.unbind())
    };
    let text = |v: &Option<String>| -> Py<PyAny> {
        match v {
            Some(s) => pyo3::types::PyString::new(py, s).into_any().unbind(),
            None => py.None(),
        }
    };
    let count = |n: i64| -> PyResult<Py<PyAny>> { Ok(n.into_pyobject(py)?.into_any().unbind()) };
    let consecutive = match &consecutive {
        None => py.None(),
        Some(c) => streak(
            "ConsecutiveErrorStreak",
            vec![
                ("tool_name", text(&c.tool_name)),
                ("signature", text(&c.signature)),
                ("count", count(c.count)?),
            ],
        )?,
    };
    let down = match &down {
        None => py.None(),
        Some(d) => streak(
            "SignatureStreak",
            vec![
                ("signature", text(&d.signature)),
                ("count", count(d.count)?),
            ],
        )?,
    };
    let string_type = match &string_type {
        None => py.None(),
        Some(t) => streak(
            "ToolStreak",
            vec![
                ("tool_name", text(&t.tool_name)),
                ("count", count(t.count)?),
            ],
        )?,
    };
    let mut this = state.borrow_mut();
    this.values[CONSECUTIVE_ERROR] = consecutive;
    this.values[TRANSPORT_DOWN] = down;
    this.values[TRANSPORT_DOWN_INJECTION_PENDING] = pyo3::types::PyBool::new(py, pending)
        .to_owned()
        .into_any()
        .unbind();
    this.values[STRING_TYPE] = string_type;
    // The set is changed in place: a holder of it sees the change.
    let held = this.values[SATISFIED_PRECONDITIONS].bind(py).clone();
    drop(this);
    match held.cast::<PySet>() {
        Ok(set) => {
            set.clear();
            for name in &satisfied {
                set.add(name)?;
            }
        }
        Err(_) => {
            let fresh = PySet::new(py, satisfied.iter())?;
            state.borrow_mut().values[SATISFIED_PRECONDITIONS] = fresh.into_any().unbind();
        }
    }
    push_soft_cap_state(state, &soft_cap)
}

/// The soft cap's counts and warnings, written into the host's
/// `ToolCallSoftCapState` in place (a holder of its dict or list sees the
/// change), and the lock the count settled on when the host's was unset.
fn push_soft_cap_state(
    state: &Bound<'_, PyRunScopedState>,
    soft_cap: &protocore::contracts::run_state::ToolCallSoftCapState,
) -> PyResult<()> {
    let py = state.py();
    let held = field(&state.borrow().values, py, TOOL_CALL_SOFT_CAP_STATE);
    if held.is_none() {
        return Ok(());
    }
    let counts = held.getattr("counts")?;
    let unchanged = counts.len()? == soft_cap.counts.len()
        && soft_cap.counts.iter().all(|(name, count)| {
            counts
                .get_item(name)
                .ok()
                .and_then(|v| v.extract::<i64>().ok())
                == Some(*count)
        });
    if !unchanged {
        counts.call_method0("clear")?;
        for (name, count) in &soft_cap.counts {
            counts.set_item(name, count)?;
        }
    }
    let warnings = held.getattr("warnings")?;
    let known = warnings.len()?;
    for warning in soft_cap.warnings.iter().skip(known) {
        warnings.call_method1(
            "append",
            (crate::types::pydantic::json_to_py(
                py,
                &serde_json::Value::Object(warning.clone()),
            )?,),
        )?;
    }
    let host_lock = held.getattr("lock")?;
    if soft_cap.lock_minted {
        // `lock = asyncio.Lock(); cap_state.lock = lock`: the counter had no
        // lock it could take. Made once: a lock that can be awaited is not
        // replaced.
        if host_lock.is_none() || !host_lock.hasattr("__aenter__")? {
            held.setattr("lock", py.import("asyncio")?.getattr("Lock")?.call0()?)?;
        }
    } else if host_lock.is_none()
        && let Some(lock) = soft_cap
            .lock
            .as_ref()
            .and_then(|lock| crate::compat::convert::host_object(py, lock))
    {
        held.setattr("lock", lock)?;
    }
    // The two are in step now: the next read-in keeps the handle's unless
    // the host changes its object in between.
    let now = host_soft_cap(&held)?;
    let seen = state
        .borrow()
        .native
        .get(py)
        .and_then(|found| found.downcast_ref::<NativeSide>())
        .map(|side| side.soft_cap_seen.clone());
    if let Some(seen) = seen {
        seen.with(|slot| *slot = Some(now));
    }
    Ok(())
}

/// `dataclasses.replace(streak)`, or `None`.
#[pyfunction]
fn _copy_streak<'py>(streak: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    if streak.is_none() {
        return Ok(streak.clone());
    }
    streak
        .py()
        .import("dataclasses")?
        .getattr("replace")?
        .call1((streak,))
}

/// Whether `value` is a real non-negative integer count: `bool` is an `int`
/// but not a count.
#[pyfunction]
fn _is_count(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    if value.is_instance_of::<pyo3::types::PyBool>()
        || !value.is_instance_of::<pyo3::types::PyInt>()
    {
        return Ok(false);
    }
    value.ge(0)
}

#[pymethods]
impl PyRunScopedState {
    /// Carry this object through a model by reference, never by value.
    #[classmethod]
    fn __get_pydantic_core_schema__<'py>(
        cls: &Bound<'py, PyType>,
        _source: &Bound<'py, PyAny>,
        _handler: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        cls.py()
            .import("pydantic_core")?
            .getattr("core_schema")?
            .call_method1("is_instance_schema", (cls,))
    }

    /// Return the tree's ledger, minting it here if the run has none.
    fn ensure_run_work_ledger<'py>(
        slf: &Bound<'py, Self>,
        rc: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let held = field(&slf.borrow().values, py, RUN_WORK_LEDGER);
        if held.is_none() {
            let minted = facade_attr(
                py,
                "protocore.runtime.run_work_budget",
                "mint_run_work_ledger",
            )?
            .call1((rc,))?;
            slf.borrow_mut().values[RUN_WORK_LEDGER] = minted.unbind();
        }
        Ok(field(&slf.borrow().values, py, RUN_WORK_LEDGER))
    }

    /// Return the run's recovery budget, minting one with `rc`'s bounds if it has none.
    fn ensure_recovery_budget<'py>(
        slf: &Bound<'py, Self>,
        rc: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let held = budget_object(slf)?;
        if !held.is_none() {
            return Ok(held);
        }
        let minted = facade_attr(py, "protocore.contracts.recovery", "mint_recovery_budget")?
            .call1((rc,))?;
        put_budget(slf, &minted)?;
        Ok(minted)
    }

    /// Return the tree's concurrency budget, minting it at first fan-out.
    fn ensure_subagent_tree_budget<'py>(
        slf: &Bound<'py, Self>,
        cap: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let held = field(&slf.borrow().values, py, SUBAGENT_TREE_BUDGET);
        if held.is_none() {
            let minted = facade_attr(
                py,
                "protocore.runtime.subagent_budget",
                "SubagentTreeBudget",
            )?
            .call1((cap,))?;
            slf.borrow_mut().values[SUBAGENT_TREE_BUDGET] = minted.unbind();
        }
        Ok(field(&slf.borrow().values, py, SUBAGENT_TREE_BUDGET))
    }

    /// Drop the streaks and the one-shot signal that go with them.
    fn clear_run_scoped_streaks(slf: &Bound<'_, Self>) -> PyResult<()> {
        let py = slf.py();
        let lock = field(&slf.borrow().values, py, TOOL_CALL_SOFT_CAP_STATE).getattr("lock")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("lock", lock)?;
        let state = facade_attr(py, MODULE, "ToolCallSoftCapState")?.call((), Some(&kwargs))?;
        let mut this = slf.borrow_mut();
        this.values[CONSECUTIVE_ERROR] = py.None();
        this.values[TRANSPORT_DOWN] = py.None();
        this.values[TRANSPORT_DOWN_INJECTION_PENDING] =
            false.into_pyobject(py)?.to_owned().into_any().unbind();
        this.values[STRING_TYPE] = py.None();
        this.values[TOOL_CALL_SOFT_CAP_STATE] = state.unbind();
        Ok(())
    }

    /// Copy the cells whose meaning is "in the order the model asked".
    fn transcript_state<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let this = slf.borrow();
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "consecutive_error",
            _copy_streak(&field(&this.values, py, CONSECUTIVE_ERROR))?,
        )?;
        kwargs.set_item(
            "transport_down",
            _copy_streak(&field(&this.values, py, TRANSPORT_DOWN))?,
        )?;
        kwargs.set_item(
            "transport_down_injection_pending",
            field(&this.values, py, TRANSPORT_DOWN_INJECTION_PENDING),
        )?;
        kwargs.set_item(
            "string_type",
            _copy_streak(&field(&this.values, py, STRING_TYPE))?,
        )?;
        kwargs.set_item(
            "satisfied_preconditions",
            py.get_type::<PySet>()
                .call1((field(&this.values, py, SATISFIED_PRECONDITIONS),))?,
        )?;
        let soft = field(&this.values, py, TOOL_CALL_SOFT_CAP_STATE).getattr("counts")?;
        kwargs.set_item("soft_cap_counts", py.get_type::<PyDict>().call1((soft,))?)?;
        facade_attr(py, MODULE, "TranscriptOrderedState")?.call((), Some(&kwargs))
    }

    /// Put the cells back the way `transcript_state` found them.
    fn restore_transcript_state(slf: &Bound<'_, Self>, saved: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        let consecutive = _copy_streak(&saved.getattr("consecutive_error")?)?;
        let down = _copy_streak(&saved.getattr("transport_down")?)?;
        let pending = saved.getattr("transport_down_injection_pending")?;
        let string_type = _copy_streak(&saved.getattr("string_type")?)?;
        let satisfied = py
            .get_type::<PySet>()
            .call1((saved.getattr("satisfied_preconditions")?,))?;
        let counts = py
            .get_type::<PyDict>()
            .call1((saved.getattr("soft_cap_counts")?,))?;
        let soft = field(&slf.borrow().values, py, TOOL_CALL_SOFT_CAP_STATE);
        let mut this = slf.borrow_mut();
        this.values[CONSECUTIVE_ERROR] = consecutive.unbind();
        this.values[TRANSPORT_DOWN] = down.unbind();
        this.values[TRANSPORT_DOWN_INJECTION_PENDING] = pending.unbind();
        this.values[STRING_TYPE] = string_type.unbind();
        this.values[SATISFIED_PRECONDITIONS] = satisfied.unbind();
        drop(this);
        soft.setattr("counts", counts)?;
        Ok(())
    }

    /// State the two allowances a resumed run must not be handed afresh.
    fn to_snapshot<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let py = slf.py();
        let this = slf.borrow();
        let out = PyDict::new(py);
        let ledger = field(&this.values, py, RUN_WORK_LEDGER);
        out.set_item(
            "run_work_ledger",
            if ledger.is_none() {
                ledger
            } else {
                ledger.call_method0("to_snapshot")?
            },
        )?;
        let budget = field(&this.values, py, SUBAGENT_TREE_BUDGET);
        if budget.is_none() {
            out.set_item("subagent_tree_budget", py.None())?;
        } else {
            let pair = PyDict::new(py);
            pair.set_item("capacity", budget.getattr("capacity")?)?;
            pair.set_item("in_use", budget.getattr("in_use")?)?;
            out.set_item("subagent_tree_budget", pair)?;
        }
        drop(this);
        let recovery = budget_object(slf)?;
        out.set_item(
            "recovery_budget",
            if recovery.is_none() {
                recovery
            } else {
                recovery.call_method0("to_dict")?
            },
        )?;
        Ok(out)
    }

    /// Restore what `to_snapshot` stated, leaving the rest alone.
    fn apply_snapshot(slf: &Bound<'_, Self>, payload: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        let Ok(payload) = payload.cast::<PyDict>() else {
            return Ok(());
        };
        let ledger_payload = payload.get_item("run_work_ledger")?;
        if let Some(found) = ledger_payload.filter(|found| found.is_instance_of::<PyDict>()) {
            let ledger = facade_attr(py, "protocore.runtime.run_work_budget", "RunWorkLedger")?
                .call_method1("from_snapshot", (found,))?;
            slf.borrow_mut().values[RUN_WORK_LEDGER] = ledger.unbind();
        }
        let recovery = facade_attr(py, "protocore.contracts.recovery", "RecoveryBudget")?
            .call_method1(
                "from_dict",
                (payload
                    .get_item("recovery_budget")?
                    .unwrap_or_else(|| py.None().into_bound(py)),),
            )?;
        if !recovery.is_none() {
            put_budget(slf, &recovery)?;
        }
        if let Some(found) = payload
            .get_item("subagent_tree_budget")?
            .filter(|found| found.is_instance_of::<PyDict>())
        {
            let capacity = found
                .cast::<PyDict>()?
                .get_item("capacity")?
                .unwrap_or_else(|| py.None().into_bound(py));
            let none_held = field(&slf.borrow().values, py, SUBAGENT_TREE_BUDGET).is_none();
            if _is_count(&capacity)? && none_held {
                let int = py.get_type::<pyo3::types::PyInt>().call1((&capacity,))?;
                let budget = facade_attr(
                    py,
                    "protocore.runtime.subagent_budget",
                    "SubagentTreeBudget",
                )?
                .call1((int,))?;
                slf.borrow_mut().values[SUBAGENT_TREE_BUDGET] = budget.unbind();
            }
        }
        Ok(())
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyRunScopedState>()?;
    ns.add_class::<PyConsecutiveErrorStreak>()?;
    ns.add_class::<PySignatureStreak>()?;
    ns.add_class::<PyToolStreak>()?;
    ns.add_class::<PyToolCallSoftCapState>()?;
    ns.add_class::<PyTranscriptOrderedState>()?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_copy_streak, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_is_count, &ns)?)?;
    Ok(())
}
