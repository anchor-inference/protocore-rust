// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Members of the pin's `QueryEngine` read straight off the crate engine's
//! state and the host's config as it stands now:
//!
//! * `effective_thinking_enabled` (`query_engine.py:4331`),
//!   `effective_subagent_tool_allowlist` (`:2555`), `latest_user_message`
//!   (`:4320`), `prompt_provider` (`:2371`),
//!   `proactive_compaction_suspended` (`:2810`);
//! * `remember_tool_name` / `forget_tool_name` (`:2814-2821`) over the
//!   crate's `_pending_tool_call_names` slot;
//! * `_last_fitted_request_max_tokens` (`:1320`), the engine state's field,
//!   as a slot.

use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;
use pyo3::types::PyFrozenSet;

use protocore::runtime::query_engine::QueryEngine;

use super::core::QueryEngineCore;
use super::slot_attrs::{self, SlotAttr};
use super::state_list::{self, EngineStateList, ListField};
use crate::bind::leaves::facade_attr;

const AREA: &str = "engine-surface";

#[pymethods]
impl QueryEngineCore {
    /// `effective_thinking_enabled`: the reasoning recovery's override,
    /// else the live control's, else `self.config.thinking_enabled` as the
    /// host's config holds it now.
    #[getter]
    fn effective_thinking_enabled(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let engine = slf.get().engine("effective_thinking_enabled")?;
        if let Some(thinking) =
            protocore::runtime::query::recovery::reasoning_recovery(engine).thinking_enabled
        {
            return thinking.into_py_any(py);
        }
        match engine.with_state_host(|s| s.live_thinking_enabled) {
            Some(thinking) => thinking.into_py_any(py),
            None => Ok(slf
                .as_any()
                .getattr("config")?
                .getattr("thinking_enabled")?
                .unbind()),
        }
    }

    /// `effective_subagent_tool_allowlist`: `None` for an agent that
    /// declared nothing, else the declaration with the tool-surface floor,
    /// narrowed by the never-delegated roles.
    #[getter]
    fn effective_subagent_tool_allowlist(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let this = slf.get();
        let engine = this.engine("effective_subagent_tool_allowlist")?;
        // The config as it stands now: a host that changed a field in place
        // (`object.__setattr__(engine.config, ...)`) is read.
        engine.set_config(this.native_config(&slf.as_any().getattr("config")?)?);
        match engine.effective_subagent_tool_allowlist() {
            None => Ok(py.None()),
            Some(names) => Ok(PyFrozenSet::new(py, names)?.into_any().unbind()),
        }
    }

    /// `latest_user_message`: the tail-most user message of the history,
    /// the very object the history holds.
    #[getter]
    fn latest_user_message(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        slf.get().engine("latest_user_message")?;
        let user = facade_attr(py, "protocore.contracts.types", "MessageRole")?.getattr("user")?;
        let history = slf.as_any().getattr("history")?;
        for at in (0..history.len()?).rev() {
            let message = history.get_item(at)?;
            if message.getattr("role")?.is(&user) {
                return Ok(message.unbind());
            }
        }
        Ok(py.None())
    }

    /// `prompt_provider`: the config's provider, or the bundled one when the
    /// config names none.
    #[getter]
    fn prompt_provider(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        slf.get().engine("prompt_provider")?;
        let configured = slf.as_any().getattr("config")?.getattr("prompt_provider")?;
        if !configured.is_none() {
            return Ok(configured.unbind());
        }
        Ok(
            facade_attr(py, "protocore.prompts", "bundled_prompt_provider")?
                .call0()?
                .unbind(),
        )
    }

    /// `proactive_compaction_suspended`: proactive compaction's LLM tiers
    /// are standing down after exhaustion.
    #[getter]
    fn proactive_compaction_suspended(&self) -> PyResult<bool> {
        Ok(self
            .engine("proactive_compaction_suspended")?
            .with_state_host(|s| s.proactive_suspension_gates_left > 0))
    }

    /// `remember_tool_name(tool_call_id, tool_name)`.
    fn remember_tool_name(&self, tool_call_id: &str, tool_name: &str) -> PyResult<()> {
        protocore::runtime::query::stream::remember_tool_name(
            self.engine("remember_tool_name")?,
            tool_call_id,
            tool_name,
        );
        Ok(())
    }

    /// `forget_tool_name(tool_call_id)`.
    fn forget_tool_name(&self, tool_call_id: &str) -> PyResult<()> {
        protocore::runtime::query::stream::forget_tool_name(
            self.engine("forget_tool_name")?,
            tool_call_id,
        );
        Ok(())
    }
}

/// `engine._last_fitted_request_max_tokens`: the wire cap of the request
/// last fitted, `None` before one.
fn get_fitted(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.last_fitted_request_max_tokens)
        .into_py_any(py)
}

fn set_fitted(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: Option<i64> = if value.is_none() {
        None
    } else {
        Some(slot_attrs::engine_count(
            "_last_fitted_request_max_tokens",
            value,
        )?)
    };
    engine.with_state_host(|s| s.last_fitted_request_max_tokens = value);
    Ok(())
}

pub(crate) fn register(py: Python<'_>) -> PyResult<()> {
    // A record `open_intents` holds is the engine's record (`state_list`).
    crate::bind::dispatch::install_record_hooks(state_list::INTENT_HOOKS);
    // A `UsageRow`, `Lane` or `Span` a continuity list holds is the
    // engine's record (`items`).
    state_list::install_record_hooks();
    slot_attrs::register(
        py,
        SlotAttr {
            name: "_last_fitted_request_max_tokens",
            area: AREA,
            get: get_fitted,
            set: set_fitted,
            del: None,
        },
    )
}

impl QueryEngineCore {
    /// The live sequence of the list `field`, one object per engine, kept
    /// in `objects` under `name`.
    fn state_list(&self, py: Python<'_>, name: &str, field: ListField) -> PyResult<Py<PyAny>> {
        // A list the state could not hold is the attribute's value.
        if let Some(held) = self.held_value(py, name)? {
            if super::held::is_deleted(py, held.bind(py)) {
                return Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                    "'QueryEngine' object has no attribute '{name}'"
                )));
            }
            return Ok(held);
        }
        let engine = self.engine_unheld(name)?;
        // A plain list of the host's a queue holds is the attribute's value
        // until the turn assigns the queue afresh.
        if let Some(watch) = self.queue_watch() {
            self.settle_queue(py, &watch, engine, field)?;
            if let Some(held) = self.held_value(py, name)? {
                return Ok(held);
            }
        }
        let objects = self.objects.bind(py);
        if let Some(made) = objects.get_item(name)? {
            // A sequence over a list the turn has since assigned afresh is
            // the old list now; the attribute reads as a new sequence.
            let replaced = match made.cast::<EngineStateList>() {
                Ok(sequence) => sequence.get().settle_replaced(py)?,
                Err(_) => false,
            };
            if !replaced {
                return Ok(made.unbind());
            }
            objects.del_item(name)?;
        }
        let made = Py::new(
            py,
            EngineStateList::new(engine.clone(), field, self.held.clone(), self.cell.clone()),
        )?
        .into_any();
        objects.set_item(name, &made)?;
        Ok(made)
    }

    /// `del engine._steer_queue` and `del engine._follow_up_queue`: the
    /// attribute is gone, as the pin's is (the pin's snapshot and turn then
    /// raise `AttributeError` naming it), until it is assigned again. The
    /// list handed out so far keeps its items and is the engine's no more.
    pub(crate) fn delete_queue(&self, py: Python<'_>, field: ListField) -> PyResult<()> {
        let name = field.name();
        if let Some(held) = self.held_value(py, name)?
            && super::held::is_deleted(py, held.bind(py))
        {
            return Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                "'QueryEngine' object has no attribute '{name}'"
            )));
        }
        let emptied = pyo3::types::PyList::empty(py);
        self.assign_list(py, field, emptied.as_any())?;
        self.hold(py, name, super::held::deleted_marker(py)?.bind(py))
    }

    /// `engine.<list> = value`: the state's list, or `value` held when an
    /// item of it is one the state cannot hold.
    fn assign_list(
        &self,
        py: Python<'_>,
        field: ListField,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let name = field.name();
        // Read before anything here takes a reference to `value`.
        let copied = state_list::copied_on_assignment(field, value)?;
        let engine = self.engine_unheld(name)?;
        let watch = self.queue_watch();
        if let Some(watch) = &watch {
            self.settle_queue(py, watch, engine, field)?;
        }
        // The sequence handed out so far: the attribute's list until now.
        let objects = self.objects.bind(py);
        let current = objects.get_item(name)?;
        if current.as_ref().is_some_and(|c| c.is(value)) {
            // The list assigned back to itself: it stays the attribute's.
            return Ok(());
        }
        let sequence = match current {
            Some(made) => match made.cast_into::<EngineStateList>() {
                Ok(sequence) => Some(sequence),
                // A plain list of the host's the queue held: it keeps its
                // items, and is the engine's no more.
                Err(_) => {
                    if let Some(watch) = &watch {
                        state_list::detach_queue(watch, field);
                    }
                    objects.del_item(name)?;
                    None
                }
            },
            None => None,
        };
        let before = match &sequence {
            Some(sequence) => Some(sequence.get().content(py)?),
            None => None,
        };
        self.unhold(py, name)?;
        let mut attach = false;
        if state_list::assign(engine, field, value)? {
            // The snapshot carries the state's list.
            self.cell.note_record_state(name, false);
            if watch.is_some() && state_list::holds_assigned(field, value) {
                // A plain list assigned to a queue is the queue, as on the
                // pin: the attribute reads it, and what the host puts in it
                // reaches the turn.
                attach = true;
            } else if let Some(copied) = copied {
                copied.warn(py, name)?;
            }
        } else {
            self.hold(py, name, value)?;
        }
        // As the pin's old list, the sequence is the engine's no more: it
        // keeps the items it held, and the attribute reads as a new one.
        if let (Some(sequence), Some(before)) = (sequence, before) {
            sequence.get().let_go(py, before);
            objects.del_item(name)?;
        }
        if attach && let Some(watch) = &watch {
            objects.set_item(name, value)?;
            state_list::attach_queue(watch, engine, field);
        }
        Ok(())
    }
}

/// A getter and setter of the list attribute `$name` over `ListField::$field`.
/// On an object `__init__` did not build (`QueryEngine.__new__(QueryEngine)`)
/// there is no engine state: the attribute is the instance's own, as every
/// attribute of the pin's object is then.
macro_rules! list_attribute {
    ($name:ident, $setter:ident, $field:ident, $doc:literal) => {
        #[pymethods]
        impl QueryEngineCore {
            #[doc = $doc]
            #[getter]
            fn $name(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
                if !slf.get().is_built() {
                    return unbuilt_own(slf.as_any(), stringify!($name));
                }
                slf.get()
                    .state_list(slf.py(), stringify!($name), ListField::$field)
            }

            #[setter($name)]
            fn $setter(slf: &Bound<'_, Self>, value: &Bound<'_, PyAny>) -> PyResult<()> {
                if !slf.get().is_built() {
                    return slf
                        .as_any()
                        .getattr("__dict__")?
                        .set_item(stringify!($name), value);
                }
                // `value` is borrowed all the way from the interpreter's
                // operand: `assign_list` reads its count.
                slf.get().assign_list(slf.py(), ListField::$field, value)
            }
        }
    };
}

/// The instance's own `name` of an object `__init__` did not build.
fn unbuilt_own(object: &Bound<'_, PyAny>, name: &str) -> PyResult<Py<PyAny>> {
    match object.getattr("__dict__")?.get_item(name) {
        Ok(value) => Ok(value.unbind()),
        Err(_) => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
            "'QueryEngine' object has no attribute '{name}'"
        ))),
    }
}

list_attribute!(
    open_intents,
    set_open_intents,
    OpenIntents,
    "`open_intents` (`:1614`): the durable tool intent records, whose items are the engine's records (`state_list::OpenIntents`)."
);
list_attribute!(
    active_rule_paths,
    set_active_rule_paths,
    ActiveRulePaths,
    "`active_rule_paths` (`:1607`): the rule files this run activated."
);
list_attribute!(
    discovered_rules,
    set_discovered_rules,
    DiscoveredRules,
    "`discovered_rules` (`:1608`): the rule files discovered."
);
list_attribute!(
    session_grants,
    set_session_grants,
    SessionGrants,
    "`session_grants` (`:1612`): the permissions the session widened."
);
list_attribute!(
    profile_audit,
    set_profile_audit,
    ProfileAudit,
    "`profile_audit` (`:1613`): the execution-profile changes, as rows."
);
list_attribute!(
    usage_rows,
    set_usage_rows,
    UsageRows,
    "`usage_rows` (`:1615`): the usage ledger's rows."
);
list_attribute!(lanes, set_lanes, Lanes, "`lanes` (`:1616`).");
list_attribute!(
    _steer_queue,
    set_steer_queue,
    SteerQueue,
    "`_steer_queue`: the steering messages queued for the agent, the engine state's live queue."
);
list_attribute!(
    _follow_up_queue,
    set_follow_up_queue,
    FollowUpQueue,
    "`_follow_up_queue`: the follow-ups queued for the agent, the engine state's live queue."
);
list_attribute!(
    spans,
    set_spans,
    Spans,
    "`spans` (`:1617`): the run's telemetry spans."
);
