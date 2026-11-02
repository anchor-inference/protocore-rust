// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::{Arc, Mutex, MutexGuard};

use indexmap::IndexMap;
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyIndexError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PySlice, PyTuple, PyType};
use serde_json::Value;

use protocore::contracts::types::{Message, MessageRole, ToolPrecondition};
use protocore::contracts::verification::VerificationLifecycle;
use protocore::runtime::candidate_delivery::CandidateDeliveryGate;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{
    CompactionSnapshot, EngineState, QueryEngineConfigData, REASONING_EFFORTS, RUN_MODES,
    SnapshotExtras, ToolCallLedgerEntry,
};
use protocore::runtime::usage::TokenUsage;

use crate::compat::{
    dump_value, json_to_py, py_to_value, pydantic_validation_error, register_submodule,
};
use crate::contracts::runtime_constants::{held_snapshot, snapshot_from_py, wrap_snapshot};
use crate::contracts::tool_registry::{held_policy, policy_from_py, wrap_policy};
use crate::contracts::types::{
    message_from_py, message_to_py, message_to_py_with_metadata, tool_precondition_from_py,
    wrap_tool_precondition,
};
use crate::contracts::verification::{
    candidate_bundle_from_py, delivery_from_py, evidence_record_from_py, lifecycle_from_py,
    producer_binding_from_py, wrap_candidate_released_projection, wrap_delivery, wrap_lifecycle,
};
use crate::coroutine::{NativeCoroutine, Settled};
use crate::runtime::candidate_delivery::PyCandidateDeliveryGate;
use crate::runtime::deadline_clock::field_from_py;
use crate::runtime::events::envelope::{turn_event_from_py, turn_event_to_py};
use crate::runtime::usage::{PyTokenUsage, usage_from_py};

const FACADE: &str = "protocore.runtime.query_engine";

fn ve(py: Python<'_>, title: &str, message: &str) -> PyErr {
    pydantic_validation_error(py, title, message)
}

/// Raise the frozen-dataclass error the reference's frozen config raises.
fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(
            cls.call1((format!("cannot assign to field {name:?}"),))?,
        ))
    };
    built().unwrap_or_else(|err| err)
}

fn string_sequence(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<String>> {
    let Some(obj) = obj else {
        return Ok(Vec::new());
    };
    if obj.is_none() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in obj.try_iter()? {
        out.push(item?.extract::<String>()?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// config
// ---------------------------------------------------------------------------

/// The immutable per-conversation config bound at engine construction.
#[pyclass(
    dict,
    frozen,
    subclass,
    name = "QueryEngineConfig",
    module = "protocore.runtime.query_engine"
)]
pub(crate) struct PyQueryEngineConfig {
    inner: QueryEngineConfigData,
    /// The constants and the policy as the objects this config holds them as.
    ///
    /// The reference declares this config as a frozen dataclass, which keeps
    /// what it was handed rather than building a value of its own — so a caller
    /// reads back the object it passed in, and reads back the same one every
    /// time. Both are frozen models, so holding one beside the value read out
    /// of it cannot let the two come apart.
    rc: Py<PyAny>,
    tool_visibility_policy: Py<PyAny>,
    cache_observer: Py<PyAny>,
    pre_terminal_self_verify_trigger: Py<PyAny>,
    pre_dispatch_terminal_verify_trigger: Py<PyAny>,
}

impl PyQueryEngineConfig {
    pub(crate) fn data(&self) -> &QueryEngineConfigData {
        &self.inner
    }

    fn field_run_id(&self) -> String {
        self.inner.run_id.clone()
    }
    fn field_tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    fn field_session_id(&self) -> String {
        self.inner.session_id.clone()
    }
    fn field_model_name(&self) -> String {
        self.inner.model_name.clone()
    }
    fn field_account_id(&self) -> String {
        self.inner.account_id.clone()
    }
    fn field_subagent_id(&self) -> Option<String> {
        self.inner.subagent_id.clone()
    }
    fn field_parent_run_id(&self) -> Option<String> {
        self.inner.parent_run_id.clone()
    }
    fn field_root_run_id(&self) -> String {
        self.inner.root_run_id.clone()
    }
    fn field_run_depth(&self) -> i64 {
        self.inner.run_depth
    }
    fn field_verification_delivery(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        wrap_delivery(py, self.inner.verification_delivery)
    }
    fn field_system_prompt_sections(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(py, &self.inner.system_prompt_sections)?
            .into_any()
            .unbind())
    }
    fn field_tool_visibility_policy(&self, py: Python<'_>) -> Py<PyAny> {
        self.tool_visibility_policy.clone_ref(py)
    }
    fn field_pinned_skill_names(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, &self.inner.pinned_skill_names)?
            .into_any()
            .unbind())
    }
    fn field_rc(&self, py: Python<'_>) -> Py<PyAny> {
        self.rc.clone_ref(py)
    }
    fn field_execution_profile(&self) -> String {
        self.inner.execution_profile.clone()
    }
    fn field_run_mode(&self) -> String {
        self.inner.run_mode.clone()
    }
    fn field_thinking_enabled(&self) -> bool {
        self.inner.thinking_enabled
    }
    fn field_reasoning_effort(&self) -> String {
        self.inner.reasoning_effort.clone()
    }
    fn field_expected_terminal_tool(&self) -> Option<String> {
        self.inner.expected_terminal_tool.clone()
    }
    fn field_cache_observer(&self, py: Python<'_>) -> Py<PyAny> {
        self.cache_observer.clone_ref(py)
    }
    fn field_pre_terminal_self_verify_trigger(&self, py: Python<'_>) -> Py<PyAny> {
        self.pre_terminal_self_verify_trigger.clone_ref(py)
    }
    fn field_pre_dispatch_terminal_verify_trigger(&self, py: Python<'_>) -> Py<PyAny> {
        self.pre_dispatch_terminal_verify_trigger.clone_ref(py)
    }
    fn field_subagent_tool_allowlist(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, &self.inner.subagent_tool_allowlist)?
            .into_any()
            .unbind())
    }
    fn field_tool_preconditions(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .tool_preconditions
            .iter()
            .map(|entry| wrap_tool_precondition(py, entry.clone()))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new(py, items)?.into_any().unbind())
    }
}

#[pymethods]
impl PyQueryEngineConfig {
    /// The fields a caller may rebuild this config from.
    ///
    /// The reference declares the config as a frozen dataclass, and the turn
    /// loop rebuilds one when a run moves to another provider — the endpoint,
    /// the key and the capability flags travel with the provider, so the name
    /// has to move with them. Naming the fields is what lets the standard
    /// replacement do that against an extension type.
    #[classattr]
    fn __dataclass_fields__(py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::runtime::tool_dispatch::dataclass_fields(
            py,
            &[
                "run_id",
                "tenant_id",
                "session_id",
                "model_name",
                "account_id",
                "subagent_id",
                "parent_run_id",
                "root_run_id",
                "run_depth",
                "verification_delivery",
                "system_prompt_sections",
                "tool_visibility_policy",
                "pinned_skill_names",
                "rc",
                "execution_profile",
                "run_mode",
                "thinking_enabled",
                "reasoning_effort",
                "expected_terminal_tool",
                "cache_observer",
                "pre_terminal_self_verify_trigger",
                "pre_dispatch_terminal_verify_trigger",
                "subagent_tool_allowlist",
                "tool_preconditions",
            ],
        )
    }

    #[new]
    #[pyo3(signature = (
        run_id,
        tenant_id,
        session_id,
        model_name,
        account_id=String::new(),
        subagent_id=None,
        parent_run_id=None,
        root_run_id=String::new(),
        run_depth=0,
        verification_delivery=None,
        system_prompt_sections=None,
        tool_visibility_policy=None,
        pinned_skill_names=None,
        rc=None,
        execution_profile="default".to_string(),
        run_mode="direct".to_string(),
        thinking_enabled=false,
        reasoning_effort="low".to_string(),
        expected_terminal_tool=None,
        cache_observer=None,
        pre_terminal_self_verify_trigger=None,
        pre_dispatch_terminal_verify_trigger=None,
        subagent_tool_allowlist=None,
        tool_preconditions=None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        run_id: String,
        tenant_id: String,
        session_id: String,
        model_name: String,
        account_id: String,
        subagent_id: Option<String>,
        parent_run_id: Option<String>,
        root_run_id: String,
        run_depth: i64,
        verification_delivery: Option<Bound<'_, PyAny>>,
        system_prompt_sections: Option<Bound<'_, PyAny>>,
        tool_visibility_policy: Option<Bound<'_, PyAny>>,
        pinned_skill_names: Option<Bound<'_, PyAny>>,
        rc: Option<Bound<'_, PyAny>>,
        execution_profile: String,
        run_mode: String,
        thinking_enabled: bool,
        reasoning_effort: String,
        expected_terminal_tool: Option<String>,
        cache_observer: Option<Py<PyAny>>,
        pre_terminal_self_verify_trigger: Option<Py<PyAny>>,
        pre_dispatch_terminal_verify_trigger: Option<Py<PyAny>>,
        subagent_tool_allowlist: Option<Bound<'_, PyAny>>,
        tool_preconditions: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut preconditions: Vec<ToolPrecondition> = Vec::new();
        if let Some(entries) = &tool_preconditions {
            if !entries.is_none() {
                for item in entries.try_iter()? {
                    preconditions.push(tool_precondition_from_py(&item?)?);
                }
            }
        }
        let policy = match &tool_visibility_policy {
            Some(obj) if !obj.is_none() => policy_from_py(obj)?,
            _ => Default::default(),
        };
        let snapshot = match &rc {
            Some(obj) if !obj.is_none() => snapshot_from_py(obj)?,
            _ => Default::default(),
        };
        let mut inner = QueryEngineConfigData {
            run_id,
            tenant_id,
            session_id,
            model_name,
            account_id,
            subagent_id,
            parent_run_id,
            root_run_id,
            run_depth,
            verification_delivery: delivery_from_py(verification_delivery.as_ref())?,
            system_prompt_sections: string_sequence(system_prompt_sections.as_ref())?,
            tool_visibility_policy: policy,
            pinned_skill_names: string_sequence(pinned_skill_names.as_ref())?,
            rc: snapshot,
            execution_profile,
            run_mode,
            thinking_enabled,
            reasoning_effort,
            expected_terminal_tool,
            subagent_tool_allowlist: string_sequence(subagent_tool_allowlist.as_ref())?,
            tool_preconditions: preconditions,
        };
        inner.validate().map_err(PyValueError::new_err)?;
        Ok(Self {
            rc: held_snapshot(py, rc.as_ref(), &inner.rc)?,
            tool_visibility_policy: held_policy(
                py,
                tool_visibility_policy.as_ref(),
                &inner.tool_visibility_policy,
            )?,
            inner,
            cache_observer: cache_observer.unwrap_or_else(|| py.None()),
            pre_terminal_self_verify_trigger: pre_terminal_self_verify_trigger
                .unwrap_or_else(|| py.None()),
            pre_dispatch_terminal_verify_trigger: pre_dispatch_terminal_verify_trigger
                .unwrap_or_else(|| py.None()),
        })
    }

    /// Read one declared field.
    ///
    /// Served through the fallback rather than as a property on purpose. The
    /// reference declares this config as a frozen dataclass, whose fields are
    /// ordinary instance attributes and whose freezing is a Python-level
    /// refusal — so a caller may reach past it with the standard escape hatch,
    /// and three of the reference's own tests do exactly that to rebind a
    /// running engine's constants. A property is a data descriptor: it would
    /// win the read back from an instance dictionary the hatch had written to,
    /// and the type would refuse the write in the first place. The fallback is
    /// consulted only when the instance holds nothing of that name, so what a
    /// caller wrote is what a caller reads.
    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        match name {
            "run_id" => self.field_run_id().into_py_any(py),
            "tenant_id" => self.field_tenant_id().into_py_any(py),
            "session_id" => self.field_session_id().into_py_any(py),
            "model_name" => self.field_model_name().into_py_any(py),
            "account_id" => self.field_account_id().into_py_any(py),
            "subagent_id" => self.field_subagent_id().into_py_any(py),
            "parent_run_id" => self.field_parent_run_id().into_py_any(py),
            "root_run_id" => self.field_root_run_id().into_py_any(py),
            "run_depth" => self.field_run_depth().into_py_any(py),
            "verification_delivery" => self.field_verification_delivery(py),
            "system_prompt_sections" => self.field_system_prompt_sections(py),
            "tool_visibility_policy" => Ok(self.field_tool_visibility_policy(py)),
            "pinned_skill_names" => self.field_pinned_skill_names(py),
            "rc" => Ok(self.field_rc(py)),
            "execution_profile" => self.field_execution_profile().into_py_any(py),
            "run_mode" => self.field_run_mode().into_py_any(py),
            "thinking_enabled" => self.field_thinking_enabled().into_py_any(py),
            "reasoning_effort" => self.field_reasoning_effort().into_py_any(py),
            "expected_terminal_tool" => self.field_expected_terminal_tool().into_py_any(py),
            "cache_observer" => Ok(self.field_cache_observer(py)),
            "pre_terminal_self_verify_trigger" => {
                Ok(self.field_pre_terminal_self_verify_trigger(py))
            }
            "pre_dispatch_terminal_verify_trigger" => {
                Ok(self.field_pre_dispatch_terminal_verify_trigger(py))
            }
            "subagent_tool_allowlist" => self.field_subagent_tool_allowlist(py),
            "tool_preconditions" => self.field_tool_preconditions(py),
            _ => Err(pyo3::exceptions::PyAttributeError::new_err(
                name.to_string(),
            )),
        }
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        let Ok(other) = other.cast::<Self>() else {
            return false;
        };
        let other = other.get();
        self.inner == other.inner
            && self.cache_observer.is(&other.cache_observer)
            && self
                .pre_terminal_self_verify_trigger
                .is(&other.pre_terminal_self_verify_trigger)
            && self
                .pre_dispatch_terminal_verify_trigger
                .is(&other.pre_dispatch_terminal_verify_trigger)
    }

    fn __repr__(&self) -> String {
        format!(
            "QueryEngineConfig(run_id={:?}, tenant_id={:?}, session_id={:?}, model_name={:?})",
            self.inner.run_id, self.inner.tenant_id, self.inner.session_id, self.inner.model_name
        )
    }
}

// ---------------------------------------------------------------------------
// the conversation
// ---------------------------------------------------------------------------

/// A write-through view of the engine's conversation.
///
/// The messages live in the native state as one contiguous run of typed
/// values, which is what lets a turn walk them without the interpreter. This
/// object is the mutable sequence a host holds: an append here is an append
/// the engine sees, and every message read back out is the native class.
#[pyclass(
    frozen,
    subclass,
    name = "_History",
    module = "protocore.runtime.query_engine"
)]
pub(crate) struct PyHistory {
    shared: Arc<Mutex<EngineState>>,
}

impl PyHistory {
    fn held(&self) -> MutexGuard<'_, EngineState> {
        self.shared.lock().expect("engine state")
    }

    fn resolve(&self, index: isize, len: usize, for_insert: bool) -> PyResult<usize> {
        let len = len as isize;
        let position = if index < 0 { index + len } else { index };
        let upper = if for_insert { len } else { len - 1 };
        if position < 0 || position > upper {
            return Err(PyIndexError::new_err("list index out of range"));
        }
        Ok(position as usize)
    }

    fn read_other(obj: &Bound<'_, PyAny>) -> PyResult<Vec<Message>> {
        let mut out = Vec::new();
        for item in obj.try_iter()? {
            out.push(message_from_py(&item?)?);
        }
        Ok(out)
    }

    /// One message from the transcript, whose metadata writes back into it.
    ///
    /// The conversation is held as one contiguous run of typed values, which is
    /// what lets a turn walk it without the interpreter — so a message read out
    /// of it is a fresh object each time and an edit through it would land
    /// nowhere. The reference's transcript is a list of the very messages the
    /// engine holds, and callers edit a turn's metadata in place through it: a
    /// prior run's marker is stripped off every turn that way. The mapping
    /// handed over here is a live view that writes each change back to the
    /// position it came from, so that edit reaches the transcript.
    fn message_at(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        position: usize,
        message: Message,
    ) -> PyResult<Py<PyAny>> {
        let plain = json_to_py(py, &dump_value(&message.metadata)?)?;
        let live = py
            .import("protocore.runtime.query_engine")?
            .getattr("_LiveMetadata")?
            .call1((plain, slf, position))?;
        message_to_py_with_metadata(py, message, live.cast::<PyDict>()?.clone().unbind())
    }
}

#[pymethods]
impl PyHistory {
    fn __len__(&self) -> usize {
        self.held().history.len()
    }

    fn __bool__(&self) -> bool {
        !self.held().history.is_empty()
    }

    fn __getitem__(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        key: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let own = slf.get();
        if let Ok(slice) = key.cast::<PySlice>() {
            let picked: Vec<(usize, Message)> = {
                let held = own.held();
                let indices = slice.indices(held.history.len() as isize)?;
                // Each position is computed from the start rather than stepped
                // past the last one, which a large step would overflow.
                let mut picked = Vec::new();
                for taken in 0..indices.slicelength as isize {
                    let position = (indices.start + taken * indices.step) as usize;
                    picked.push((position, held.history[position].clone()));
                }
                picked
            };
            let mut items: Vec<Py<PyAny>> = Vec::new();
            for (position, message) in picked {
                items.push(Self::message_at(slf, py, position, message)?);
            }
            return Ok(PyList::new(py, items)?.into_any().unbind());
        }
        let index: isize = key.extract()?;
        let (position, message) = {
            let held = own.held();
            let position = own.resolve(index, held.history.len(), false)?;
            (position, held.history[position].clone())
        };
        Self::message_at(slf, py, position, message)
    }

    fn __setitem__(&self, key: Bound<'_, PyAny>, value: Bound<'_, PyAny>) -> PyResult<()> {
        if let Ok(slice) = key.cast::<PySlice>() {
            let replacement = Self::read_other(&value)?;
            let mut held = self.held();
            let indices = slice.indices(held.history.len() as isize)?;
            if indices.step != 1 {
                return Err(PyValueError::new_err(
                    "history does not support an extended slice assignment",
                ));
            }
            let start = indices.start.max(0) as usize;
            let stop = indices.stop.max(indices.start).max(0) as usize;
            held.history.splice(start..stop, replacement);
            return Ok(());
        }
        let index: isize = key.extract()?;
        let message = message_from_py(&value)?;
        let mut held = self.held();
        let position = self.resolve(index, held.history.len(), false)?;
        held.history[position] = message;
        Ok(())
    }

    fn __delitem__(&self, key: Bound<'_, PyAny>) -> PyResult<()> {
        if let Ok(slice) = key.cast::<PySlice>() {
            let mut held = self.held();
            let indices = slice.indices(held.history.len() as isize)?;
            let positions_taken = 0..indices.slicelength as isize;
            let mut positions: Vec<usize> = positions_taken
                .map(|taken| (indices.start + taken * indices.step) as usize)
                .collect();
            positions.sort_unstable();
            for position in positions.into_iter().rev() {
                held.history.remove(position);
            }
            return Ok(());
        }
        let index: isize = key.extract()?;
        let mut held = self.held();
        let position = self.resolve(index, held.history.len(), false)?;
        held.history.remove(position);
        Ok(())
    }

    fn __iter__(slf: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let picked: Vec<Message> = slf.get().held().history.clone();
        let mut items: Vec<Py<PyAny>> = Vec::new();
        for (position, message) in picked.into_iter().enumerate() {
            items.push(Self::message_at(slf, py, position, message)?);
        }
        Ok(PyList::new(py, items)?
            .into_any()
            .call_method0("__iter__")?
            .unbind())
    }

    fn __reversed__(slf: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let picked: Vec<Message> = slf.get().held().history.clone();
        let mut items: Vec<Py<PyAny>> = Vec::new();
        for (position, message) in picked.into_iter().enumerate().rev() {
            items.push(Self::message_at(slf, py, position, message)?);
        }
        Ok(PyList::new(py, items)?
            .into_any()
            .call_method0("__iter__")?
            .unbind())
    }

    /// Write a live metadata view back onto the message it came from.
    ///
    /// Called by that view whenever it is changed. A position that no longer
    /// names a message — the transcript was rewritten while the view was held —
    /// is a write with nowhere to go, and is dropped rather than moved onto
    /// whatever now sits at that index.
    fn _write_metadata(&self, position: usize, mapping: Bound<'_, PyAny>) -> PyResult<()> {
        let value = py_to_value(&mapping)?;
        let mut held = self.held();
        let Some(message) = held.history.get_mut(position) else {
            return Ok(());
        };
        message.metadata = match value {
            Value::Object(map) => map.into_iter().collect(),
            _ => Default::default(),
        };
        Ok(())
    }

    fn __contains__(&self, value: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(message) = message_from_py(&value) else {
            return Ok(false);
        };
        Ok(self.held().history.contains(&message))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        if let Ok(own) = other.cast::<Self>() {
            return self.held().history == own.get().held().history;
        }
        match Self::read_other(&other) {
            Ok(items) => self.held().history == items,
            Err(_) => false,
        }
    }

    fn __add__(&self, py: Python<'_>, other: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut items: Vec<Py<PyAny>> = self
            .held()
            .history
            .iter()
            .map(|m| message_to_py(py, m.clone()))
            .collect::<PyResult<_>>()?;
        for item in other.try_iter()? {
            items.push(item?.unbind());
        }
        Ok(PyList::new(py, items)?.into_any().unbind())
    }

    fn append(&self, message: Bound<'_, PyAny>) -> PyResult<()> {
        let message = message_from_py(&message)?;
        self.held().history.push(message);
        Ok(())
    }

    fn extend(&self, messages: Bound<'_, PyAny>) -> PyResult<()> {
        let mut read = Self::read_other(&messages)?;
        self.held().history.append(&mut read);
        Ok(())
    }

    fn insert(&self, index: isize, message: Bound<'_, PyAny>) -> PyResult<()> {
        let message = message_from_py(&message)?;
        let mut held = self.held();
        let len = held.history.len() as isize;
        let position = if index < 0 {
            (index + len).max(0)
        } else {
            index.min(len)
        } as usize;
        held.history.insert(position, message);
        Ok(())
    }

    #[pyo3(signature = (index=-1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let mut held = self.held();
        if held.history.is_empty() {
            return Err(PyIndexError::new_err("pop from empty list"));
        }
        let position = self.resolve(index, held.history.len(), false)?;
        message_to_py(py, held.history.remove(position))
    }

    fn remove(&self, message: Bound<'_, PyAny>) -> PyResult<()> {
        let message = message_from_py(&message)?;
        let mut held = self.held();
        match held.history.iter().position(|item| *item == message) {
            Some(position) => {
                held.history.remove(position);
                Ok(())
            }
            None => Err(PyValueError::new_err("list.remove(x): x not in list")),
        }
    }

    fn clear(&self) {
        self.held().history.clear();
    }

    fn copy(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .held()
            .history
            .iter()
            .map(|m| message_to_py(py, m.clone()))
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }

    fn index(&self, message: Bound<'_, PyAny>) -> PyResult<usize> {
        let message = message_from_py(&message)?;
        self.held()
            .history
            .iter()
            .position(|item| *item == message)
            .ok_or_else(|| PyValueError::new_err("x not in list"))
    }

    fn count(&self, message: Bound<'_, PyAny>) -> PyResult<usize> {
        let message = message_from_py(&message)?;
        Ok(self
            .held()
            .history
            .iter()
            .filter(|item| **item == message)
            .count())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let items = self.copy(py)?;
        items.bind(py).repr().map(|r| r.to_string())
    }
}

// ---------------------------------------------------------------------------
// the engine
// ---------------------------------------------------------------------------

/// The loose per-run collections the host reads and writes.
///
/// Each one is the caller's own object, created once and never replaced by the
/// engine, so a host mutation is a mutation the engine sees. The conversation
/// is the exception: it is walked on every turn, so it lives in the native
/// state behind [`PyHistory`].
const EMPTY_LISTS: [&str; 11] = [
    "active_rule_paths",
    "discovered_rules",
    "session_grants",
    "profile_audit",
    "open_intents",
    "usage_rows",
    "lanes",
    "spans",
    "_pending_rules_activated",
    "_skill_loaded_bundles",
    "_pending_read_paths",
];

const EMPTY_LIST_QUEUES: [&str; 3] = [
    "_steer_queue",
    "_follow_up_queue",
    "_longfile_mutation_deltas",
];

const EMPTY_SETS: [&str; 6] = [
    "_mid_chunked_write_paths",
    "_pinned_tool_result_ids",
    "_circuit_broken_tools",
    "_circuit_breaker_notified_tools",
    "_pending_reads_satisfied",
    "_pending_reads_abandoned",
];

const EMPTY_SETS_LONGFILE: [&str; 1] = ["_longfile_truncated_paths"];

const EMPTY_DICTS: [&str; 3] = [
    "_truncation_recovery_prompt_counts",
    "_identical_tool_counts",
    "_longfile_appends_per_path",
];

const NONE_SLOTS: [&str; 5] = [
    "background_pool",
    "compact_checkpoint",
    "typed_hook_registry",
    "_terminal_candidate",
    "_circuit_breaker_streak",
];

/// The snapshot fields whose value is an object the host owns.
const LIVE_SNAPSHOT_KEYS: [&str; 17] = [
    "terminal_candidate",
    "circuit_broken_tools",
    "circuit_breaker_notified_tools",
    "circuit_breaker_streak",
    "pending_read_paths",
    "pending_reads_satisfied",
    "pending_reads_abandoned",
    "longfile_mutation_deltas",
    "longfile_truncated_paths",
    "longfile_appends_per_path",
    "pinned_tool_result_ids",
    "identical_tool_counts",
    "steer_queue",
    "follow_up_queue",
    "open_intents",
    "usage_rows",
    "lanes",
];

/// Everything a re-arm carries into the next turn.
///
/// Inverted on purpose: it names what SURVIVES, and the re-arm rebuilds every
/// other attribute the constructor sets. Naming what resets is the arrangement
/// that fails quietly — a field added and forgotten accumulates across turns,
/// and the agent it eventually strands looks like a model problem hundreds of
/// turns later.
const REARM_PRESERVED_ATTRS: [&str; 33] = [
    "config",
    "llm",
    "provider_chain",
    "compaction_llm",
    "tools",
    "events",
    "hooks",
    "skills",
    "blobs",
    "typed_hook_registry",
    "_tool_shared_state_lock",
    "history",
    "compaction_state",
    "compact_checkpoint",
    "context_manager",
    "last_observed_prompt_tokens",
    "last_heartbeat_ms",
    "_pinned_tool_result_ids",
    "_skill_catalog_block",
    "active_rule_paths",
    "discovered_rules",
    "background_pool",
    "lanes",
    "open_intents",
    "usage_rows",
    "spans",
    "session_grants",
    "profile_audit",
    "_steer_queue",
    "_follow_up_queue",
    "_live_model_name",
    "_live_thinking_enabled",
    "_live_reasoning_effort",
];

/// Everything a re-arm rebuilds.
///
/// The counterpart to the preserved set, and the two together are the whole
/// classification: an attribute the engine constructs that neither list names
/// is an attribute nobody decided the lifetime of. That decision failing loudly
/// is the point — the alternative is a field that accumulates across turns and
/// strands an agent hundreds of turns later, looking for all the world like a
/// model problem.
const REARM_RESET_ATTRS: [&str; 72] = [
    "_block_idx",
    "_candidate_delivery_gate",
    "_circuit_breaker_notified_tools",
    "_circuit_breaker_streak",
    "_circuit_broken_tools",
    "_compaction_attempted_for_current_turn",
    "_consecutive_empty_responses",
    "_current_turn_task",
    "_empty_completion_redrive_count",
    "_finalize_prose_gate_used",
    "_holding_reader_message",
    "_identical_tool_counts",
    "_longfile_active_file_bytes",
    "_longfile_active_file_lines",
    "_longfile_active_path",
    "_longfile_appends_per_path",
    "_longfile_finalized",
    "_longfile_forced_appends",
    "_longfile_forced_finalizes",
    "_longfile_last_mutation_truncated",
    "_longfile_mutation_deltas",
    "_longfile_salvage_seq",
    "_longfile_truncated_paths",
    "_longfile_voluntary_seal_used",
    "_loop_guard_nudge_count",
    "_max_output_recovery_count",
    "_mid_chunked_write_paths",
    "_pending_approval_tool_call_id",
    "_pending_public_message_start",
    "_pending_public_reader_turn_events",
    "_pending_read_paths",
    "_pending_reads_abandoned",
    "_pending_reads_forced_attempts",
    "_pending_reads_satisfied",
    "_pending_rules_activated",
    "_pending_tool_call_names",
    "_pointer_answer_repair_attempts",
    "_pointer_answer_repair_released",
    "_post_tool_empty_nudge_count",
    "_pre_dispatch_terminal_verify_used",
    "_pre_terminal_self_verify_used",
    "_provider_chain_advances",
    "_run_delegated",
    "_run_settled_emitted",
    "_run_started_epoch",
    "_run_started_monotonic",
    "_self_verify_extra_turns_used",
    "_skill_loaded_bundles",
    "_soft_stop_cause",
    "_soft_stop_stage",
    "_stop_requested",
    "_terminal_backstop_turn_active",
    "_terminal_candidate",
    "_terminal_candidate_reveto_used",
    "_terminal_only_active",
    "_tool_call_ledger",
    "_tool_call_ledger_seq",
    "_tool_call_ledger_truncated",
    "_tool_call_truncated_recovery_count",
    "_tool_precondition_attempts",
    "_tool_precondition_calls",
    "_tool_precondition_index",
    "_tool_precondition_last_error",
    "_transient_stream_retry_count",
    "_truncation_recovery_prompt_counts",
    "_turns_since_last_byte_adding_mutation",
    "_verification_lifecycle",
    "_wire_round_seq",
    "skip_terminal_hooks",
    "state",
    "total_usage",
    "turn_count",
];

/// The readers that compute rather than hold.
///
/// Named so the inventory can tell them from state: each answers from the
/// configuration and from state that IS classified, so none has a lifetime of
/// its own to decide. A new one has to be named here, which is the same
/// deliberate decision the classification asks for everywhere else.
const REARM_DERIVED_READERS: [&str; 12] = [
    "effective_model_name",
    "effective_reasoning_effort",
    "effective_subagent_tool_allowlist",
    "effective_thinking_enabled",
    "effective_tool_policy",
    "has_final_answer",
    "is_terminal",
    "latest_user_message",
    "stop_requested",
    "tool_call_ledger",
    "tool_call_ledger_truncated",
    "verification_lifecycle",
];

/// Attributes attached to an engine AFTER construction, dropped on a re-arm.
const REARM_ATTACHED_DROPPED: [&str; 2] =
    ["_tool_dispatcher", "_outbound_system_normalized_warned"];

/// Attributes attached after construction that the host owns and keeps.
const REARM_ATTACHED_KEPT: [&str; 1] = ["_helpers"];

/// One instance per active run.
///
/// Lifetime: created when the host consumes an admission, lives across every
/// turn of that run, and is destroyed at the terminal phase. Any host process
/// can resume it from a snapshot after another crashes.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "QueryEngine",
    module = "protocore.runtime.query_engine"
)]
pub(crate) struct PyQueryEngine {
    shared: Arc<Mutex<EngineState>>,
    config: Mutex<Py<PyQueryEngineConfig>>,
    history: Py<PyAny>,
    slots: Mutex<IndexMap<&'static str, Py<PyAny>>>,
}

impl PyQueryEngine {
    fn held(&self) -> MutexGuard<'_, EngineState> {
        self.shared.lock().expect("engine state")
    }

    fn slot(&self, py: Python<'_>, key: &str) -> Py<PyAny> {
        self.slots
            .lock()
            .expect("engine slots")
            .get(key)
            .map(|value| value.clone_ref(py))
            .unwrap_or_else(|| py.None())
    }

    fn set_slot(&self, key: &'static str, value: Py<PyAny>) {
        self.slots.lock().expect("engine slots").insert(key, value);
    }

    /// The configuration this run reads, with anything written past the
    /// freezing applied on top.
    ///
    /// The reference's config is a frozen dataclass, so the standard escape
    /// hatch writes straight into the instance dictionary and every later read
    /// sees it — which is how a caller rebinds a running engine's constants or
    /// its execution profile. A native record would not notice, so the
    /// dictionary is consulted here: empty on every ordinary turn, which costs
    /// one length check, and applied field by field when it is not.
    fn config_data(&self, py: Python<'_>) -> QueryEngineConfigData {
        let held = self.config.lock().expect("engine config");
        let bound = held.bind(py);
        let base = bound.get().data().clone();
        let Ok(overrides) = bound.as_any().getattr("__dict__") else {
            return base;
        };
        let Ok(overrides) = overrides.cast::<PyDict>() else {
            return base;
        };
        if overrides.is_empty() {
            return base;
        }
        // Rebuilt through the class's own constructor rather than patched
        // field by field: what the hatch wrote is read back by ordinary
        // attribute access, and the constructor is the one place that knows
        // how to turn each of those values into the record.
        let rebuilt = (|| -> PyResult<QueryEngineConfigData> {
            let cls = bound.as_any().get_type();
            let kwargs = PyDict::new(py);
            for name in cls.getattr("__dataclass_fields__")?.try_iter()? {
                let name: String = name?.extract()?;
                kwargs.set_item(&name, bound.as_any().getattr(name.as_str())?)?;
            }
            let fresh = cls.call((), Some(&kwargs))?;
            Ok(fresh.cast::<PyQueryEngineConfig>()?.get().data().clone())
        })();
        // A stray attribute nobody declared, or one holding something the
        // record cannot be built from, leaves the run on the configuration it
        // already had rather than failing the turn.
        rebuilt.unwrap_or(base)
    }

    /// Build the per-run collections a fresh engine starts with.
    fn fresh_slots(py: Python<'_>) -> PyResult<IndexMap<&'static str, Py<PyAny>>> {
        let asyncio = py.import("asyncio")?;
        let mut slots: IndexMap<&'static str, Py<PyAny>> = IndexMap::new();
        for key in EMPTY_LISTS.iter().chain(EMPTY_LIST_QUEUES.iter()) {
            slots.insert(key, PyList::empty(py).into_any().unbind());
        }
        for key in EMPTY_SETS.iter().chain(EMPTY_SETS_LONGFILE.iter()) {
            slots.insert(key, pyo3::types::PySet::empty(py)?.into_any().unbind());
        }
        for key in EMPTY_DICTS {
            slots.insert(key, PyDict::new(py).into_any().unbind());
        }
        for key in NONE_SLOTS {
            slots.insert(key, py.None());
        }
        slots.insert(
            "_stop_requested",
            asyncio.getattr("Event")?.call0()?.unbind(),
        );
        slots.insert(
            "_tool_shared_state_lock",
            asyncio.getattr("Lock")?.call0()?.unbind(),
        );
        slots.insert("_current_turn_task", py.None());
        Ok(slots)
    }

    /// The values a snapshot writes for the collections the host owns.
    fn snapshot_containers(&self, py: Python<'_>) -> PyResult<IndexMap<String, Py<PyAny>>> {
        let sorted = |key: &str| -> PyResult<Py<PyAny>> {
            let items = PyList::empty(py);
            for item in self.slot(py, key).bind(py).try_iter()? {
                items.append(item?)?;
            }
            items.call_method0("sort")?;
            Ok(items.into_any().unbind())
        };
        let listed = |key: &str| -> PyResult<Py<PyAny>> {
            let items = PyList::empty(py);
            for item in self.slot(py, key).bind(py).try_iter()? {
                items.append(item?)?;
            }
            Ok(items.into_any().unbind())
        };
        let mapped = |key: &str| -> PyResult<Py<PyAny>> {
            let out = PyDict::new(py);
            let held = self.slot(py, key);
            let bound = held.bind(py);
            if let Ok(existing) = bound.cast::<PyDict>() {
                for (name, value) in existing.iter() {
                    out.set_item(name, value)?;
                }
            }
            Ok(out.into_any().unbind())
        };
        // A record the caller owns is written as its own dump when it offers
        // one, and passed through untouched when it does not.
        let dumped = |key: &str| -> PyResult<Py<PyAny>> {
            let items = PyList::empty(py);
            for item in self.slot(py, key).bind(py).try_iter()? {
                let item = item?;
                if item.hasattr("to_dict")? {
                    items.append(item.call_method0("to_dict")?)?;
                } else {
                    items.append(item)?;
                }
            }
            Ok(items.into_any().unbind())
        };
        let mut out: IndexMap<String, Py<PyAny>> = IndexMap::new();
        out.insert(
            "terminal_candidate".into(),
            self.slot(py, "_terminal_candidate"),
        );
        out.insert(
            "circuit_broken_tools".into(),
            sorted("_circuit_broken_tools")?,
        );
        out.insert(
            "circuit_breaker_notified_tools".into(),
            sorted("_circuit_breaker_notified_tools")?,
        );
        out.insert(
            "circuit_breaker_streak".into(),
            self.slot(py, "_circuit_breaker_streak"),
        );
        out.insert("pending_read_paths".into(), listed("_pending_read_paths")?);
        out.insert(
            "pending_reads_satisfied".into(),
            sorted("_pending_reads_satisfied")?,
        );
        out.insert(
            "pending_reads_abandoned".into(),
            sorted("_pending_reads_abandoned")?,
        );
        out.insert(
            "longfile_mutation_deltas".into(),
            listed("_longfile_mutation_deltas")?,
        );
        out.insert(
            "longfile_truncated_paths".into(),
            sorted("_longfile_truncated_paths")?,
        );
        out.insert(
            "longfile_appends_per_path".into(),
            mapped("_longfile_appends_per_path")?,
        );
        out.insert(
            "pinned_tool_result_ids".into(),
            sorted("_pinned_tool_result_ids")?,
        );
        out.insert(
            "identical_tool_counts".into(),
            mapped("_identical_tool_counts")?,
        );
        out.insert("steer_queue".into(), listed("_steer_queue")?);
        out.insert("follow_up_queue".into(), listed("_follow_up_queue")?);
        out.insert("open_intents".into(), dumped("open_intents")?);
        out.insert("usage_rows".into(), dumped("usage_rows")?);
        out.insert("lanes".into(), dumped("lanes")?);
        Ok(out)
    }

    /// The compaction fields a snapshot carries, read off the live state.
    fn compaction_snapshot(&self, py: Python<'_>) -> PyResult<CompactionSnapshot> {
        let held = self.slot(py, "compaction_state");
        let bound = held.bind(py);
        if bound.is_none() {
            return Ok(CompactionSnapshot::default());
        }
        let mut summarised = Vec::new();
        for item in bound.getattr("summarised_turn_ids")?.try_iter()? {
            summarised.push(item?.extract::<String>()?);
        }
        let mut blob_refs = Vec::new();
        for item in bound.getattr("blob_refs_created")?.try_iter()? {
            blob_refs.push(item?.extract::<String>()?);
        }
        Ok(CompactionSnapshot {
            retry_count: bound.getattr("retry_count")?.extract()?,
            summarised_turn_ids: summarised,
            blob_refs_created: blob_refs,
        })
    }

    fn monotonic(py: Python<'_>) -> PyResult<f64> {
        py.import("time")?.getattr("monotonic")?.call0()?.extract()
    }

    fn wall(py: Python<'_>) -> PyResult<f64> {
        py.import("time")?.getattr("time")?.call0()?.extract()
    }

    /// Replace a live set's contents without replacing the object.
    fn refill_set(&self, py: Python<'_>, key: &str, items: &[String]) -> PyResult<()> {
        let held = self.slot(py, key);
        let bound = held.bind(py);
        bound.call_method0("clear")?;
        for item in items {
            bound.call_method1("add", (item,))?;
        }
        Ok(())
    }

    /// Replace a live list's contents without replacing the object.
    fn refill_list(&self, py: Python<'_>, key: &str, items: Vec<Py<PyAny>>) -> PyResult<()> {
        let held = self.slot(py, key);
        let bound = held.bind(py);
        bound.call_method0("clear")?;
        for item in items {
            bound.call_method1("append", (item,))?;
        }
        Ok(())
    }

    /// Replace a live map's contents without replacing the object.
    fn refill_map(&self, py: Python<'_>, key: &str, items: &IndexMap<String, i64>) -> PyResult<()> {
        let held = self.slot(py, key);
        let bound = held.bind(py);
        bound.call_method0("clear")?;
        for (name, value) in items {
            bound.set_item(name, value)?;
        }
        Ok(())
    }
}

#[pymethods]
impl PyQueryEngine {
    /// Build an engine over its collaborators.
    ///
    /// Every one of them is stated as optional so that an engine can be built
    /// without any. The reference is a plain class: constructing one takes no
    /// arguments and its initialiser is what asks for the collaborators, so a
    /// caller may ask for an uninitialised engine and put state on it by hand —
    /// which is what a caller does to exercise one of the lists an engine keeps
    /// without standing up a provider, a registry and a store to reach it.
    ///
    /// Such an engine carries the state a fresh engine carries and a
    /// placeholder configuration; asking it to run a turn reaches for a
    /// provider that is not there.
    #[new]
    #[pyo3(signature = (
        *,
        config=None,
        llm_provider=None,
        tool_registry=None,
        event_stream=None,
        hook_manager=None,
        skill_store=None,
        blob_store=None,
        compaction_provider=None,
        provider_chain=None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        config: Option<Py<PyQueryEngineConfig>>,
        llm_provider: Option<Py<PyAny>>,
        tool_registry: Option<Py<PyAny>>,
        event_stream: Option<Py<PyAny>>,
        hook_manager: Option<Py<PyAny>>,
        skill_store: Option<Py<PyAny>>,
        blob_store: Option<Py<PyAny>>,
        compaction_provider: Option<Py<PyAny>>,
        provider_chain: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let config = match config {
            Some(config) => config,
            None => Py::new(
                py,
                PyQueryEngineConfig {
                    rc: wrap_snapshot(py, QueryEngineConfigData::default().rc)?,
                    tool_visibility_policy: wrap_policy(
                        py,
                        QueryEngineConfigData::default().tool_visibility_policy,
                    )?,
                    inner: QueryEngineConfigData::default(),
                    cache_observer: py.None(),
                    pre_terminal_self_verify_trigger: py.None(),
                    pre_dispatch_terminal_verify_trigger: py.None(),
                },
            )?,
        };
        let llm_provider = llm_provider.unwrap_or_else(|| py.None());
        let tool_registry = tool_registry.unwrap_or_else(|| py.None());
        let event_stream = event_stream.unwrap_or_else(|| py.None());
        let hook_manager = hook_manager.unwrap_or_else(|| py.None());
        let skill_store = skill_store.unwrap_or_else(|| py.None());
        let blob_store = blob_store.unwrap_or_else(|| py.None());
        let data = config.bind(py).get().data().clone();
        let state = EngineState::new(&data).map_err(PyValueError::new_err)?;
        let shared = Arc::new(Mutex::new(state));
        let history = Py::new(
            py,
            PyHistory {
                shared: Arc::clone(&shared),
            },
        )?
        .into_any();
        let mut slots = Self::fresh_slots(py)?;
        // The consumer's remaining model preferences. `None` — every caller
        // that configured no priority list — means a runtime failure has
        // nowhere to go and the loop keeps its existing recovery untouched.
        let compaction_llm = match compaction_provider {
            Some(provider) if !provider.bind(py).is_none() => provider,
            _ => llm_provider.clone_ref(py),
        };
        slots.insert("llm", llm_provider);
        slots.insert(
            "provider_chain",
            provider_chain.unwrap_or_else(|| py.None()),
        );
        slots.insert("compaction_llm", compaction_llm.clone_ref(py));
        slots.insert("tools", tool_registry);
        slots.insert("events", event_stream);
        slots.insert("hooks", hook_manager);
        slots.insert("skills", skill_store);
        slots.insert("blobs", blob_store.clone_ref(py));
        slots.insert(
            "total_usage",
            PyTokenUsage::wrap(py, TokenUsage::default())?.into_any(),
        );
        slots.insert(
            "compaction_state",
            py.import("protocore.runtime.context.compaction")?
                .getattr("CompactionState")?
                .call0()?
                .unbind(),
        );
        // Rebuilt on each turn for fresh constants.
        let manager_kwargs = PyDict::new(py);
        manager_kwargs.set_item("rc", config.bind(py).get().field_rc(py))?;
        manager_kwargs.set_item("blob_store", blob_store)?;
        manager_kwargs.set_item("compaction_llm", compaction_llm)?;
        slots.insert(
            "context_manager",
            py.import("protocore.runtime.context.manager")?
                .getattr("ContextManager")?
                .call((), Some(&manager_kwargs))?
                .unbind(),
        );
        Ok(Self {
            shared,
            config: Mutex::new(config),
            history,
            slots: Mutex::new(slots),
        })
    }

    /// Everything a re-arm carries into the next turn.
    #[classattr]
    fn _REARM_PRESERVED_ATTRS(py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, REARM_PRESERVED_ATTRS)?
            .into_any()
            .unbind())
    }

    /// Everything a re-arm rebuilds.
    #[classattr]
    fn _REARM_RESET_ATTRS(py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, REARM_RESET_ATTRS)?.into_any().unbind())
    }

    /// The readers that compute rather than hold, and so classify nothing.
    #[classattr]
    fn _REARM_DERIVED_READERS(py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, REARM_DERIVED_READERS)?
            .into_any()
            .unbind())
    }

    /// The per-run collections the engine builds for itself.
    ///
    /// Read from the tables the constructor actually builds from, so a slot
    /// added without a lifetime shows up here and fails the classification
    /// rather than accumulating quietly.
    #[classattr]
    fn _REARM_SLOT_ATTRS(py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut names: Vec<&str> = Vec::new();
        names.extend(EMPTY_LISTS);
        names.extend(EMPTY_LIST_QUEUES);
        names.extend(EMPTY_SETS);
        names.extend(EMPTY_SETS_LONGFILE);
        names.extend(EMPTY_DICTS);
        names.extend(NONE_SLOTS);
        names.extend([
            "_stop_requested",
            "_tool_shared_state_lock",
            "_current_turn_task",
        ]);
        Ok(PyFrozenSet::new(py, names)?.into_any().unbind())
    }

    /// Attached after construction and rebuilt on next use, so a re-arm drops it.
    #[classattr]
    fn _REARM_ATTACHED_DROPPED(py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, REARM_ATTACHED_DROPPED)?
            .into_any()
            .unbind())
    }

    /// Attached after construction and owned by the host, so a re-arm keeps it.
    #[classattr]
    fn _REARM_ATTACHED_KEPT(py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, REARM_ATTACHED_KEPT)?
            .into_any()
            .unbind())
    }

    #[getter]
    fn config(&self, py: Python<'_>) -> Py<PyAny> {
        self.config
            .lock()
            .expect("engine config")
            .clone_ref(py)
            .into_any()
    }

    #[setter(config)]
    fn put_config(&self, value: Py<PyQueryEngineConfig>) {
        *self.config.lock().expect("engine config") = value;
    }

    /// The conversation, as a write-through mutable sequence of messages.
    #[getter]
    fn history(&self, py: Python<'_>) -> Py<PyAny> {
        self.history.clone_ref(py)
    }

    #[setter(history)]
    fn put_history(&self, messages: Bound<'_, PyAny>) -> PyResult<()> {
        let mut read = Vec::new();
        for item in messages.try_iter()? {
            read.push(message_from_py(&item?)?);
        }
        self.held().history = read;
        Ok(())
    }

    #[getter]
    fn state(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        loop_state_member(py, self.held().state)
    }

    #[setter(state)]
    fn put_state(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.held().state = loop_state_from_py(&value)?;
        Ok(())
    }

    #[getter(_verification_lifecycle)]
    fn get_verification_lifecycle_attr(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        wrap_lifecycle(py, self.held().verification_lifecycle.clone())
    }

    #[setter(_verification_lifecycle)]
    fn put_verification_lifecycle_attr(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.held().verification_lifecycle = lifecycle_from_py(&value)?;
        Ok(())
    }

    /// The immutable optional verification runtime state.
    #[getter]
    fn verification_lifecycle(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        wrap_lifecycle(py, self.held().verification_lifecycle.clone())
    }

    #[getter(_candidate_delivery_gate)]
    fn get_candidate_delivery_gate(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(
            PyCandidateDeliveryGate::wrap(py, self.held().candidate_delivery_gate.clone())?
                .into_any(),
        )
    }

    #[setter(_candidate_delivery_gate)]
    fn put_candidate_delivery_gate(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        let gate = CandidateDeliveryGate {
            delivery: delivery_from_py(Some(&value.getattr("delivery")?))?,
            expected_run_id: value.getattr("expected_run_id")?.extract()?,
            expected_root_run_id: value.getattr("expected_root_run_id")?.extract()?,
        };
        self.held().candidate_delivery_gate = gate;
        Ok(())
    }

    #[getter(_pending_public_message_start)]
    fn get_pending_public_message_start(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.held().pending_public_message_start.clone() {
            None => Ok(py.None()),
            Some(event) => turn_event_to_py(py, event),
        }
    }

    #[setter(_pending_public_message_start)]
    fn put_pending_public_message_start(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.held().pending_public_message_start = if value.is_none() {
            None
        } else {
            Some(turn_event_from_py(&value)?)
        };
        Ok(())
    }

    #[getter(_pending_public_reader_turn_events)]
    fn get_pending_public_reader_turn_events(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .held()
            .pending_public_reader_turn_events
            .iter()
            .map(|event| turn_event_to_py(py, event.clone()))
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }

    #[setter(_pending_public_reader_turn_events)]
    fn put_pending_public_reader_turn_events(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        let mut read = Vec::new();
        for item in value.try_iter()? {
            read.push(turn_event_from_py(&item?)?);
        }
        self.held().pending_public_reader_turn_events = read;
        Ok(())
    }

    #[getter(_pending_tool_call_names)]
    fn get_pending_tool_call_names(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (key, value) in &self.held().pending_tool_call_names {
            out.set_item(key, value)?;
        }
        Ok(out.into_any().unbind())
    }

    #[setter(_pending_tool_call_names)]
    fn put_pending_tool_call_names(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        let mut read: IndexMap<String, String> = IndexMap::new();
        if let Ok(mapping) = value.cast::<PyDict>() {
            for (key, item) in mapping.iter() {
                read.insert(key.extract()?, item.extract()?);
            }
        }
        self.held().pending_tool_call_names = read;
        Ok(())
    }

    #[getter(_tool_call_ledger)]
    fn get_tool_call_ledger_attr(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ledger_to_py(py, &self.held().tool_call_ledger)
    }

    #[setter(_tool_call_ledger)]
    fn put_tool_call_ledger_attr(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.held().tool_call_ledger = ledger_from_py(&value)?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Turn boundary — shared by every entry that opens a turn
    // ------------------------------------------------------------------

    /// Put the per-turn counters and latches back to their turn-start value.
    fn _reset_per_turn_state(&self) {
        self.held()._reset_per_turn_state();
    }

    /// Open one turn: validate the continuation, seat the input, stamp the clock.
    ///
    /// Split out of `run` so both entries that open a turn go through the same
    /// statements. The state below is private: no caller outside the engine can
    /// put it back itself, however carefully it prepares the engine.
    #[pyo3(signature = (initial_message=None))]
    fn _open_turn(
        &self,
        py: Python<'_>,
        initial_message: Option<Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        match initial_message {
            Some(message) if !message.is_none() => {
                let message = message_from_py(&message)?;
                self.held().history.push(message);
            }
            _ => {
                let held = self.held();
                let Some(last) = held.history.last() else {
                    return Err(PyValueError::new_err(
                        "run(initial_message=None) needs a non-empty history to \
                         continue from, but history is empty.",
                    ));
                };
                if last.role != MessageRole::User {
                    return Err(PyValueError::new_err(format!(
                        "run(initial_message=None) continues against the existing \
                         history, whose last message must have role 'user'; the \
                         last message is role {:?}.",
                        last.role.as_str()
                    )));
                }
            }
        }
        let mut held = self.held();
        held.turn_count += 1;
        held._reset_per_turn_state();
        // Stamp the run-start clock ONCE for the wall-clock budget. A resumed
        // run keeps the start it was rehydrated with; only a genuinely fresh
        // run stamps now. The two timestamps are preserved independently so a
        // host prelude that pre-stamps one still gets the other.
        if held.run_started_monotonic == 0.0 {
            held.run_started_monotonic = Self::monotonic(py)?;
        }
        if held.run_started_epoch == 0.0 {
            held.run_started_epoch = Self::wall(py)?;
        }
        Ok(())
    }

    /// Run one turn end to end, yielding events as they happen.
    ///
    /// The caller iterates and forwards events to its own event stream.
    /// `initial_message` is appended to the conversation before the loop
    /// drives, as the user input that opens this turn. Passing `None`
    /// generates an assistant turn against the EXISTING conversation as it
    /// stands, with nothing appended — a continuation run. That conversation
    /// MUST then already be non-empty and end with a user message; a
    /// `ValueError` is raised otherwise. No empty message is ever fabricated to
    /// stand in for the missing input: an empty prompt drives the model with no
    /// question to answer, which it reliably fills with confabulated content.
    #[pyo3(signature = (initial_message=None))]
    fn run(slf: Bound<'_, Self>, initial_message: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let driver = py.import(FACADE)?.getattr("_drive_one_turn")?;
        let message = initial_message.unwrap_or_else(|| py.None());
        Ok(driver.call1((slf, message))?.unbind())
    }

    /// Apply the authoritative public delivery boundary to one turn event.
    ///
    /// Every public event iterator delegates here before an event reaches its
    /// consumer. The run's outcome is stamped onto the terminal stop here
    /// because here is the one place every public iterator passes through, and
    /// because the loop reaches a terminal stop from many places at once.
    fn _project_public_turn_event(
        slf: Bound<'_, Self>,
        event: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let mut incoming = turn_event_from_py(&event)?;
        if incoming.kind == protocore::runtime::events::EventType::MessageStop {
            let stamped = Self::_stamp_run_outcome(slf.clone(), event.clone())?;
            incoming = turn_event_from_py(stamped.bind(py))?;
        }
        let projected = slf.get().held().project_public_turn_event(incoming);
        let items: Vec<Py<PyAny>> = projected
            .into_iter()
            .map(|item| turn_event_to_py(py, item))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new(py, items)?.into_any().unbind())
    }

    /// Add `has_final_answer` to a terminal `message_stop` payload.
    ///
    /// The question no other field on the wire answers: was the user actually
    /// answered? A run the wind-down closed also carries WHICH bound it hit.
    /// Only terminal stops are stamped — a `tool_use` stop closes one assistant
    /// round mid-run, and a consumer that latched a mid-run "no answer yet"
    /// would read it as the run's verdict.
    fn _stamp_run_outcome(slf: Bound<'_, Self>, event: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let payload = event.getattr("payload")?;
        let stop_reason = payload
            .call_method1("get", ("stop_reason",))
            .ok()
            .and_then(|value| value.extract::<String>().ok());
        if stop_reason.as_deref() == Some("tool_use") {
            return Ok(event.unbind());
        }
        let soft_stop = py.import("protocore.runtime.soft_stop")?;
        let updated = PyDict::new(py);
        updated.update(payload.cast::<PyDict>()?.as_mapping())?;
        updated.set_item("has_final_answer", slf.get().held().run_has_final_answer())?;
        let cause = soft_stop.getattr("cause")?.call1((slf,))?;
        if !cause.is_none() {
            updated.set_item("soft_stop_cause", cause)?;
        }
        let update = PyDict::new(py);
        update.set_item("payload", updated)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", update)?;
        Ok(event.call_method("model_copy", (), Some(&kwargs))?.unbind())
    }

    /// Request a graceful stop.
    ///
    /// Sets the cooperative flag, and — when called from a DIFFERENT task than
    /// the one driving a turn — hard-cancels the run task so a blocking await
    /// is interrupted now. Calling it from within the run task only sets the
    /// flag: a self-cancel would inject a cancellation into the current frame
    /// mid-iteration, and the cooperative checkpoints finish the unwind.
    fn stop(&self, py: Python<'_>) -> PyResult<()> {
        self.slot(py, "_stop_requested")
            .bind(py)
            .call_method0("set")?;
        let task = self.slot(py, "_current_turn_task");
        let task = task.bind(py);
        if task.is_none() || task.call_method0("done")?.is_truthy()? {
            return Ok(());
        }
        let asyncio = py.import("asyncio")?;
        let current = asyncio
            .getattr("current_task")?
            .call0()
            .unwrap_or_else(|_| py.None().into_bound(py));
        if task.is(&current) {
            return Ok(());
        }
        task.call_method0("cancel")?;
        Ok(())
    }

    #[getter]
    fn stop_requested(&self, py: Python<'_>) -> PyResult<bool> {
        self.slot(py, "_stop_requested")
            .bind(py)
            .call_method0("is_set")?
            .is_truthy()
    }

    /// The dispatched tool calls, oldest first, as plain JSON-ready mappings.
    ///
    /// A copy, so a consumer cannot mutate the run's record of itself.
    #[getter]
    fn tool_call_ledger(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ledger_to_py(py, &self.held().tool_call_ledger)
    }

    /// True once the run made more tool calls than the ledger will hold.
    ///
    /// The ledger keeps the head and drops the tail, so a truncated ledger
    /// still describes how the run started; this is what stops a reader from
    /// mistaking those entries for the whole of it.
    #[getter]
    fn tool_call_ledger_truncated(&self) -> bool {
        self.held().tool_call_ledger_truncated
    }

    /// Append one dispatched tool call to the run's ledger.
    #[pyo3(signature = (name, *, ok))]
    fn record_tool_call(&self, py: Python<'_>, name: &str, ok: Bound<'_, PyAny>) -> PyResult<()> {
        let limit = self.config_data(py).rc.run_tool_call_ledger_max_entries;
        self.held().record_tool_call(name, ok.is_truthy()?, limit);
        Ok(())
    }

    /// True iff this run has produced a visible assistant answer in prose.
    #[getter]
    fn has_final_answer(&self) -> bool {
        self.held().run_has_final_answer()
    }

    /// The per-turn surface policy with the core tool-surface floor applied.
    ///
    /// The constants snapshot's forced pins are the universal floor. The engine
    /// merges them into the policy here so the floor is active on the live
    /// surface path WITHOUT every external caller having to copy the tuple into
    /// the policy. Any explicit forced pin the caller already set is unioned,
    /// never dropped.
    #[getter]
    fn effective_tool_policy(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let engine = slf.get();
        let config = engine.config_data(py);
        let base = config.tool_visibility_policy.clone();
        let mut merged = base.clone();
        for name in &config.rc.tool_surface_forced_pins {
            merged.forced_pinned.insert(name.clone());
        }
        let manager = engine.slot(py, "context_manager");
        for name in manager
            .bind(py)
            .call_method0("pinned_tool_names")?
            .try_iter()?
        {
            merged.pinned.insert(name?.extract::<String>()?);
        }
        // Union the per-run circuit-broken tools into the blocked set so a tool
        // that crossed its consecutive-error bound is removed from the
        // advertised surface AND denied at dispatch. Empty for every run that
        // never tripped the breaker.
        for name in engine
            .slot(py, "_circuit_broken_tools")
            .bind(py)
            .try_iter()?
        {
            merged.blocked.insert(name?.extract::<String>()?);
        }
        let policy = if merged == base { base } else { merged };
        let profile = py.import("protocore.runtime.execution_profile")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("profile", &config.execution_profile)?;
        kwargs.set_item("rc", wrap_snapshot(py, config.rc.clone())?)?;
        let masked = profile
            .getattr("apply_execution_profile")?
            .call((wrap_policy(py, policy)?,), Some(&kwargs))?;
        // The wind-down has the last word, and it has to. Everything above this
        // line is a mechanism for keeping a tool on the surface, and a
        // withdrawal expressed at any of those layers is a withdrawal something
        // else re-admits. Expressed here, after all of them, it is the surface
        // the model actually receives.
        let soft_stop = py.import("protocore.runtime.soft_stop")?;
        if soft_stop
            .getattr("tools_withdrawn")?
            .call1((slf.clone(),))?
            .is_truthy()?
        {
            let surface = soft_stop.getattr("terminal_surface")?.call1((slf,))?;
            return Ok(soft_stop
                .getattr("restricted_policy")?
                .call1((masked, surface))?
                .unbind());
        }
        Ok(masked.unbind())
    }

    /// The declared tool set this run's dispatch gate enforces, or `None`.
    ///
    /// `None` — the value for every run whose agent declared nothing — turns
    /// the gate's allow-list stage off entirely. When a declaration exists the
    /// tool-surface floor is unioned onto it: the floor is advertised
    /// unconditionally, so a declaration that omits a floor tool must not make
    /// that tool undispatchable.
    #[getter]
    fn effective_subagent_tool_allowlist(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let declared = slf.get().config_data(py).subagent_tool_allowlist;
        if declared.is_empty() {
            return Ok(py.None());
        }
        let policy = Self::effective_tool_policy(slf)?;
        let forced = policy.bind(py).getattr("forced_pinned")?;
        let items = PyList::empty(py);
        for name in declared {
            items.append(name)?;
        }
        for name in forced.try_iter()? {
            items.append(name?)?;
        }
        Ok(PyFrozenSet::new(py, items.iter())?.into_any().unbind())
    }

    /// Return a settled engine to its opening phase so it can take another turn.
    ///
    /// A conversational run settles once: it answers, and the engine is
    /// terminal for good. An agent that LIVES instead takes an unbounded number
    /// of turns on one conversation, and the run-scoped budgets have to start
    /// over with each of them, because every one of them was sized for a single
    /// question. Resetting only the phase is not enough, and it fails silently:
    /// the cumulative ledger, the output-token total, the run clock and the
    /// wind-down latch all survive a bare assignment, and the engine then keeps
    /// working until the first of those bounds is reached and arms the
    /// wind-down permanently.
    ///
    /// So the reset is expressed the other way round: the preserved set names
    /// what survives, and everything else the constructor sets is rebuilt.
    fn rearm(slf: Bound<'_, Self>) -> PyResult<()> {
        let py = slf.py();
        let engine = slf.get();
        {
            let held = engine.held();
            if !held.is_terminal() {
                return Err(crate::runtime::loop_state::invalid_transition_error(
                    py,
                    held.state,
                    LoopState::Pending,
                ));
            }
        }
        // Build the fresh state before anything is copied across, so a re-arm
        // cannot leave a live engine half-reset — which is a worse state than
        // the one this method exists to fix.
        let config = engine.config_data(py);
        let fresh = EngineState::new(&config).map_err(PyValueError::new_err)?;
        let fresh_slots = Self::fresh_slots(py)?;
        {
            let mut held = engine.held();
            let carried = std::mem::replace(&mut *held, fresh);
            held.history = carried.history;
            held.last_observed_prompt_tokens = carried.last_observed_prompt_tokens;
            held.last_heartbeat_ms = carried.last_heartbeat_ms;
            held.skill_catalog_block = carried.skill_catalog_block;
            held.live_model_name = carried.live_model_name;
            held.live_thinking_enabled = carried.live_thinking_enabled;
            held.live_reasoning_effort = carried.live_reasoning_effort;
        }
        {
            let mut slots = engine.slots.lock().expect("engine slots");
            for (key, value) in fresh_slots {
                if REARM_PRESERVED_ATTRS.contains(&key) {
                    continue;
                }
                slots.insert(key, value);
            }
        }
        engine.set_slot(
            "total_usage",
            PyTokenUsage::wrap(py, TokenUsage::default())?.into_any(),
        );
        // The constructor is not the only thing that puts state on an engine.
        // What the host and the run loop attach afterwards is handled by name.
        for name in REARM_ATTACHED_DROPPED {
            if slf.as_any().hasattr(name)? {
                slf.as_any().delattr(name)?;
            }
        }
        // The helper bag stays — the host owns it — but the per-run streaks and
        // one-shot signals kept inside it are allowances like any other.
        let helpers = match slf.as_any().getattr("_helpers") {
            Ok(bag) => bag,
            Err(_) => py.None().into_bound(py),
        };
        py.import("protocore.runtime.tool_dispatch")?
            .getattr("clear_run_scoped_helpers")?
            .call1((helpers,))?;
        Ok(())
    }

    /// Validate then apply a phase transition.
    fn transition_to(&self, py: Python<'_>, new_state: Bound<'_, PyAny>) -> PyResult<()> {
        let target = loop_state_from_py(&new_state)?;
        let mut held = self.held();
        let current = held.state;
        held.transition_to(target)
            .map_err(|_| crate::runtime::loop_state::invalid_transition_error(py, current, target))
    }

    /// The wire turn identifier for the assistant-message round now in flight.
    fn turn_id(&self, py: Python<'_>) -> String {
        let run_id = self.config_data(py).run_id;
        self.held().turn_id(&run_id)
    }

    /// Advance to the next assistant-message wire round and reset the block index.
    fn begin_wire_round(&self) {
        self.held().begin_wire_round();
    }

    /// Allocate and return the next block index within the current turn.
    fn next_block_idx(&self) -> i64 {
        self.held().next_block_idx()
    }

    fn reset_block_idx(&self) {
        self.held().reset_block_idx();
    }

    /// Reset the per-message recovery flags.
    fn reset_recovery_state(&self) {
        self.held().reset_recovery_state();
    }

    fn remember_tool_name(&self, tool_call_id: String, tool_name: String) {
        self.held()
            .pending_tool_call_names
            .insert(tool_call_id, tool_name);
    }

    fn tool_name_for(&self, tool_call_id: &str) -> String {
        self.held()
            .pending_tool_call_names
            .get(tool_call_id)
            .cloned()
            .unwrap_or_default()
    }

    fn forget_tool_name(&self, tool_call_id: &str) {
        self.held()
            .pending_tool_call_names
            .shift_remove(tool_call_id);
    }

    fn mark_pending_approval(&self, tool_call_id: String) {
        self.held().pending_approval_tool_call_id = Some(tool_call_id);
    }

    fn pending_approval_tool_call_id(&self) -> Option<String> {
        self.held().pending_approval_tool_call_id.clone()
    }

    fn clear_pending_approval(&self, tool_call_id: &str) {
        let mut held = self.held();
        if held.pending_approval_tool_call_id.as_deref() == Some(tool_call_id) {
            held.pending_approval_tool_call_id = None;
        }
    }

    /// Install a restored lifecycle after validating its run binding.
    fn replace_verification_lifecycle(
        &self,
        py: Python<'_>,
        value: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let lifecycle = lifecycle_from_py(&value)?;
        let config = self.config_data(py);
        self.held()
            .replace_verification_lifecycle(lifecycle, &config)
            .map_err(PyValueError::new_err)
    }

    fn _evidence_origin_belongs_to_exact_engine(
        &self,
        py: Python<'_>,
        origin: Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let origin = origin_from_py(&origin)?;
        Ok(EngineState::evidence_origin_belongs_to_exact_engine(
            &origin,
            &self.config_data(py),
        ))
    }

    fn _evidence_origin_belongs_to_engine_tree(
        &self,
        py: Python<'_>,
        origin: Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let origin = origin_from_py(&origin)?;
        Ok(EngineState::evidence_origin_belongs_to_engine_tree(
            &origin,
            &self.config_data(py),
        ))
    }

    /// This execution attempt's immutable typed identity.
    fn _engine_evidence_origin(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let origin = self.config_data(py).evidence_origin();
        let cls = py
            .import("protocore.contracts.verification")?
            .getattr("RunTreeOrigin")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("run_id", origin.run_id)?;
        kwargs.set_item("root_run_id", origin.root_run_id)?;
        kwargs.set_item("depth", origin.depth)?;
        kwargs.set_item("parent_run_id", origin.parent_run_id)?;
        kwargs.set_item("subagent_id", origin.subagent_id)?;
        Ok(cls.call((), Some(&kwargs))?.unbind())
    }

    /// Open one new append-only evidence ledger for this execution attempt.
    #[pyo3(signature = (*, ledger_id))]
    fn begin_evidence_collection(&self, py: Python<'_>, ledger_id: &str) -> PyResult<()> {
        let config = self.config_data(py);
        self.held()
            .begin_evidence_collection(ledger_id, &config)
            .map_err(PyValueError::new_err)
    }

    /// Atomically append trusted typed observations to the open ledger.
    #[pyo3(signature = (records, *, producer=None))]
    fn append_tool_evidence(
        &self,
        py: Python<'_>,
        records: Bound<'_, PyAny>,
        producer: Option<Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let mut read = Vec::new();
        for item in records.try_iter()? {
            read.push(evidence_record_from_py(&item?)?);
        }
        let binding = match &producer {
            Some(obj) if !obj.is_none() => Some(producer_binding_from_py(obj)?),
            _ => None,
        };
        let config = self.config_data(py);
        self.held()
            .append_tool_evidence(&read, binding.as_ref(), &config)
            .map_err(PyValueError::new_err)
    }

    /// Pin a candidate to the exact current evidence ledger and seal it.
    fn seal_candidate(&self, py: Python<'_>, candidate: Bound<'_, PyAny>) -> PyResult<()> {
        let bundle = candidate_bundle_from_py(&candidate)?;
        let config = self.config_data(py);
        self.held()
            .seal_candidate(bundle, &config)
            .map_err(PyValueError::new_err)
    }

    /// Seal a typed candidate and durably snapshot it before verification.
    ///
    /// Reapplying the exact sealed candidate is safe after a caller retries a
    /// persistence boundary. A different candidate is never substituted once
    /// the lifecycle is candidate-ready.
    fn seal_candidate_and_persist(
        slf: Bound<'_, Self>,
        candidate: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let engine = slf.get();
        let bundle = candidate_bundle_from_py(&candidate)?;
        let sealed = engine.held().verification_lifecycle.clone();
        if sealed.state == protocore::contracts::verification::VerificationState::CandidateReady {
            if sealed.candidate.as_ref() != Some(&bundle) {
                return Err(PyValueError::new_err(
                    "a different verification candidate is already sealed",
                ));
            }
        } else {
            engine.seal_candidate(py, candidate)?;
        }
        Self::_persist_snapshot(slf)
    }

    /// Durably checkpoint the current typed verification lifecycle.
    ///
    /// Verification owners use this narrow operation after an explicit
    /// lifecycle mutation. They do not need access to the engine's private
    /// snapshot mechanism in order to preserve evidence, a sealed candidate, or
    /// a terminal lifecycle state.
    fn persist_verification_lifecycle(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        Self::_persist_snapshot(slf)
    }

    /// The exact typed projection of the terminal candidate.
    fn candidate_released_projection(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let lifecycle = self.held().verification_lifecycle.clone();
        let projection =
            protocore::contracts::verification::CandidateReleasedProjection::from_lifecycle(
                &lifecycle,
            )
            .map_err(PyValueError::new_err)?;
        wrap_candidate_released_projection(py, projection)
    }

    // ------------------------------------------------------------------
    // Snapshot / resume
    // ------------------------------------------------------------------

    /// Serialise the engine state for the host's hot store.
    fn snapshot(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let config = self.config_data(py);
        let usage = usage_from_py(self.slot(py, "total_usage").bind(py))?;
        let compaction = self.compaction_snapshot(py)?;
        let live = self.snapshot_containers(py)?;
        let held = self.held();
        let extras = SnapshotExtras {
            usage,
            compaction,
            deadline_elapsed_seconds: protocore::runtime::deadline_clock::consumed_deadline_seconds(
                held.run_started_monotonic,
                Self::monotonic(py)?,
            ),
            has_final_answer: held.run_has_final_answer(),
            containers: IndexMap::new(),
        };
        let ordered = held.snapshot(&config, &extras);
        drop(held);
        let out = PyDict::new(py);
        for (key, value) in ordered {
            if LIVE_SNAPSHOT_KEYS.contains(&key.as_str()) {
                out.set_item(&key, live.get(&key).map(|v| v.clone_ref(py)))?;
                continue;
            }
            out.set_item(&key, json_to_py(py, &value)?)?;
        }
        Ok(out.into_any().unbind())
    }

    /// Rehydrate the engine from a snapshot.
    ///
    /// Called by a host process that picks up an orphaned run. A delivery-mode
    /// downgrade would make held provider content visible after recovery, so
    /// the mode is treated as an immutable run binding and the restore stops
    /// before any state is written when it does not match.
    fn resume_from_snapshot(
        &self,
        py: Python<'_>,
        snapshot: Bound<'_, PyAny>,
    ) -> PyResult<Py<Settled>> {
        let config = self.config_data(py);
        // The deadline fields are validated before any engine mutation, and a
        // boolean must stay distinguishable from a number as far as the parse.
        let mapping = snapshot
            .cast::<PyDict>()
            .map_err(|_| PyTypeError::new_err("snapshot must be a mapping"))?;
        for field in ["run_started_epoch", "run_deadline_elapsed_seconds"] {
            if let Some(value) = mapping.get_item(field)? {
                protocore::runtime::deadline_clock::parse_deadline_seconds(
                    &field_from_py(&value),
                    field,
                )
                .map_err(|e| {
                    PyErr::new::<crate::runtime::deadline_clock::InvalidDeadlineSnapshot, _>(e.0)
                })?;
            }
        }
        let value = py_to_value(snapshot.as_any())?;
        let map = value
            .as_object()
            .ok_or_else(|| PyTypeError::new_err("snapshot must be a mapping"))?;
        let restored = {
            let mut held = self.held();
            held.resume_from_snapshot(map, &config, Self::wall(py)?, Self::monotonic(py)?)
                .map_err(|e| ve(py, "QueryEngine", &e))?
        };
        self.set_slot(
            "total_usage",
            PyTokenUsage::wrap(py, restored.usage)?.into_any(),
        );
        let compaction_cls = py
            .import("protocore.runtime.context.compaction")?
            .getattr("CompactionState")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("retry_count", restored.compaction.retry_count)?;
        kwargs.set_item(
            "summarised_turn_ids",
            pyo3::types::PySet::new(py, &restored.compaction.summarised_turn_ids)?,
        )?;
        kwargs.set_item(
            "blob_refs_created",
            PyList::new(py, &restored.compaction.blob_refs_created)?,
        )?;
        self.set_slot(
            "compaction_state",
            compaction_cls.call((), Some(&kwargs))?.unbind(),
        );

        let containers = restored.containers;
        self.set_slot(
            "_terminal_candidate",
            match containers.terminal_candidate {
                Some(value) => json_to_py(py, &value)?,
                None => py.None(),
            },
        );
        self.set_slot(
            "_circuit_breaker_streak",
            match containers.circuit_breaker_streak {
                Some(streak) => {
                    let out = PyDict::new(py);
                    for (key, value) in streak {
                        out.set_item(key, json_to_py(py, &value)?)?;
                    }
                    out.into_any().unbind()
                }
                None => py.None(),
            },
        );
        self.refill_set(
            py,
            "_circuit_broken_tools",
            &containers.circuit_broken_tools,
        )?;
        self.refill_set(
            py,
            "_circuit_breaker_notified_tools",
            &containers.circuit_breaker_notified_tools,
        )?;
        self.refill_set(
            py,
            "_pending_reads_satisfied",
            &containers.pending_reads_satisfied,
        )?;
        self.refill_set(
            py,
            "_pending_reads_abandoned",
            &containers.pending_reads_abandoned,
        )?;
        self.refill_set(
            py,
            "_longfile_truncated_paths",
            &containers.longfile_truncated_paths,
        )?;
        self.refill_set(
            py,
            "_pinned_tool_result_ids",
            &containers.pinned_tool_result_ids,
        )?;
        self.refill_map(
            py,
            "_longfile_appends_per_path",
            &containers.longfile_appends_per_path,
        )?;
        self.refill_map(
            py,
            "_identical_tool_counts",
            &containers.identical_tool_counts,
        )?;
        self.refill_list(
            py,
            "_pending_read_paths",
            containers
                .pending_read_paths
                .iter()
                .map(|item| Ok(item.into_pyobject(py)?.into_any().unbind()))
                .collect::<PyResult<Vec<Py<PyAny>>>>()?,
        )?;
        self.refill_list(
            py,
            "_longfile_mutation_deltas",
            containers
                .longfile_mutation_deltas
                .iter()
                .map(|item| Ok(item.into_pyobject(py)?.into_any().unbind()))
                .collect::<PyResult<Vec<Py<PyAny>>>>()?,
        )?;
        self.refill_list(
            py,
            "_steer_queue",
            containers
                .steer_queue
                .iter()
                .map(|item| json_to_py(py, item))
                .collect::<PyResult<Vec<Py<PyAny>>>>()?,
        )?;
        self.refill_list(
            py,
            "_follow_up_queue",
            containers
                .follow_up_queue
                .iter()
                .map(|item| json_to_py(py, item))
                .collect::<PyResult<Vec<Py<PyAny>>>>()?,
        )?;

        let intent = py
            .import("protocore.runtime.intent")?
            .getattr("IntentRecord")?;
        let mut intents: Vec<Py<PyAny>> = Vec::new();
        for item in &containers.open_intents {
            let kwargs = PyDict::new(py);
            kwargs.set_item("operation_id", string_field(item, "operation_id"))?;
            kwargs.set_item("tool_name", string_field(item, "tool_name"))?;
            kwargs.set_item("tool_call_id", string_field(item, "tool_call_id"))?;
            kwargs.set_item(
                "reserved_result_ids",
                PyList::new(py, string_array(item, "reserved_result_ids"))?,
            )?;
            kwargs.set_item(
                "replay",
                optional_string(item, "replay").unwrap_or_else(|| "safe".into()),
            )?;
            kwargs.set_item(
                "status",
                optional_string(item, "status").unwrap_or_else(|| "open".into()),
            )?;
            kwargs.set_item("result", optional_string(item, "result"))?;
            intents.push(intent.call((), Some(&kwargs))?.unbind());
        }
        self.refill_list(py, "open_intents", intents)?;

        let usage_row = py
            .import("protocore.runtime.usage_ledger")?
            .getattr("UsageRow")?;
        let mut rows: Vec<Py<PyAny>> = Vec::new();
        for item in &containers.usage_rows {
            let kwargs = PyDict::new(py);
            kwargs.set_item("seq", int_field(item, "seq", 0))?;
            kwargs.set_item(
                "kind",
                optional_string(item, "kind").unwrap_or_else(|| "inference".into()),
            )?;
            kwargs.set_item("run_id", string_field(item, "run_id"))?;
            kwargs.set_item("operation_id", optional_string(item, "operation_id"))?;
            kwargs.set_item("input_tokens", int_field(item, "input_tokens", 0))?;
            kwargs.set_item("output_tokens", int_field(item, "output_tokens", 0))?;
            kwargs.set_item("success", bool_field(item, "success", true))?;
            rows.push(usage_row.call((), Some(&kwargs))?.unbind());
        }
        self.refill_list(py, "usage_rows", rows)?;

        let lane = py.import("protocore.runtime.lanes")?.getattr("Lane")?;
        let mut lanes: Vec<Py<PyAny>> = Vec::new();
        for item in &containers.lanes {
            let kwargs = PyDict::new(py);
            kwargs.set_item(
                "lane_id",
                optional_string(item, "lane_id").unwrap_or_else(|| "main".into()),
            )?;
            kwargs.set_item("cursor", int_field(item, "cursor", 0))?;
            kwargs.set_item("model", string_field(item, "model"))?;
            kwargs.set_item("toolset", PyTuple::new(py, string_array(item, "toolset"))?)?;
            kwargs.set_item("locked_by", optional_string(item, "locked_by"))?;
            kwargs.set_item("diverged", bool_field(item, "diverged", false))?;
            lanes.push(lane.call((), Some(&kwargs))?.unbind());
        }
        self.refill_list(py, "lanes", lanes)?;

        Settled::value(py, py.None())
    }

    /// Write the snapshot through the host's event stream.
    ///
    /// The call lives on the engine so a test double can intercept it through
    /// the in-memory stream. A real host writes the snapshot to its own hot
    /// store.
    ///
    /// The dump itself is handed to a worker thread. It serialises the WHOLE
    /// conversation and it runs at many turn and tool boundaries; on one event
    /// loop shared by several runs, that stretch of pure work starves a
    /// neighbour run's pending socket read and shows up as a stall that is not
    /// one. The wait blocks this run's own coroutine, so nothing can mutate the
    /// state while it is being read.
    fn _persist_snapshot(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let engine = slf.clone().unbind();
        let shared = crate::coroutine::shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let offloaded = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let taking = engine.bind(py).getattr("snapshot")?;
                Ok(py
                    .import("asyncio")?
                    .getattr("to_thread")?
                    .call1((taking,))?
                    .unbind())
            })?;
            let snapshot = crate::coroutine::await_py(&driven_shared, offloaded).await?;
            let emitting = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let bound = engine.bind(py);
                let config = bound.getattr("config")?;
                let payload = PyDict::new(py);
                payload.set_item("tenant_id", config.getattr("tenant_id")?)?;
                payload.set_item("snapshot", snapshot)?;
                let kwargs = PyDict::new(py);
                kwargs.set_item("run_id", config.getattr("run_id")?)?;
                kwargs.set_item("name", "state_snapshot")?;
                kwargs.set_item("payload", payload)?;
                let event = py
                    .import("protocore.contracts.types")?
                    .getattr("Event")?
                    .call((), Some(&kwargs))?;
                Ok(bound
                    .getattr("events")?
                    .call_method1("emit", (event,))?
                    .unbind())
            })?;
            crate::coroutine::await_py(&driven_shared, emitting).await?;
            Python::attach(|py| Ok(py.None()))
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    // ------------------------------------------------------------------
    // Helpers
    // ------------------------------------------------------------------

    #[getter]
    fn latest_user_message(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let held = self.held();
        for message in held.history.iter().rev() {
            if message.role == MessageRole::User {
                return message_to_py(py, message.clone());
            }
        }
        Ok(py.None())
    }

    #[getter]
    fn effective_model_name(&self, py: Python<'_>) -> String {
        match self.held().live_model_name.clone() {
            Some(name) if !name.is_empty() => name,
            _ => self.config_data(py).model_name,
        }
    }

    #[getter]
    fn effective_thinking_enabled(&self, py: Python<'_>) -> bool {
        match self.held().live_thinking_enabled {
            Some(flag) => flag,
            None => self.config_data(py).thinking_enabled,
        }
    }

    #[getter]
    fn effective_reasoning_effort(&self, py: Python<'_>) -> String {
        match self.held().live_reasoning_effort.clone() {
            Some(effort) if !effort.is_empty() => effort,
            _ => self.config_data(py).reasoning_effort,
        }
    }

    /// Apply a mid-run model or thinking choice for the next provider call.
    #[pyo3(signature = (*, model_name=None, thinking_enabled=None, reasoning_effort=None))]
    fn apply_live_controls(
        &self,
        py: Python<'_>,
        model_name: Option<String>,
        thinking_enabled: Option<bool>,
        reasoning_effort: Option<String>,
    ) -> PyResult<()> {
        let live_control = py.import("protocore.runtime.live_control")?;
        let next_thinking = match thinking_enabled {
            Some(flag) => flag,
            None => self.effective_thinking_enabled(py),
        };
        live_control
            .getattr("validate_thinking_for_mode")?
            .call1((self.config_data(py).run_mode, next_thinking))?;
        if let Some(effort) = &reasoning_effort {
            if !REASONING_EFFORTS.contains(&effort.as_str()) {
                return Err(PyValueError::new_err("invalid_reasoning_effort"));
            }
        }
        let mut held = self.held();
        if let Some(name) = model_name {
            held.live_model_name = Some(name);
        }
        if let Some(flag) = thinking_enabled {
            held.live_thinking_enabled = Some(flag);
        }
        if let Some(effort) = reasoning_effort {
            held.live_reasoning_effort = Some(effort);
        }
        Ok(())
    }

    fn pin_tool_result(&self, py: Python<'_>, tool_call_id: &str) -> PyResult<()> {
        self.slot(py, "_pinned_tool_result_ids")
            .bind(py)
            .call_method1("add", (tool_call_id,))?;
        Ok(())
    }

    #[getter]
    fn is_terminal(&self) -> bool {
        self.held().is_terminal()
    }

    fn needs_compaction(&self, py: Python<'_>) -> PyResult<bool> {
        let manager = self.slot(py, "context_manager");
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "observed_prompt_tokens",
            self.held().last_observed_prompt_tokens,
        )?;
        manager
            .bind(py)
            .call_method("needs_compaction", (self.history(py),), Some(&kwargs))?
            .is_truthy()
    }

    /// True when the conversation is past the emergency cliff.
    fn needs_emergency_compaction(&self, py: Python<'_>) -> PyResult<bool> {
        let manager = self.slot(py, "context_manager");
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "observed_prompt_tokens",
            self.held().last_observed_prompt_tokens,
        )?;
        manager
            .bind(py)
            .call_method(
                "needs_emergency_compaction",
                (self.history(py),),
                Some(&kwargs),
            )?
            .is_truthy()
    }

    fn history_snapshot(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .held()
            .history
            .iter()
            .map(|m| message_to_py(py, m.clone()))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new(py, items)?.into_any().unbind())
    }

    fn new_tool_call_id(&self) -> String {
        format!("toolu_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        let config = self.config_data(py);
        let held = self.held();
        format!(
            "QueryEngine(run_id={:?}, state={:?}, turn_count={})",
            config.run_id,
            held.state.as_str(),
            held.turn_count
        )
    }
    // --- the state the loop reads on every turn ----------------------

    #[getter(turn_count)]
    fn get_turn_count(&self) -> i64 {
        self.held().turn_count
    }
    #[setter(turn_count)]
    fn put_turn_count(&self, value: i64) {
        self.held().turn_count = value;
    }

    #[getter(last_observed_prompt_tokens)]
    fn get_last_observed_prompt_tokens(&self) -> i64 {
        self.held().last_observed_prompt_tokens
    }
    #[setter(last_observed_prompt_tokens)]
    fn put_last_observed_prompt_tokens(&self, value: i64) {
        self.held().last_observed_prompt_tokens = value;
    }

    #[getter(last_heartbeat_ms)]
    fn get_last_heartbeat_ms(&self) -> i64 {
        self.held().last_heartbeat_ms
    }
    #[setter(last_heartbeat_ms)]
    fn put_last_heartbeat_ms(&self, value: i64) {
        self.held().last_heartbeat_ms = value;
    }

    #[getter(skip_terminal_hooks)]
    fn get_skip_terminal_hooks(&self) -> bool {
        self.held().skip_terminal_hooks
    }
    #[setter(skip_terminal_hooks)]
    fn put_skip_terminal_hooks(&self, value: bool) {
        self.held().skip_terminal_hooks = value;
    }

    #[getter(_holding_reader_message)]
    fn get_holding_reader_message(&self) -> bool {
        self.held().holding_reader_message
    }
    #[setter(_holding_reader_message)]
    fn put_holding_reader_message(&self, value: bool) {
        self.held().holding_reader_message = value;
    }

    #[getter(_block_idx)]
    fn get_block_idx(&self) -> i64 {
        self.held().block_idx
    }
    #[setter(_block_idx)]
    fn put_block_idx(&self, value: i64) {
        self.held().block_idx = value;
    }

    #[getter(_wire_round_seq)]
    fn get_wire_round_seq(&self) -> i64 {
        self.held().wire_round_seq
    }
    #[setter(_wire_round_seq)]
    fn put_wire_round_seq(&self, value: i64) {
        self.held().wire_round_seq = value;
    }

    #[getter(_pending_approval_tool_call_id)]
    fn get_pending_approval_tool_call_id(&self) -> Option<String> {
        self.held().pending_approval_tool_call_id.clone()
    }
    #[setter(_pending_approval_tool_call_id)]
    fn put_pending_approval_tool_call_id(&self, value: Option<String>) {
        self.held().pending_approval_tool_call_id = value;
    }

    #[getter(_compaction_attempted_for_current_turn)]
    fn get_compaction_attempted_for_current_turn(&self) -> bool {
        self.held().compaction_attempted_for_current_turn
    }
    #[setter(_compaction_attempted_for_current_turn)]
    fn put_compaction_attempted_for_current_turn(&self, value: bool) {
        self.held().compaction_attempted_for_current_turn = value;
    }

    #[getter(_max_output_recovery_count)]
    fn get_max_output_recovery_count(&self) -> i64 {
        self.held().max_output_recovery_count
    }
    #[setter(_max_output_recovery_count)]
    fn put_max_output_recovery_count(&self, value: i64) {
        self.held().max_output_recovery_count = value;
    }

    #[getter(_terminal_backstop_turn_active)]
    fn get_terminal_backstop_turn_active(&self) -> bool {
        self.held().terminal_backstop_turn_active
    }
    #[setter(_terminal_backstop_turn_active)]
    fn put_terminal_backstop_turn_active(&self, value: bool) {
        self.held().terminal_backstop_turn_active = value;
    }

    #[getter(_tool_call_truncated_recovery_count)]
    fn get_tool_call_truncated_recovery_count(&self) -> i64 {
        self.held().tool_call_truncated_recovery_count
    }
    #[setter(_tool_call_truncated_recovery_count)]
    fn put_tool_call_truncated_recovery_count(&self, value: i64) {
        self.held().tool_call_truncated_recovery_count = value;
    }

    #[getter(_provider_chain_advances)]
    fn get_provider_chain_advances(&self) -> i64 {
        self.held().provider_chain_advances
    }
    #[setter(_provider_chain_advances)]
    fn put_provider_chain_advances(&self, value: i64) {
        self.held().provider_chain_advances = value;
    }

    #[getter(_consecutive_empty_responses)]
    fn get_consecutive_empty_responses(&self) -> i64 {
        self.held().consecutive_empty_responses
    }
    #[setter(_consecutive_empty_responses)]
    fn put_consecutive_empty_responses(&self, value: i64) {
        self.held().consecutive_empty_responses = value;
    }

    #[getter(_post_tool_empty_nudge_count)]
    fn get_post_tool_empty_nudge_count(&self) -> i64 {
        self.held().post_tool_empty_nudge_count
    }
    #[setter(_post_tool_empty_nudge_count)]
    fn put_post_tool_empty_nudge_count(&self, value: i64) {
        self.held().post_tool_empty_nudge_count = value;
    }

    #[getter(_transient_stream_retry_count)]
    fn get_transient_stream_retry_count(&self) -> i64 {
        self.held().transient_stream_retry_count
    }
    #[setter(_transient_stream_retry_count)]
    fn put_transient_stream_retry_count(&self, value: i64) {
        self.held().transient_stream_retry_count = value;
    }

    #[getter(_empty_completion_redrive_count)]
    fn get_empty_completion_redrive_count(&self) -> i64 {
        self.held().empty_completion_redrive_count
    }
    #[setter(_empty_completion_redrive_count)]
    fn put_empty_completion_redrive_count(&self, value: i64) {
        self.held().empty_completion_redrive_count = value;
    }

    #[getter(_terminal_only_active)]
    fn get_terminal_only_active(&self) -> bool {
        self.held().terminal_only_active
    }
    #[setter(_terminal_only_active)]
    fn put_terminal_only_active(&self, value: bool) {
        self.held().terminal_only_active = value;
    }

    #[getter(_run_started_monotonic)]
    fn get_run_started_monotonic(&self) -> f64 {
        self.held().run_started_monotonic
    }
    #[setter(_run_started_monotonic)]
    fn put_run_started_monotonic(&self, value: f64) {
        self.held().run_started_monotonic = value;
    }

    #[getter(_run_started_epoch)]
    fn get_run_started_epoch(&self) -> f64 {
        self.held().run_started_epoch
    }
    #[setter(_run_started_epoch)]
    fn put_run_started_epoch(&self, value: f64) {
        self.held().run_started_epoch = value;
    }

    #[getter(_pre_terminal_self_verify_used)]
    fn get_pre_terminal_self_verify_used(&self) -> bool {
        self.held().pre_terminal_self_verify_used
    }
    #[setter(_pre_terminal_self_verify_used)]
    fn put_pre_terminal_self_verify_used(&self, value: bool) {
        self.held().pre_terminal_self_verify_used = value;
    }

    #[getter(_self_verify_extra_turns_used)]
    fn get_self_verify_extra_turns_used(&self) -> i64 {
        self.held().self_verify_extra_turns_used
    }
    #[setter(_self_verify_extra_turns_used)]
    fn put_self_verify_extra_turns_used(&self, value: i64) {
        self.held().self_verify_extra_turns_used = value;
    }

    #[getter(_pre_dispatch_terminal_verify_used)]
    fn get_pre_dispatch_terminal_verify_used(&self) -> bool {
        self.held().pre_dispatch_terminal_verify_used
    }
    #[setter(_pre_dispatch_terminal_verify_used)]
    fn put_pre_dispatch_terminal_verify_used(&self, value: bool) {
        self.held().pre_dispatch_terminal_verify_used = value;
    }

    #[getter(_terminal_candidate_reveto_used)]
    fn get_terminal_candidate_reveto_used(&self) -> bool {
        self.held().terminal_candidate_reveto_used
    }
    #[setter(_terminal_candidate_reveto_used)]
    fn put_terminal_candidate_reveto_used(&self, value: bool) {
        self.held().terminal_candidate_reveto_used = value;
    }

    #[getter(_finalize_prose_gate_used)]
    fn get_finalize_prose_gate_used(&self) -> bool {
        self.held().finalize_prose_gate_used
    }
    #[setter(_finalize_prose_gate_used)]
    fn put_finalize_prose_gate_used(&self, value: bool) {
        self.held().finalize_prose_gate_used = value;
    }

    #[getter(_pointer_answer_repair_attempts)]
    fn get_pointer_answer_repair_attempts(&self) -> i64 {
        self.held().pointer_answer_repair_attempts
    }
    #[setter(_pointer_answer_repair_attempts)]
    fn put_pointer_answer_repair_attempts(&self, value: i64) {
        self.held().pointer_answer_repair_attempts = value;
    }

    #[getter(_pointer_answer_repair_released)]
    fn get_pointer_answer_repair_released(&self) -> bool {
        self.held().pointer_answer_repair_released
    }
    #[setter(_pointer_answer_repair_released)]
    fn put_pointer_answer_repair_released(&self, value: bool) {
        self.held().pointer_answer_repair_released = value;
    }

    #[getter(_loop_guard_nudge_count)]
    fn get_loop_guard_nudge_count(&self) -> i64 {
        self.held().loop_guard_nudge_count
    }
    #[setter(_loop_guard_nudge_count)]
    fn put_loop_guard_nudge_count(&self, value: i64) {
        self.held().loop_guard_nudge_count = value;
    }

    #[getter(_live_model_name)]
    fn get_live_model_name(&self) -> Option<String> {
        self.held().live_model_name.clone()
    }
    #[setter(_live_model_name)]
    fn put_live_model_name(&self, value: Option<String>) {
        self.held().live_model_name = value;
    }

    #[getter(_live_thinking_enabled)]
    fn get_live_thinking_enabled(&self) -> Option<bool> {
        self.held().live_thinking_enabled
    }
    #[setter(_live_thinking_enabled)]
    fn put_live_thinking_enabled(&self, value: Option<bool>) {
        self.held().live_thinking_enabled = value;
    }

    #[getter(_live_reasoning_effort)]
    fn get_live_reasoning_effort(&self) -> Option<String> {
        self.held().live_reasoning_effort.clone()
    }
    #[setter(_live_reasoning_effort)]
    fn put_live_reasoning_effort(&self, value: Option<String>) {
        self.held().live_reasoning_effort = value;
    }

    #[getter(_run_settled_emitted)]
    fn get_run_settled_emitted(&self) -> bool {
        self.held().run_settled_emitted
    }
    #[setter(_run_settled_emitted)]
    fn put_run_settled_emitted(&self, value: bool) {
        self.held().run_settled_emitted = value;
    }

    #[getter(_tool_call_ledger_seq)]
    fn get_tool_call_ledger_seq(&self) -> i64 {
        self.held().tool_call_ledger_seq
    }
    #[setter(_tool_call_ledger_seq)]
    fn put_tool_call_ledger_seq(&self, value: i64) {
        self.held().tool_call_ledger_seq = value;
    }

    #[getter(_tool_call_ledger_truncated)]
    fn get_tool_call_ledger_truncated(&self) -> bool {
        self.held().tool_call_ledger_truncated
    }
    #[setter(_tool_call_ledger_truncated)]
    fn put_tool_call_ledger_truncated(&self, value: bool) {
        self.held().tool_call_ledger_truncated = value;
    }

    #[getter(_soft_stop_cause)]
    fn get_soft_stop_cause(&self) -> Option<String> {
        self.held().soft_stop_cause.clone()
    }
    #[setter(_soft_stop_cause)]
    fn put_soft_stop_cause(&self, value: Option<String>) {
        self.held().soft_stop_cause = value;
    }

    #[getter(_soft_stop_stage)]
    fn get_soft_stop_stage(&self) -> String {
        self.held().soft_stop_stage.clone()
    }
    #[setter(_soft_stop_stage)]
    fn put_soft_stop_stage(&self, value: String) {
        self.held().soft_stop_stage = value;
    }

    #[getter(_run_delegated)]
    fn get_run_delegated(&self) -> bool {
        self.held().run_delegated
    }
    #[setter(_run_delegated)]
    fn put_run_delegated(&self, value: bool) {
        self.held().run_delegated = value;
    }

    #[getter(_tool_precondition_index)]
    fn get_tool_precondition_index(&self) -> i64 {
        self.held().tool_precondition_index
    }
    #[setter(_tool_precondition_index)]
    fn put_tool_precondition_index(&self, value: i64) {
        self.held().tool_precondition_index = value;
    }

    #[getter(_tool_precondition_calls)]
    fn get_tool_precondition_calls(&self) -> i64 {
        self.held().tool_precondition_calls
    }
    #[setter(_tool_precondition_calls)]
    fn put_tool_precondition_calls(&self, value: i64) {
        self.held().tool_precondition_calls = value;
    }

    #[getter(_tool_precondition_attempts)]
    fn get_tool_precondition_attempts(&self) -> i64 {
        self.held().tool_precondition_attempts
    }
    #[setter(_tool_precondition_attempts)]
    fn put_tool_precondition_attempts(&self, value: i64) {
        self.held().tool_precondition_attempts = value;
    }

    #[getter(_tool_precondition_last_error)]
    fn get_tool_precondition_last_error(&self) -> Option<String> {
        self.held().tool_precondition_last_error.clone()
    }
    #[setter(_tool_precondition_last_error)]
    fn put_tool_precondition_last_error(&self, value: Option<String>) {
        self.held().tool_precondition_last_error = value;
    }

    #[getter(_pending_reads_forced_attempts)]
    fn get_pending_reads_forced_attempts(&self) -> i64 {
        self.held().pending_reads_forced_attempts
    }
    #[setter(_pending_reads_forced_attempts)]
    fn put_pending_reads_forced_attempts(&self, value: i64) {
        self.held().pending_reads_forced_attempts = value;
    }

    #[getter(_turns_since_last_byte_adding_mutation)]
    fn get_turns_since_last_byte_adding_mutation(&self) -> i64 {
        self.held().turns_since_last_byte_adding_mutation
    }
    #[setter(_turns_since_last_byte_adding_mutation)]
    fn put_turns_since_last_byte_adding_mutation(&self, value: i64) {
        self.held().turns_since_last_byte_adding_mutation = value;
    }

    #[getter(_longfile_forced_appends)]
    fn get_longfile_forced_appends(&self) -> i64 {
        self.held().longfile_forced_appends
    }
    #[setter(_longfile_forced_appends)]
    fn put_longfile_forced_appends(&self, value: i64) {
        self.held().longfile_forced_appends = value;
    }

    #[getter(_longfile_forced_finalizes)]
    fn get_longfile_forced_finalizes(&self) -> i64 {
        self.held().longfile_forced_finalizes
    }
    #[setter(_longfile_forced_finalizes)]
    fn put_longfile_forced_finalizes(&self, value: i64) {
        self.held().longfile_forced_finalizes = value;
    }

    #[getter(_longfile_active_path)]
    fn get_longfile_active_path(&self) -> Option<String> {
        self.held().longfile_active_path.clone()
    }
    #[setter(_longfile_active_path)]
    fn put_longfile_active_path(&self, value: Option<String>) {
        self.held().longfile_active_path = value;
    }

    #[getter(_longfile_active_file_bytes)]
    fn get_longfile_active_file_bytes(&self) -> i64 {
        self.held().longfile_active_file_bytes
    }
    #[setter(_longfile_active_file_bytes)]
    fn put_longfile_active_file_bytes(&self, value: i64) {
        self.held().longfile_active_file_bytes = value;
    }

    #[getter(_longfile_active_file_lines)]
    fn get_longfile_active_file_lines(&self) -> i64 {
        self.held().longfile_active_file_lines
    }
    #[setter(_longfile_active_file_lines)]
    fn put_longfile_active_file_lines(&self, value: i64) {
        self.held().longfile_active_file_lines = value;
    }

    #[getter(_longfile_last_mutation_truncated)]
    fn get_longfile_last_mutation_truncated(&self) -> bool {
        self.held().longfile_last_mutation_truncated
    }
    #[setter(_longfile_last_mutation_truncated)]
    fn put_longfile_last_mutation_truncated(&self, value: bool) {
        self.held().longfile_last_mutation_truncated = value;
    }

    #[getter(_longfile_finalized)]
    fn get_longfile_finalized(&self) -> bool {
        self.held().longfile_finalized
    }
    #[setter(_longfile_finalized)]
    fn put_longfile_finalized(&self, value: bool) {
        self.held().longfile_finalized = value;
    }

    #[getter(_longfile_salvage_seq)]
    fn get_longfile_salvage_seq(&self) -> i64 {
        self.held().longfile_salvage_seq
    }
    #[setter(_longfile_salvage_seq)]
    fn put_longfile_salvage_seq(&self, value: i64) {
        self.held().longfile_salvage_seq = value;
    }

    #[getter(_longfile_voluntary_seal_used)]
    fn get_longfile_voluntary_seal_used(&self) -> bool {
        self.held().longfile_voluntary_seal_used
    }
    #[setter(_longfile_voluntary_seal_used)]
    fn put_longfile_voluntary_seal_used(&self, value: bool) {
        self.held().longfile_voluntary_seal_used = value;
    }

    #[getter(_skill_catalog_block)]
    fn get_skill_catalog_block(&self) -> Option<String> {
        self.held().skill_catalog_block.clone()
    }
    #[setter(_skill_catalog_block)]
    fn put_skill_catalog_block(&self, value: Option<String>) {
        self.held().skill_catalog_block = value;
    }

    // --- what the host owns and this engine only holds ---------------

    #[getter(llm)]
    fn get_llm(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "llm")
    }
    #[setter(llm)]
    fn put_llm(&self, value: Py<PyAny>) {
        self.set_slot("llm", value);
    }

    #[getter(provider_chain)]
    fn get_provider_chain(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "provider_chain")
    }
    #[setter(provider_chain)]
    fn put_provider_chain(&self, value: Py<PyAny>) {
        self.set_slot("provider_chain", value);
    }

    #[getter(compaction_llm)]
    fn get_compaction_llm(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "compaction_llm")
    }
    #[setter(compaction_llm)]
    fn put_compaction_llm(&self, value: Py<PyAny>) {
        self.set_slot("compaction_llm", value);
    }

    #[getter(tools)]
    fn get_tools(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "tools")
    }
    #[setter(tools)]
    fn put_tools(&self, value: Py<PyAny>) {
        self.set_slot("tools", value);
    }

    #[getter(events)]
    fn get_events(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "events")
    }
    #[setter(events)]
    fn put_events(&self, value: Py<PyAny>) {
        self.set_slot("events", value);
    }

    #[getter(hooks)]
    fn get_hooks(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "hooks")
    }
    #[setter(hooks)]
    fn put_hooks(&self, value: Py<PyAny>) {
        self.set_slot("hooks", value);
    }

    #[getter(skills)]
    fn get_skills(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "skills")
    }
    #[setter(skills)]
    fn put_skills(&self, value: Py<PyAny>) {
        self.set_slot("skills", value);
    }

    #[getter(blobs)]
    fn get_blobs(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "blobs")
    }
    #[setter(blobs)]
    fn put_blobs(&self, value: Py<PyAny>) {
        self.set_slot("blobs", value);
    }

    #[getter(total_usage)]
    fn get_total_usage(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "total_usage")
    }
    #[setter(total_usage)]
    fn put_total_usage(&self, value: Py<PyAny>) {
        self.set_slot("total_usage", value);
    }

    #[getter(compaction_state)]
    fn get_compaction_state(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "compaction_state")
    }
    #[setter(compaction_state)]
    fn put_compaction_state(&self, value: Py<PyAny>) {
        self.set_slot("compaction_state", value);
    }

    #[getter(context_manager)]
    fn get_context_manager(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "context_manager")
    }
    #[setter(context_manager)]
    fn put_context_manager(&self, value: Py<PyAny>) {
        self.set_slot("context_manager", value);
    }

    #[getter(background_pool)]
    fn get_background_pool(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "background_pool")
    }
    #[setter(background_pool)]
    fn put_background_pool(&self, value: Py<PyAny>) {
        self.set_slot("background_pool", value);
    }

    #[getter(compact_checkpoint)]
    fn get_compact_checkpoint(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "compact_checkpoint")
    }
    #[setter(compact_checkpoint)]
    fn put_compact_checkpoint(&self, value: Py<PyAny>) {
        self.set_slot("compact_checkpoint", value);
    }

    #[getter(typed_hook_registry)]
    fn get_typed_hook_registry(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "typed_hook_registry")
    }
    #[setter(typed_hook_registry)]
    fn put_typed_hook_registry(&self, value: Py<PyAny>) {
        self.set_slot("typed_hook_registry", value);
    }

    #[getter(active_rule_paths)]
    fn get_active_rule_paths(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "active_rule_paths")
    }
    #[setter(active_rule_paths)]
    fn put_active_rule_paths(&self, value: Py<PyAny>) {
        self.set_slot("active_rule_paths", value);
    }

    #[getter(discovered_rules)]
    fn get_discovered_rules(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "discovered_rules")
    }
    #[setter(discovered_rules)]
    fn put_discovered_rules(&self, value: Py<PyAny>) {
        self.set_slot("discovered_rules", value);
    }

    #[getter(session_grants)]
    fn get_session_grants(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "session_grants")
    }
    #[setter(session_grants)]
    fn put_session_grants(&self, value: Py<PyAny>) {
        self.set_slot("session_grants", value);
    }

    #[getter(profile_audit)]
    fn get_profile_audit(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "profile_audit")
    }
    #[setter(profile_audit)]
    fn put_profile_audit(&self, value: Py<PyAny>) {
        self.set_slot("profile_audit", value);
    }

    #[getter(open_intents)]
    fn get_open_intents(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "open_intents")
    }
    #[setter(open_intents)]
    fn put_open_intents(&self, value: Py<PyAny>) {
        self.set_slot("open_intents", value);
    }

    #[getter(usage_rows)]
    fn get_usage_rows(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "usage_rows")
    }
    #[setter(usage_rows)]
    fn put_usage_rows(&self, value: Py<PyAny>) {
        self.set_slot("usage_rows", value);
    }

    #[getter(lanes)]
    fn get_lanes(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "lanes")
    }
    #[setter(lanes)]
    fn put_lanes(&self, value: Py<PyAny>) {
        self.set_slot("lanes", value);
    }

    #[getter(spans)]
    fn get_spans(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "spans")
    }
    #[setter(spans)]
    fn put_spans(&self, value: Py<PyAny>) {
        self.set_slot("spans", value);
    }

    #[getter(_pending_rules_activated)]
    fn get_pending_rules_activated(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_pending_rules_activated")
    }
    #[setter(_pending_rules_activated)]
    fn put_pending_rules_activated(&self, value: Py<PyAny>) {
        self.set_slot("_pending_rules_activated", value);
    }

    #[getter(_skill_loaded_bundles)]
    fn get_skill_loaded_bundles(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_skill_loaded_bundles")
    }
    #[setter(_skill_loaded_bundles)]
    fn put_skill_loaded_bundles(&self, value: Py<PyAny>) {
        self.set_slot("_skill_loaded_bundles", value);
    }

    #[getter(_stop_requested)]
    fn get_stop_requested(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_stop_requested")
    }
    #[setter(_stop_requested)]
    fn put_stop_requested(&self, value: Py<PyAny>) {
        self.set_slot("_stop_requested", value);
    }

    #[getter(_current_turn_task)]
    fn get_current_turn_task(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_current_turn_task")
    }
    #[setter(_current_turn_task)]
    fn put_current_turn_task(&self, value: Py<PyAny>) {
        self.set_slot("_current_turn_task", value);
    }

    #[getter(_tool_shared_state_lock)]
    fn get_tool_shared_state_lock(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_tool_shared_state_lock")
    }
    #[setter(_tool_shared_state_lock)]
    fn put_tool_shared_state_lock(&self, value: Py<PyAny>) {
        self.set_slot("_tool_shared_state_lock", value);
    }

    #[getter(_terminal_candidate)]
    fn get_terminal_candidate(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_terminal_candidate")
    }
    #[setter(_terminal_candidate)]
    fn put_terminal_candidate(&self, value: Py<PyAny>) {
        self.set_slot("_terminal_candidate", value);
    }

    #[getter(_circuit_breaker_streak)]
    fn get_circuit_breaker_streak(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_circuit_breaker_streak")
    }
    #[setter(_circuit_breaker_streak)]
    fn put_circuit_breaker_streak(&self, value: Py<PyAny>) {
        self.set_slot("_circuit_breaker_streak", value);
    }

    #[getter(_mid_chunked_write_paths)]
    fn get_mid_chunked_write_paths(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_mid_chunked_write_paths")
    }
    #[setter(_mid_chunked_write_paths)]
    fn put_mid_chunked_write_paths(&self, value: Py<PyAny>) {
        self.set_slot("_mid_chunked_write_paths", value);
    }

    #[getter(_truncation_recovery_prompt_counts)]
    fn get_truncation_recovery_prompt_counts(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_truncation_recovery_prompt_counts")
    }
    #[setter(_truncation_recovery_prompt_counts)]
    fn put_truncation_recovery_prompt_counts(&self, value: Py<PyAny>) {
        self.set_slot("_truncation_recovery_prompt_counts", value);
    }

    #[getter(_pinned_tool_result_ids)]
    fn get_pinned_tool_result_ids(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_pinned_tool_result_ids")
    }
    #[setter(_pinned_tool_result_ids)]
    fn put_pinned_tool_result_ids(&self, value: Py<PyAny>) {
        self.set_slot("_pinned_tool_result_ids", value);
    }

    #[getter(_identical_tool_counts)]
    fn get_identical_tool_counts(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_identical_tool_counts")
    }
    #[setter(_identical_tool_counts)]
    fn put_identical_tool_counts(&self, value: Py<PyAny>) {
        self.set_slot("_identical_tool_counts", value);
    }

    #[getter(_steer_queue)]
    fn get_steer_queue(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_steer_queue")
    }
    #[setter(_steer_queue)]
    fn put_steer_queue(&self, value: Py<PyAny>) {
        self.set_slot("_steer_queue", value);
    }

    #[getter(_follow_up_queue)]
    fn get_follow_up_queue(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_follow_up_queue")
    }
    #[setter(_follow_up_queue)]
    fn put_follow_up_queue(&self, value: Py<PyAny>) {
        self.set_slot("_follow_up_queue", value);
    }

    #[getter(_circuit_broken_tools)]
    fn get_circuit_broken_tools(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_circuit_broken_tools")
    }
    #[setter(_circuit_broken_tools)]
    fn put_circuit_broken_tools(&self, value: Py<PyAny>) {
        self.set_slot("_circuit_broken_tools", value);
    }

    #[getter(_circuit_breaker_notified_tools)]
    fn get_circuit_breaker_notified_tools(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_circuit_breaker_notified_tools")
    }
    #[setter(_circuit_breaker_notified_tools)]
    fn put_circuit_breaker_notified_tools(&self, value: Py<PyAny>) {
        self.set_slot("_circuit_breaker_notified_tools", value);
    }

    #[getter(_pending_read_paths)]
    fn get_pending_read_paths(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_pending_read_paths")
    }
    #[setter(_pending_read_paths)]
    fn put_pending_read_paths(&self, value: Py<PyAny>) {
        self.set_slot("_pending_read_paths", value);
    }

    #[getter(_pending_reads_satisfied)]
    fn get_pending_reads_satisfied(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_pending_reads_satisfied")
    }
    #[setter(_pending_reads_satisfied)]
    fn put_pending_reads_satisfied(&self, value: Py<PyAny>) {
        self.set_slot("_pending_reads_satisfied", value);
    }

    #[getter(_pending_reads_abandoned)]
    fn get_pending_reads_abandoned(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_pending_reads_abandoned")
    }
    #[setter(_pending_reads_abandoned)]
    fn put_pending_reads_abandoned(&self, value: Py<PyAny>) {
        self.set_slot("_pending_reads_abandoned", value);
    }

    #[getter(_longfile_mutation_deltas)]
    fn get_longfile_mutation_deltas(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_longfile_mutation_deltas")
    }
    #[setter(_longfile_mutation_deltas)]
    fn put_longfile_mutation_deltas(&self, value: Py<PyAny>) {
        self.set_slot("_longfile_mutation_deltas", value);
    }

    #[getter(_longfile_truncated_paths)]
    fn get_longfile_truncated_paths(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_longfile_truncated_paths")
    }
    #[setter(_longfile_truncated_paths)]
    fn put_longfile_truncated_paths(&self, value: Py<PyAny>) {
        self.set_slot("_longfile_truncated_paths", value);
    }

    #[getter(_longfile_appends_per_path)]
    fn get_longfile_appends_per_path(&self, py: Python<'_>) -> Py<PyAny> {
        self.slot(py, "_longfile_appends_per_path")
    }
    #[setter(_longfile_appends_per_path)]
    fn put_longfile_appends_per_path(&self, value: Py<PyAny>) {
        self.set_slot("_longfile_appends_per_path", value);
    }
}

// ---------------------------------------------------------------------------
// small conversions
// ---------------------------------------------------------------------------

/// Resolve the facade's interned phase member.
fn loop_state_member(py: Python<'_>, state: LoopState) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("protocore.runtime.loop_state")?
        .getattr("LoopState")?
        .call1((state.as_str(),))?
        .unbind())
}

/// Read a phase off whatever the caller assigned; the facade's members are
/// strings, so anything that reads as one is accepted.
fn loop_state_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LoopState> {
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    LoopState::parse(&text)
        .ok_or_else(|| PyValueError::new_err(format!("invalid LoopState: {text}")))
}

fn origin_from_py(
    obj: &Bound<'_, PyAny>,
) -> PyResult<protocore::contracts::verification::RunTreeOrigin> {
    crate::compat::load_value(py_to_value(obj)?).map_err(|e| ve(obj.py(), "RunTreeOrigin", &e))
}

fn ledger_to_py(py: Python<'_>, entries: &[ToolCallLedgerEntry]) -> PyResult<Py<PyAny>> {
    let items = PyList::empty(py);
    for entry in entries {
        let row = PyDict::new(py);
        row.set_item("seq", entry.seq)?;
        row.set_item("name", &entry.name)?;
        row.set_item("ok", entry.ok)?;
        items.append(row)?;
    }
    Ok(items.into_any().unbind())
}

fn ledger_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Vec<ToolCallLedgerEntry>> {
    let mut out = Vec::new();
    for item in obj.try_iter()? {
        let item = item?;
        out.push(ToolCallLedgerEntry {
            seq: item.call_method1("get", ("seq", 0))?.extract().unwrap_or(0),
            name: item
                .call_method1("get", ("name", ""))?
                .extract()
                .unwrap_or_default(),
            ok: item.call_method1("get", ("ok", false))?.is_truthy()?,
        });
    }
    Ok(out)
}

fn string_field(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn optional_string(value: &Value, name: &str) -> Option<String> {
    value
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

fn string_array(value: &Value, name: &str) -> Vec<String> {
    match value.get(name) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn int_field(value: &Value, name: &str, fallback: i64) -> i64 {
    value
        .get(name)
        .and_then(|item| item.as_i64().or_else(|| item.as_f64().map(|f| f as i64)))
        .unwrap_or(fallback)
}

fn bool_field(value: &Value, name: &str, fallback: bool) -> bool {
    match value.get(name) {
        None | Some(Value::Null) => fallback,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "query_engine",
        "protocore._native.runtime.query_engine",
    )?;
    m.add("RUN_MODES", PyTuple::new(m.py(), RUN_MODES)?)?;
    m.add(
        "REASONING_EFFORTS",
        PyTuple::new(m.py(), REASONING_EFFORTS)?,
    )?;
    m.add_class::<PyQueryEngineConfig>()?;
    m.add_class::<PyHistory>()?;
    m.add_class::<PyQueryEngine>()?;
    Ok(())
}
