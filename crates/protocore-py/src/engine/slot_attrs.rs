// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Engine attributes other areas publish over the crate's state.
//!
//! The pin's tests read and write private attributes of the engine
//! (`engine._pending_read_paths`, `engine._terminal_call_forced`, …). On the
//! wheel each such attribute is a *slot*: a getter and a setter over the
//! crate engine's own state (`EngineState` or an `EngineSlots` cell), so a
//! write through the attribute is what the next turn reads, and a re-arm that
//! starts the state over starts the attribute over with it.
//!
//! An area registers its names in its own `register()` with [`register`]:
//!
//! * `engine.name` - found by `QueryEngineCore.__getattr__` before the
//!   pin-member fallback; the getter may raise `AttributeError` for a name
//!   the pin only has once something set it (`hasattr` is then false);
//! * `engine.name = v` - `__setattr__` calls the setter and keeps nothing in
//!   the instance's `__dict__`;
//! * `del engine.name` - the deleter, or `AttributeError` when the slot has
//!   none (state the pin never deletes);
//! * `dir(engine)` - lists every slot whose getter answers.
//!
//! A name registered twice, or one the engine class already defines (a
//! property or method would shadow the slot), is refused at registration:
//! the import of the extension fails, loudly, naming both areas.

use pyo3::exceptions::{PyAttributeError, PyRuntimeError};
use pyo3::prelude::*;

use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::query_engine::QueryEngine;

/// A number the host writes into one of the engine's counters
/// (`engine.turn_count = n`, `engine._tool_call_ledger_seq = n`, …), held to
/// the range a resumed counter is held to
/// (`resume::SNAPSHOT_NUMBER_LIMIT`, `±(2**53 - 1)`).
///
/// The reference stores any Python integer and counts on from it; the
/// native engine counts in `i64`, and a counter within this range can be
/// stepped `2**63 - 2**53` times before an `i64` would overflow. Past it
/// the write is refused with `ValueError` naming the attribute, and nothing
/// changed, instead of a panic at the counter's next step: the engine's
/// `__setattr__`, which holds a value a slot does not take, lets this
/// refusal through ([`take_count_refusal`]).
pub(crate) fn engine_count(name: &str, value: &Bound<'_, PyAny>) -> PyResult<i64> {
    let limit = protocore::runtime::query_engine::resume::SNAPSHOT_NUMBER_LIMIT;
    let refused = || {
        COUNT_REFUSED.with(|r| r.set(true));
        pyo3::exceptions::PyValueError::new_err(format!(
            "engine.{name} = {value} is outside the range a native engine counts from \
             (-{limit}..{limit})"
        ))
    };
    let count: i64 = match value.extract() {
        Ok(count) => count,
        Err(_) if value.is_instance_of::<pyo3::types::PyInt>() => return Err(refused()),
        Err(error) => return Err(error),
    };
    if count.unsigned_abs() > limit.unsigned_abs() {
        return Err(refused());
    }
    Ok(count)
}

std::thread_local! {
    /// Set by [`engine_count`] when it refuses a count past the range.
    static COUNT_REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the last setter that failed on this thread refused a count past
/// the range ([`engine_count`]); the mark is cleared. The engine's
/// `__setattr__` clears it before a setter runs and raises the refusal
/// instead of holding the value.
pub(crate) fn take_count_refusal() -> bool {
    COUNT_REFUSED.with(|r| r.replace(false))
}

/// Reads the attribute off the crate engine.
pub(crate) type SlotGet = fn(&QueryEngine, Python<'_>) -> PyResult<Py<PyAny>>;
/// Writes the attribute into the crate engine.
pub(crate) type SlotSet = fn(&QueryEngine, &Bound<'_, PyAny>) -> PyResult<()>;
/// Deletes the attribute (puts the state back where the pin has no
/// attribute).
pub(crate) type SlotDel = fn(&QueryEngine) -> PyResult<()>;

/// One registered attribute.
#[derive(Clone, Copy)]
pub(crate) struct SlotAttr {
    pub(crate) name: &'static str,
    /// The area that registered it, for the duplicate error.
    pub(crate) area: &'static str,
    pub(crate) get: SlotGet,
    pub(crate) set: SlotSet,
    pub(crate) del: Option<SlotDel>,
}

/// Every slot, in registration order. Written only while the extension
/// loads; read by the engine object's attribute protocol. The lock is held
/// for the copy of one entry, never across a call into Python.
static REGISTRY: LevelLock<Vec<SlotAttr>> = LevelLock::new(Level::Cell, Vec::new());

/// Register `slot`. Refused when another area registered the name, or when
/// the engine class defines it already (it would shadow the slot).
pub(crate) fn register(py: Python<'_>, slot: SlotAttr) -> PyResult<()> {
    let core = py.get_type::<super::core::QueryEngineCore>();
    if core.hasattr(slot.name)? {
        return Err(PyRuntimeError::new_err(format!(
            "engine slot {} of area {}: QueryEngineCore defines {} itself, which would shadow \
             the slot",
            slot.name, slot.area, slot.name
        )));
    }
    let clash = REGISTRY.with(|all| match all.iter().find(|s| s.name == slot.name) {
        Some(existing) => Some(existing.area),
        None => {
            all.push(slot);
            None
        }
    });
    match clash {
        Some(area) => Err(PyRuntimeError::new_err(format!(
            "engine slot {} is registered by area {area} and again by area {}",
            slot.name, slot.area
        ))),
        None => Ok(()),
    }
}

/// The slot named `name`, if one is registered.
pub(crate) fn lookup(name: &str) -> Option<SlotAttr> {
    REGISTRY.with(|all| all.iter().find(|s| s.name == name).copied())
}

/// Every registered slot (for `dir()`).
pub(crate) fn all() -> Vec<SlotAttr> {
    REGISTRY.with(|all| all.clone())
}

/// `del engine.name` of a slot.
pub(crate) fn delete(slot: &SlotAttr, engine: &QueryEngine, class: &str) -> PyResult<()> {
    match slot.del {
        Some(del) => del(engine),
        None => Err(PyAttributeError::new_err(format!(
            "'{class}' object attribute '{}' is the engine's state and cannot be deleted",
            slot.name
        ))),
    }
}

/// The slots of this area: the engine's own state the pin keeps as private
/// attributes.
pub(crate) fn register_own(py: Python<'_>) -> PyResult<()> {
    use pyo3::IntoPyObjectExt;

    /// `engine._terminal_only_active`: the terminal-only finalisation latch,
    /// which the turn lowers at its boundary.
    fn get_terminal_only(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        engine
            .with_state_host(|s| s.terminal_only_active)
            .into_py_any(py)
    }
    fn set_terminal_only(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value: bool = value.extract()?;
        engine.with_state_host(|s| s.terminal_only_active = value);
        Ok(())
    }
    /// `engine._wire_round_seq`: the assistant-message round of the turn
    /// (`begin_wire_round`), never in a snapshot.
    fn get_wire_round(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        engine.with_state_host(|s| s.wire_round_seq).into_py_any(py)
    }
    fn set_wire_round(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = engine_count("_wire_round_seq", value)?;
        engine.with_state_host(|s| s.wire_round_seq = value);
        Ok(())
    }
    /// `engine._block_idx`: the next block index of the round.
    fn get_block_idx(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        engine.with_state_host(|s| s.block_idx).into_py_any(py)
    }
    fn set_block_idx(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = engine_count("_block_idx", value)?;
        engine.with_state_host(|s| s.block_idx = value);
        Ok(())
    }
    /// `engine._tool_call_truncated_recovery_count`: the budget counter of
    /// `TruncatedToolCallRecoveryPolicy` (`query.py:13880`), which
    /// `_reset_per_turn_state` zeroes at `run()` entry
    /// (`query_engine.py:1930`). Not in `_REARM_PRESERVED_ATTRS`, so it is
    /// per-turn state that a re-arm starts over with the rest.
    fn get_truncated_recovery(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        engine
            .with_state_host(|s| s.per_turn.tool_call_truncated_recovery_count)
            .into_py_any(py)
    }
    fn set_truncated_recovery(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = engine_count("_tool_call_truncated_recovery_count", value)?;
        engine.with_state_host(|s| s.per_turn.tool_call_truncated_recovery_count = value);
        Ok(())
    }
    /// `engine._finalize_prose_gate_used` (`query_engine.py:1511`): the
    /// run's one short-answer repair was spent. Read by `AnswerFloorPolicy`
    /// and `_plain_stop_answer_floor_applies`, snapshot-persisted; not in
    /// `_REARM_PRESERVED_ATTRS`, so a re-arm starts it over.
    fn get_prose_gate_used(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        engine
            .with_state_host(|s| s.finalize_prose_gate_used)
            .into_py_any(py)
    }
    fn set_prose_gate_used(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value: bool = value.extract()?;
        engine.with_state_host(|s| s.finalize_prose_gate_used = value);
        Ok(())
    }
    /// `engine._pointer_answer_repair_attempts` (`:1530`): the pointer
    /// refusal's repair turns of the run.
    fn get_pointer_attempts(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        engine
            .with_state_host(|s| s.pointer_answer_repair_attempts)
            .into_py_any(py)
    }
    fn set_pointer_attempts(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = engine_count("_pointer_answer_repair_attempts", value)?;
        engine.with_state_host(|s| s.pointer_answer_repair_attempts = value);
        Ok(())
    }
    /// `engine._pointer_answer_repair_released` (`:1531`): the budget-spent
    /// warning was said.
    fn get_pointer_released(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        engine
            .with_state_host(|s| s.pointer_answer_repair_released)
            .into_py_any(py)
    }
    fn set_pointer_released(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value: bool = value.extract()?;
        engine.with_state_host(|s| s.pointer_answer_repair_released = value);
        Ok(())
    }
    for (name, get, set) in [
        (
            "_finalize_prose_gate_used",
            get_prose_gate_used as SlotGet,
            set_prose_gate_used as SlotSet,
        ),
        (
            "_pointer_answer_repair_attempts",
            get_pointer_attempts,
            set_pointer_attempts,
        ),
        (
            "_pointer_answer_repair_released",
            get_pointer_released,
            set_pointer_released,
        ),
        (
            "_tool_call_truncated_recovery_count",
            get_truncated_recovery,
            set_truncated_recovery,
        ),
        (
            "_terminal_only_active",
            get_terminal_only,
            set_terminal_only,
        ),
        ("_wire_round_seq", get_wire_round, set_wire_round),
        ("_block_idx", get_block_idx, set_block_idx),
    ] {
        register(
            py,
            SlotAttr {
                name,
                area: "engine-surface",
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}

/// A slot the binding's own tests drive, over a real field of the state
/// (`turn_count`, which `engine.turn_count` and the turn read too), in the
/// test build only. A negative count stands for "deleted".
#[cfg(feature = "rt-testing")]
pub(crate) fn register_probe(py: Python<'_>) -> PyResult<()> {
    use pyo3::IntoPyObjectExt;

    fn get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let value = engine.turn_count();
        if value < 0 {
            // The pin's "never set": no attribute.
            return Err(PyAttributeError::new_err("_slot_attr_probe"));
        }
        value.into_py_any(py)
    }
    fn set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value: i64 = value.extract()?;
        engine.with_state_host(|s| s.turn_count = value);
        Ok(())
    }
    fn del(engine: &QueryEngine) -> PyResult<()> {
        engine.with_state_host(|s| s.turn_count = -1);
        Ok(())
    }
    register(
        py,
        SlotAttr {
            name: "_slot_attr_probe",
            area: "engine-surface",
            get,
            set,
            del: Some(del),
        },
    )
}

/// `register` refusing a second registration, for the binding's tests:
/// `_slot_attr_register_twice()` raises the duplicate error.
#[cfg(feature = "rt-testing")]
#[pyfunction]
pub(crate) fn _slot_attr_register_twice(py: Python<'_>) -> PyResult<()> {
    let probe = lookup("_slot_attr_probe")
        .ok_or_else(|| PyRuntimeError::new_err("the probe slot is not registered"))?;
    register(
        py,
        SlotAttr {
            area: "another-area",
            ..probe
        },
    )
}
