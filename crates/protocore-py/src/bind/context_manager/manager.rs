// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.context.manager`: the native `ContextManager`.
//!
//! The manager keeps the objects it was built with (`_rc`,
//! `_compaction_llm`, `_blob_store`, …) as the host gave them, beside the
//! crate's manager. `_compaction_llm` may be reassigned; a pass reads it when
//! it starts. `run_compaction` and `force_compaction` are native coroutines
//! over the bridge's trampoline: the pass runs on the runtime, the host's
//! summariser, blob store and recorder are called through the compat
//! adapters, and when the pass ends the history list is rewritten in place
//! (the caller's own objects for the messages left alone) and the
//! compaction state's fields are written back.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PySlice, PyString, PyTuple};

use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::ports::prompts::PromptTemplateProvider;
use protocore::ports::stores::BlobStore;
use protocore::runtime::context::compaction::{
    CompactionAttempt, CompactionState, FloorResult, Tier1Result, Tier2Result, Tier3Result,
};
use protocore::runtime::context::compaction::{
    CompactionError, CompactionHistory, CompactionModel, FloorOptions, FoldOptions, Tier1Options,
    Tier2Options,
};
use protocore::runtime::context::ledger::Ledger;
use protocore::runtime::context::manager::{
    self as cm, ContextManager, NativeTiers, PassError, PassRequest, PassTarget, PassTiers,
    RestoreRow, TierArgs, TierFailure,
};

use super::common::{HostHistory, HostModel, cx_of, message_of, messages_of, ports_with};
use super::replaced::{HostArgs, Hosted, Replaced};
use crate::bind::leaves::facade_attr;
use crate::compat::detect;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::host_error::port_error_into_py;
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

pub(super) const MODULE: &str = "protocore.runtime.context.manager";
const COMPACTION: &str = "protocore.runtime.context.compaction";
const BUDGETS: &str = "protocore.runtime.context.budgets";

/// Builds per-turn `ContextBundle`s and drives compaction.
#[pyclass(
    name = "ContextManager",
    module = "protocore.runtime.context.manager",
    dict,
    weakref,
    subclass
)]
pub(crate) struct PyContextManager {
    pub(crate) core: Arc<ContextManager>,
    rc: Py<PyAny>,
    blob_store: Py<PyAny>,
    compaction_llm: Py<PyAny>,
    prompts: Py<PyAny>,
    tool_roles: Py<PyAny>,
    token_estimator: Py<PyAny>,
    /// The manager is an engine's (`engine.context_manager`): the native
    /// turn calls the crate's manager directly, so a method replaced on
    /// this object would be one the pin's turn calls and the wheel's does
    /// not. Such a replacement is refused (`__setattr__`).
    engine_held: AtomicBool,
}

crate::gc::gc_class!(PyContextManager {
    traverse: [
        rc,
        blob_store,
        compaction_llm,
        prompts,
        tool_roles,
        token_estimator
    ]
});

fn prompts_of(obj: &Bound<'_, PyAny>) -> Option<Arc<dyn PromptTemplateProvider>> {
    if obj.is_none() {
        None
    } else {
        Some(detect::prompt_provider(obj).0)
    }
}

fn roles_of(obj: &Bound<'_, PyAny>) -> ToolRoleMap {
    obj.cast::<PyToolRoleMap>()
        .map(|r| r.borrow().inner.clone())
        .unwrap_or_default()
}

fn row_of(row: &Bound<'_, PyAny>) -> PyResult<RestoreRow> {
    if let Ok(name) = row.cast::<PyString>() {
        return Ok(RestoreRow::Name(name.to_str()?.to_string()));
    }
    let Ok(row) = row.cast::<PyDict>() else {
        return Ok(RestoreRow::Other);
    };
    let name = match row.get_item("name")? {
        Some(v) if v.is_instance_of::<PyString>() => Some(v.extract::<String>()?),
        _ => None,
    };
    let last_used = match row.get_item("last_used")? {
        Some(v) if v.is_instance_of::<PyInt>() && !v.is_instance_of::<PyBool>() => {
            v.extract::<i64>().ok()
        }
        _ => None,
    };
    let group = match row.get_item("group")? {
        Some(v) if v.is_instance_of::<PyString>() => Some(v.extract::<String>()?),
        _ => None,
    };
    let called = match row.get_item("called")? {
        Some(v) if v.is(PyBool::new(row.py(), false)) => Some(false),
        _ => None,
    };
    Ok(RestoreRow::Row {
        name,
        last_used,
        group,
        called,
    })
}

#[pymethods]
impl PyContextManager {
    /// The `rc` object this manager answers with, the crate's already
    /// updated.
    pub(crate) fn set_rc_object(&mut self, rc: &Bound<'_, PyAny>) {
        self.rc = rc.clone().unbind();
    }

    #[new]
    #[pyo3(signature = (*, rc, blob_store, compaction_llm, prompts=None, tool_roles=None))]
    fn new(
        py: Python<'_>,
        rc: Bound<'_, PyAny>,
        blob_store: Bound<'_, PyAny>,
        compaction_llm: Bound<'_, PyAny>,
        prompts: Option<Bound<'_, PyAny>>,
        tool_roles: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let prompts = prompts.unwrap_or_else(|| py.None().into_bound(py));
        let tool_roles = match tool_roles {
            Some(roles) => roles,
            None => facade_attr(py, "protocore.contracts.tool_roles", "EMPTY_TOOL_ROLE_MAP")?,
        };
        let llm = if compaction_llm.is_none() {
            None
        } else {
            Some(detect::llm_provider(&compaction_llm))
        };
        let blobs: Arc<dyn BlobStore> = detect::blob_store(&blob_store);
        let core = ContextManager::new(
            snapshot_of(&rc)?,
            blobs,
            llm,
            prompts_of(&prompts),
            roles_of(&tool_roles),
        );
        let token_estimator = facade_attr(py, COMPACTION, "TokenEstimator")?.call0()?;
        Ok(Self {
            core: Arc::new(core),
            rc: rc.unbind(),
            blob_store: blob_store.unbind(),
            compaction_llm: compaction_llm.unbind(),
            prompts: prompts.unbind(),
            tool_roles: tool_roles.unbind(),
            token_estimator: token_estimator.unbind(),
            engine_held: AtomicBool::new(false),
        })
    }

    /// The estimate cache belonging to this run.
    #[getter]
    fn token_estimator(&self, py: Python<'_>) -> Py<PyAny> {
        self.token_estimator.clone_ref(py)
    }

    #[getter]
    fn rc(&self, py: Python<'_>) -> Py<PyAny> {
        self.rc.clone_ref(py)
    }

    #[getter(_rc)]
    fn private_rc(&self, py: Python<'_>) -> Py<PyAny> {
        self.rc.clone_ref(py)
    }

    #[getter(_blob_store)]
    fn private_blob_store(&self, py: Python<'_>) -> Py<PyAny> {
        self.blob_store.clone_ref(py)
    }

    #[getter(_prompts)]
    fn private_prompts(&self, py: Python<'_>) -> Py<PyAny> {
        self.prompts.clone_ref(py)
    }

    #[getter(_tool_roles)]
    fn private_tool_roles(&self, py: Python<'_>) -> Py<PyAny> {
        self.tool_roles.clone_ref(py)
    }

    #[getter(_compaction_llm)]
    fn compaction_llm(&self, py: Python<'_>) -> Py<PyAny> {
        self.compaction_llm.clone_ref(py)
    }

    #[setter(_compaction_llm)]
    fn set_compaction_llm(&mut self, llm: Bound<'_, PyAny>) {
        self.core.set_compaction_llm(if llm.is_none() {
            None
        } else {
            Some(detect::llm_provider(&llm))
        });
        self.compaction_llm = llm.unbind();
    }

    /// `object.__setattr__`, except a method of the manager replaced on
    /// the instance of an engine's manager (`engine.context_manager.
    /// run_compaction = fake`): the pin's turn would call the replacement,
    /// the native turn calls the crate's manager, so the write is
    /// `UnbuiltError` rather than a value nothing reads.
    fn __setattr__(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        // A private step or state of the pin's manager the native one never
        // reads: refused whether or not an engine holds the manager.
        if let Ok(text) = name.extract::<&str>() {
            crate::surface::unbuilt::overrides::refuse_assignment(
                slf.as_any(),
                "protocore.runtime.context.manager",
                "ContextManager",
                text,
            )?;
        }

        if slf.borrow().engine_held.load(Ordering::Acquire)
            && let Ok(name) = name.extract::<String>()
            && !host_called(&name)
            && is_method(&slf.get_type(), &name)
        {
            return Err(replaced_method(&name));
        }
        crate::bind::adapters::llm::generic_setattr(slf.as_any(), name, Some(value))
    }

    fn __delattr__(slf: &Bound<'_, Self>, name: &Bound<'_, PyAny>) -> PyResult<()> {
        crate::bind::adapters::llm::generic_setattr(slf.as_any(), name, None)
    }

    /// Take a refreshed snapshot: the loop recalibrated the token estimate.
    fn update_rc(&mut self, rc: Bound<'_, PyAny>) -> PyResult<()> {
        self.core.update_rc(snapshot_of(&rc)?);
        self.rc = rc.unbind();
        Ok(())
    }

    // ---- discovered tools ---------------------------------------------------

    #[pyo3(signature = (name, *, group=String::new()))]
    fn discover_tool(&self, name: &str, group: String) -> bool {
        self.core.discover_tool(name, &group)
    }

    fn note_tool_used(&self, name: &str) {
        self.core.note_tool_used(name);
    }

    fn called_discovered_tool_names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.core.called_discovered_tool_names())
    }

    fn discovered_tool_names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.core.discovered_tool_names())
    }

    fn discovered_tool_last_used<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (name, tick) in self.core.discovered_tool_last_used() {
            out.set_item(name, tick)?;
        }
        Ok(out)
    }

    fn discovered_tool_state<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let rows = PyList::empty(py);
        for row in self.core.discovered_tool_state() {
            let item = PyDict::new(py);
            item.set_item("name", row.name)?;
            item.set_item("last_used", row.last_used)?;
            item.set_item("called", row.called)?;
            if let Some(group) = row.group {
                item.set_item("group", group)?;
            }
            rows.append(item)?;
        }
        Ok(rows)
    }

    #[pyo3(signature = (rows, *, replace=false))]
    fn restore_discovered_tools(&self, rows: &Bound<'_, PyAny>, replace: bool) -> PyResult<()> {
        let mut parsed = Vec::new();
        for row in rows.try_iter()? {
            parsed.push(row_of(&row?)?);
        }
        self.core.restore_discovered_tools(&parsed, replace);
        Ok(())
    }

    fn evict_discovered_tools<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.core.evict_discovered_tools())
    }

    fn discovered_tool_groups<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (name, group) in self.core.discovered_tool_groups() {
            out.set_item(name, group)?;
        }
        Ok(out)
    }

    fn loaded_tool_group_names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.core.loaded_tool_group_names())
    }

    // ---- assembly -----------------------------------------------------------

    /// Assemble the context bundle.
    #[pyo3(signature = (*, history, tools, skills_loaded=None, system_prompt_sections=None, skill_index_block=String::new()))]
    fn build_context(
        &self,
        py: Python<'_>,
        history: &Bound<'_, PyAny>,
        tools: &Bound<'_, PyAny>,
        skills_loaded: Option<&Bound<'_, PyAny>>,
        system_prompt_sections: Option<&Bound<'_, PyAny>>,
        skill_index_block: String,
    ) -> PyResult<Py<PyAny>> {
        let rc = self.core.rc();
        let budgets_obj = facade_attr(py, BUDGETS, "derive_budgets")?.call1((self.rc.bind(py),))?;
        let budgets = protocore::runtime::context::budgets::derive_budgets(&rc);
        let messages = PyTuple::new(py, history.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
        let language = match messages.len() {
            0 => cm::detect_active_language(None),
            n => cm::detect_active_language(Some(message_of(&messages.get_item(n - 1)?)?.as_ref())),
        };
        let mut sections: Vec<String> = match system_prompt_sections {
            Some(s) => s
                .try_iter()?
                .map(|x| x.and_then(|x| x.extract::<String>()))
                .collect::<PyResult<_>>()?,
            None => Vec::new(),
        };
        if !skill_index_block.is_empty() {
            sections.push(skill_index_block);
        }
        if let Some(skills) = skills_loaded {
            let mut owned: Vec<(String, String)> = Vec::new();
            for bundle in skills.try_iter()? {
                let bundle = bundle?;
                let name: String = bundle.getattr("manifest")?.getattr("name")?.extract()?;
                let body = bundle.getattr("body")?;
                let body: String = if body.is_truthy()? {
                    body.extract()?
                } else {
                    String::new()
                };
                owned.push((name, body));
            }
            let pairs: Vec<(&str, &str)> = owned
                .iter()
                .map(|(n, b)| (n.as_str(), b.as_str()))
                .collect();
            sections.extend(cm::loaded_skill_sections(&pairs, &budgets, &rc));
        }
        let bundle = PyContextBundle {
            system_prompt_sections: PyTuple::new(py, sections)?.into_any().unbind(),
            tools: PyTuple::new(py, tools.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
                .into_any()
                .unbind(),
            messages: messages.into_any().unbind(),
            active_language: PyString::new(py, language).into_any().unbind(),
            budgets: budgets_obj.unbind(),
        };
        Ok(Py::new(py, bundle)?.into_any())
    }

    // ---- gates --------------------------------------------------------------

    /// Calibrated estimate of the history available to this gate.
    fn current_prompt_tokens(&self, history: &Bound<'_, PyAny>) -> PyResult<i64> {
        Ok(self.core.current_prompt_tokens(&messages_of(history)?))
    }

    #[pyo3(signature = (history, *, overhead_tokens=0, current_tokens=None))]
    fn needs_compaction(
        &self,
        history: &Bound<'_, PyAny>,
        overhead_tokens: i64,
        current_tokens: Option<i64>,
    ) -> PyResult<bool> {
        let messages = match current_tokens {
            Some(_) => Vec::new(),
            None => messages_of(history)?,
        };
        Ok(self
            .core
            .needs_compaction(&messages, overhead_tokens, current_tokens))
    }

    #[pyo3(signature = (history, *, overhead_tokens=0, current_tokens=None))]
    fn needs_emergency_compaction(
        &self,
        history: &Bound<'_, PyAny>,
        overhead_tokens: i64,
        current_tokens: Option<i64>,
    ) -> PyResult<bool> {
        let messages = match current_tokens {
            Some(_) => Vec::new(),
            None => messages_of(history)?,
        };
        Ok(self
            .core
            .needs_emergency_compaction(&messages, overhead_tokens, current_tokens))
    }

    #[pyo3(signature = (history, compaction_state, *, force, protect_tail_from_index=None, llm_tiers=true))]
    fn has_proactive_work(
        &self,
        history: &Bound<'_, PyAny>,
        compaction_state: &Bound<'_, PyAny>,
        force: bool,
        protect_tail_from_index: Option<i64>,
        llm_tiers: bool,
    ) -> PyResult<bool> {
        let messages = messages_of(history)?;
        let state = state_of(compaction_state)?;
        self.core
            .has_proactive_work(&messages, &state, force, protect_tail_from_index, llm_tiers)
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    // ---- passes -------------------------------------------------------------

    /// A routine pass: the cascade under the routine profile.
    #[pyo3(signature = (*, history, compaction_state, tenant_id, model_name, observability=None, protect_tail_from_index=None, record_request=None, llm_tiers=true, overhead_tokens=0))]
    // The pin's keyword-only method, one parameter per keyword: pyo3 takes
    // a Python signature as the function's own parameters.
    #[allow(
        clippy::too_many_arguments,
        reason = "the pin's keyword-only signature, keyword for keyword"
    )]
    fn run_compaction(
        &self,
        py: Python<'_>,
        history: Py<PyAny>,
        compaction_state: Py<PyAny>,
        tenant_id: String,
        model_name: String,
        observability: Option<Py<PyAny>>,
        protect_tail_from_index: Option<i64>,
        record_request: Option<Py<PyAny>>,
        llm_tiers: bool,
        overhead_tokens: i64,
    ) -> PyResult<Py<PyAny>> {
        self.pass(
            py,
            PassArgs {
                history,
                state: compaction_state,
                model_name,
                observability,
                record_request,
                request: PassRequest {
                    tenant_id,
                    protect_tail_from_index,
                    llm_tiers,
                    overhead_tokens,
                    reactive: false,
                },
                forced: false,
            },
        )
    }

    /// An emergency pass: the same cascade, with units the census wrote off
    /// retried.
    #[pyo3(signature = (*, history, compaction_state, tenant_id, model_name, observability=None, protect_tail_from_index=None, record_request=None, reactive=false, llm_tiers=true, overhead_tokens=0))]
    // The pin's keyword-only method, one parameter per keyword: pyo3 takes
    // a Python signature as the function's own parameters.
    #[allow(
        clippy::too_many_arguments,
        reason = "the pin's keyword-only signature, keyword for keyword"
    )]
    fn force_compaction(
        &self,
        py: Python<'_>,
        history: Py<PyAny>,
        compaction_state: Py<PyAny>,
        tenant_id: String,
        model_name: String,
        observability: Option<Py<PyAny>>,
        protect_tail_from_index: Option<i64>,
        record_request: Option<Py<PyAny>>,
        reactive: bool,
        llm_tiers: bool,
        overhead_tokens: i64,
    ) -> PyResult<Py<PyAny>> {
        self.pass(
            py,
            PassArgs {
                history,
                state: compaction_state,
                model_name,
                observability,
                record_request,
                request: PassRequest {
                    tenant_id,
                    protect_tail_from_index,
                    llm_tiers,
                    overhead_tokens,
                    reactive,
                },
                forced: true,
            },
        )
    }
}

/// Whether `name` is a method of `cls` (not a dunder, not a property).
fn is_method(cls: &Bound<'_, pyo3::types::PyType>, name: &str) -> bool {
    !name.starts_with("__")
        && cls
            .getattr(name)
            .is_ok_and(|attr| attr.is_callable() && !attr.hasattr("__set__").unwrap_or(true))
}

/// Whether `attr`, as the class keeps it, is a method (not a property).
fn is_method_value(attr: &Bound<'_, PyAny>) -> bool {
    attr.is_callable() && !attr.hasattr("__set__").unwrap_or(true)
}

/// The manager's methods as the extension defined them, taken from the
/// class's own `__dict__` when the module is registered, before any host
/// code can write to the class.
static ORIGINAL_METHODS: PyOnceLock<Vec<(String, Py<PyAny>)>> = PyOnceLock::new();

fn original_methods(py: Python<'_>) -> PyResult<&'static [(String, Py<PyAny>)]> {
    ORIGINAL_METHODS
        .get_or_try_init(py, || {
            let base = py.get_type::<PyContextManager>();
            let own = base.getattr("__dict__")?;
            let mut methods = Vec::new();
            for name in own.call_method0("keys")?.try_iter()? {
                let name: String = name?.extract()?;
                let value = own.get_item(&name)?;
                if !name.starts_with("__") && is_method_value(&value) {
                    methods.push((name, value.unbind()));
                }
            }
            Ok(methods)
        })
        .map(Vec::as_slice)
}

/// What `cls` holds under `name` as a class lookup finds it, without
/// binding it: the first `__dict__` along the MRO that has the name.
fn class_value<'py>(
    cls: &Bound<'py, pyo3::types::PyType>,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    for klass in cls.getattr("__mro__")?.try_iter()? {
        let own = klass?.getattr("__dict__")?;
        if own.contains(name)? {
            return Ok(Some(own.get_item(name)?));
        }
    }
    Ok(None)
}

/// The methods a turn calls on the engine's manager object when the host
/// replaced them (`query.py:2836`, `:2945-2949`, `:6074`): the turn's
/// compaction goes through the host's manager then
/// (`EngineHost::host_manager`).
pub(crate) const HOSTED_METHODS: [&str; 3] =
    ["force_compaction", "run_compaction", "has_proactive_work"];

/// The method a turn calls on the engine's manager object for every request
/// when the host replaced it (`query.py:2713`, `:2759`, `:4967`, `:6573`):
/// the round's context is then the bundle it returns
/// (`EngineHost::host_build_context`).
pub(crate) const HOST_BUILT: &str = "build_context";

/// The extension's methods `cls` no longer resolves to the extension's
/// own: written on the class (`ContextManager.run_compaction = f`), on a
/// base of a subclass, or redefined by a subclass.
fn replaced_on_class_all(cls: &Bound<'_, pyo3::types::PyType>) -> PyResult<Vec<String>> {
    let mut out = Vec::new();
    for (name, original) in original_methods(cls.py())? {
        // The pin's signature put a Python function over the native method
        // (`surface::facade_signatures`): it is still the class's own.
        let unchanged = class_value(cls, name)?.is_some_and(|value| {
            value.is(original)
                || value
                    .getattr_opt("__protocore_native__")
                    .ok()
                    .flatten()
                    .is_some_and(|native| native.is(original))
        });
        if !unchanged {
            out.push(name.clone());
        }
    }
    Ok(out)
}

/// Whether the turn calls `name` on the engine's manager object when the
/// host replaced it: one of [`HOSTED_METHODS`], or [`HOST_BUILT`].
fn host_called(name: &str) -> bool {
    name == HOST_BUILT || HOSTED_METHODS.contains(&name)
}

/// The first replaced method of `cls` the turn does not call through the
/// host (one of [`HOSTED_METHODS`] or [`HOST_BUILT`] is carried).
fn replaced_on_class(cls: &Bound<'_, pyo3::types::PyType>) -> PyResult<Option<String>> {
    Ok(replaced_on_class_all(cls)?
        .into_iter()
        .find(|name| !host_called(name)))
}

/// What a turn opened on an engine's manager calls through the host
/// ([`PyContextManager::settle_for_turn`]).
pub(crate) struct TurnHosting {
    /// The compaction passes: one of [`HOSTED_METHODS`] is replaced.
    pub(crate) compaction: bool,
    /// The round's context: [`HOST_BUILT`] is replaced.
    pub(crate) build_context: bool,
}

fn replaced_method(name: &str) -> PyErr {
    crate::surface::unbuilt::UnbuiltError::new_err(format!(
        "{MODULE}.ContextManager.{name} replaced on an engine's manager or on its class is not \
         built yet: the native turn calls the crate's manager directly, not the method on this \
         object (only build_context, force_compaction, run_compaction and has_proactive_work \
         are called through the host)"
    ))
}

impl PyContextManager {
    /// Hand `obj` to an engine (`engine.context_manager = obj`, or the
    /// object made over the engine's own manager): refused when a method is
    /// already replaced on the instance or redefined by a subclass, which
    /// the native turn would not call; from now on such a replacement is
    /// refused when it is made.
    pub(crate) fn hold_for_engine(obj: &Bound<'_, PyContextManager>) -> PyResult<()> {
        let cls = obj.get_type();
        if let Ok(dict) = obj.getattr("__dict__")
            && let Ok(dict) = dict.cast_into::<PyDict>()
        {
            for key in dict.keys() {
                if let Ok(name) = key.extract::<String>()
                    && !host_called(&name)
                    && is_method(&cls, &name)
                {
                    return Err(replaced_method(&name));
                }
            }
        }
        Self::refuse_replaced_on_class(&cls)?;
        obj.borrow().engine_held.store(true, Ordering::Release);
        Ok(())
    }

    /// A turn is opened on `manager` (the engine's manager object, when the
    /// engine made one) of class `cls` (its class, or `ContextManager`
    /// otherwise), settled in one pass over the class: refused when one of
    /// the extension's methods the turn does not call through the host was
    /// replaced on the class since - the pin's turn would call the
    /// replacement, the native turn calls the crate's manager; otherwise
    /// whether the turn's compaction goes through the host (one of
    /// [`HOSTED_METHODS`] replaced on the instance or the class) and whether
    /// its context does ([`HOST_BUILT`] replaced there, or redefined by a
    /// subclass). Cost: one `__dict__` lookup per method along a short MRO,
    /// once per turn.
    pub(crate) fn settle_for_turn(
        manager: Option<&Bound<'_, PyAny>>,
        cls: &Bound<'_, pyo3::types::PyType>,
    ) -> PyResult<TurnHosting> {
        let replaced = replaced_on_class_all(cls)?;
        if let Some(name) = replaced.iter().find(|name| !host_called(name)) {
            return Err(replaced_method(name));
        }
        let mut hosting = TurnHosting {
            compaction: replaced
                .iter()
                .any(|name| HOSTED_METHODS.contains(&name.as_str())),
            build_context: replaced.iter().any(|name| name == HOST_BUILT),
        };
        if let Some(manager) = manager
            && let Ok(dict) = manager.getattr("__dict__")
            && let Ok(dict) = dict.cast_into::<PyDict>()
        {
            for name in HOSTED_METHODS {
                hosting.compaction = hosting.compaction || dict.contains(name)?;
            }
            hosting.build_context = hosting.build_context || dict.contains(HOST_BUILT)?;
        }
        Ok(hosting)
    }

    /// Whether a turn calls the compaction of `manager` (the engine's
    /// manager object, when the engine made one) or of `cls` through the
    /// host: one of [`HOSTED_METHODS`] replaced on the instance or the
    /// class. Asked once when a turn opens.
    pub(crate) fn hosted_pass(
        manager: Option<&Bound<'_, PyAny>>,
        cls: &Bound<'_, pyo3::types::PyType>,
    ) -> PyResult<bool> {
        if let Some(manager) = manager
            && let Ok(dict) = manager.getattr("__dict__")
            && let Ok(dict) = dict.cast_into::<PyDict>()
        {
            for name in HOSTED_METHODS {
                if dict.contains(name)? {
                    return Ok(true);
                }
            }
        }
        Ok(replaced_on_class_all(cls)?
            .iter()
            .any(|name| HOSTED_METHODS.contains(&name.as_str())))
    }

    /// Whether the turn builds its context through the host:
    /// [`HOST_BUILT`] replaced on `manager` (the engine's manager object,
    /// when the engine made one) or on `cls`, or redefined by a subclass.
    /// Asked once when a turn opens.
    pub(crate) fn hosted_build_context(
        manager: Option<&Bound<'_, PyAny>>,
        cls: &Bound<'_, pyo3::types::PyType>,
    ) -> PyResult<bool> {
        if let Some(manager) = manager
            && let Ok(dict) = manager.getattr("__dict__")
            && let Ok(dict) = dict.cast_into::<PyDict>()
            && dict.contains(HOST_BUILT)?
        {
            return Ok(true);
        }
        Ok(replaced_on_class_all(cls)?
            .iter()
            .any(|name| name == HOST_BUILT))
    }

    /// Refused when one of the extension's methods the turn does not call
    /// through the host was replaced on `cls` or redefined by a subclass.
    pub(crate) fn refuse_replaced_on_class(cls: &Bound<'_, pyo3::types::PyType>) -> PyResult<()> {
        match replaced_on_class(cls)? {
            Some(name) => Err(replaced_method(&name)),
            None => Ok(()),
        }
    }

    /// The Python object over a manager the crate already holds (an
    /// engine's own, `engine.context_manager`), with the objects the pin's
    /// constructor would have been given.
    pub(crate) fn from_native(
        py: Python<'_>,
        core: Arc<ContextManager>,
        rc: Bound<'_, PyAny>,
        blob_store: Bound<'_, PyAny>,
        compaction_llm: Bound<'_, PyAny>,
        prompts: Bound<'_, PyAny>,
        tool_roles: Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let token_estimator = facade_attr(py, COMPACTION, "TokenEstimator")?.call0()?;
        Ok(Self {
            core,
            rc: rc.unbind(),
            blob_store: blob_store.unbind(),
            compaction_llm: compaction_llm.unbind(),
            prompts: prompts.unbind(),
            tool_roles: tool_roles.unbind(),
            token_estimator: token_estimator.unbind(),
            engine_held: AtomicBool::new(false),
        })
    }

    fn pass(&self, py: Python<'_>, args: PassArgs) -> PyResult<Py<PyAny>> {
        let body = PassCall {
            core: self.core.clone(),
            llm: self.compaction_llm.clone_ref(py),
            prompts: self.core.prompts().cloned(),
            held: Held {
                rc: self.rc.clone_ref(py),
                blob_store: self.blob_store.clone_ref(py),
                tool_roles: self.tool_roles.clone_ref(py),
                prompts: self.prompts.clone_ref(py),
            },
            args,
            read: None,
        };
        Ok(host_awaitable(py, Box::new(body))?.into_any())
    }
}

// ---- ContextBundle ------------------------------------------------------------

const BUNDLE_FIELDS: [&str; 5] = [
    "system_prompt_sections",
    "tools",
    "messages",
    "active_language",
    "budgets",
];

/// Output of `ContextManager.build_context`: a frozen record.
#[pyclass(
    name = "ContextBundle",
    module = "protocore.runtime.context.manager",
    frozen
)]
pub(crate) struct PyContextBundle {
    #[pyo3(get)]
    system_prompt_sections: Py<PyAny>,
    #[pyo3(get)]
    tools: Py<PyAny>,
    #[pyo3(get)]
    messages: Py<PyAny>,
    #[pyo3(get)]
    active_language: Py<PyAny>,
    #[pyo3(get)]
    budgets: Py<PyAny>,
}

crate::gc::gc_class!(PyContextBundle {
    traverse: [
        system_prompt_sections,
        tools,
        messages,
        active_language,
        budgets
    ]
});

impl PyContextBundle {
    fn fields(&self, py: Python<'_>) -> Vec<Py<PyAny>> {
        vec![
            self.system_prompt_sections.clone_ref(py),
            self.tools.clone_ref(py),
            self.messages.clone_ref(py),
            self.active_language.clone_ref(py),
            self.budgets.clone_ref(py),
        ]
    }
}

#[pymethods]
impl PyContextBundle {
    #[new]
    fn new(
        system_prompt_sections: Py<PyAny>,
        tools: Py<PyAny>,
        messages: Py<PyAny>,
        active_language: Py<PyAny>,
        budgets: Py<PyAny>,
    ) -> Self {
        Self {
            system_prompt_sections,
            tools,
            messages,
            active_language,
            budgets,
        }
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, BUNDLE_FIELDS)?.unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        PyTuple::new(py, self.fields(py))?.hash()
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: pyo3::pyclass::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        super::common::fields_richcmp(slf, other, op, |s, py| s.fields(py))
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        super::common::fields_repr(py, "ContextBundle", &BUNDLE_FIELDS, &self.fields(py))
    }
}

// ---- the compaction state of the host -----------------------------------------

/// The crate's state read off the host's `CompactionState` (any object with
/// its five fields).
pub(crate) fn state_of(obj: &Bound<'_, PyAny>) -> PyResult<CompactionState> {
    let mut state = CompactionState {
        retry_count: obj.getattr("retry_count")?.extract()?,
        reactive_retry_count: obj.getattr("reactive_retry_count")?.extract()?,
        ..CompactionState::default()
    };
    for id in obj.getattr("summarised_turn_ids")?.try_iter()? {
        state.summarised_turn_ids.insert(id?.extract()?);
    }
    for r in obj.getattr("blob_refs_created")?.try_iter()? {
        state.blob_refs_created.push(r?.extract()?);
    }
    // A dict, or the engine's own mapping (`engine.compaction_state`).
    let failed = obj.getattr("failed_anchor_keys")?;
    for key in failed.try_iter()? {
        let key = key?;
        let count = failed.get_item(&key)?;
        state
            .failed_anchor_keys
            .insert(key.extract()?, count.extract()?);
    }
    Ok(state)
}

/// Write what a pass changed back into the host's state object: the counters
/// assigned, the containers changed in place.
///
/// Tier 2 hands the state new `summarised_turn_ids` and `failed_anchor_keys`
/// objects, as the pin's tier assigns them; without it the fold's ids are
/// added to the set the state holds.
fn write_state(
    obj: &Bound<'_, PyAny>,
    before: &CompactionState,
    after: &CompactionState,
    tier2_ran: bool,
) -> PyResult<()> {
    let py = obj.py();
    if after.retry_count != before.retry_count {
        obj.setattr("retry_count", after.retry_count)?;
    }
    if after.reactive_retry_count != before.reactive_retry_count {
        obj.setattr("reactive_retry_count", after.reactive_retry_count)?;
    }
    if after.blob_refs_created.len() > before.blob_refs_created.len() {
        let added = &after.blob_refs_created[before.blob_refs_created.len()..];
        obj.getattr("blob_refs_created")?
            .call_method1("extend", (PyList::new(py, added)?,))?;
    }
    if tier2_ran {
        obj.setattr(
            "summarised_turn_ids",
            pyo3::types::PySet::new(py, &after.summarised_turn_ids)?,
        )?;
        obj.setattr("failed_anchor_keys", counts(py, &after.failed_anchor_keys)?)?;
        return Ok(());
    }
    if after.summarised_turn_ids != before.summarised_turn_ids {
        let held = obj.getattr("summarised_turn_ids")?;
        let mut removed: Vec<&String> = before
            .summarised_turn_ids
            .difference(&after.summarised_turn_ids)
            .collect();
        removed.sort();
        for id in removed {
            held.call_method1("discard", (id,))?;
        }
        let mut added: Vec<&String> = after
            .summarised_turn_ids
            .difference(&before.summarised_turn_ids)
            .collect();
        added.sort();
        for id in added {
            held.call_method1("add", (id,))?;
        }
    }
    if after.failed_anchor_keys != before.failed_anchor_keys {
        let held = obj.getattr("failed_anchor_keys")?;
        held.call_method0("clear")?;
        for (k, v) in &after.failed_anchor_keys {
            held.set_item(k, v)?;
        }
    }
    Ok(())
}

// ---- results ------------------------------------------------------------------

fn counts<'py>(
    py: Python<'py>,
    map: &indexmap::IndexMap<String, i64>,
) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    for (k, v) in map {
        out.set_item(k, v)?;
    }
    Ok(out)
}

fn result<'py>(
    py: Python<'py>,
    class: &str,
    kwargs: &Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, COMPACTION, class)?.call((), Some(kwargs))
}

fn tier1_py<'py>(py: Python<'py>, r: &Tier1Result) -> PyResult<Bound<'py, PyAny>> {
    let k = PyDict::new(py);
    k.set_item("tokens_freed", r.tokens_freed)?;
    k.set_item("blob_refs_created", PyTuple::new(py, &r.blob_refs_created)?)?;
    k.set_item("messages_modified", r.messages_modified)?;
    k.set_item("masked_by_age", r.masked_by_age)?;
    result(py, "Tier1Result", &k)
}

fn tier2_py<'py>(py: Python<'py>, r: &Tier2Result) -> PyResult<Bound<'py, PyAny>> {
    let k = PyDict::new(py);
    k.set_item("turns_summarised", r.turns_summarised)?;
    k.set_item("tokens_freed", r.tokens_freed)?;
    k.set_item("units_attempted", r.units_attempted)?;
    k.set_item("failures", counts(py, &r.failures)?)?;
    k.set_item("recovered", counts(py, &r.recovered)?)?;
    result(py, "Tier2Result", &k)
}

fn tier3_py<'py>(py: Python<'py>, r: &Tier3Result) -> PyResult<Bound<'py, PyAny>> {
    let k = PyDict::new(py);
    k.set_item("spans_folded", r.spans_folded)?;
    k.set_item("messages_folded", r.messages_folded)?;
    k.set_item("tokens_freed", r.tokens_freed)?;
    k.set_item("spans_attempted", r.spans_attempted)?;
    k.set_item("failures", counts(py, &r.failures)?)?;
    result(py, "Tier3Result", &k)
}

fn floor_py<'py>(py: Python<'py>, r: &FloorResult) -> PyResult<Bound<'py, PyAny>> {
    let k = PyDict::new(py);
    k.set_item("messages_dropped", r.messages_dropped)?;
    k.set_item("tokens_freed", r.tokens_freed)?;
    k.set_item("reached", r.reached)?;
    result(py, "FloorResult", &k)
}

/// The facade's `CompactionAttempt` of the crate's.
pub(crate) fn attempt_py(py: Python<'_>, a: &CompactionAttempt) -> PyResult<Py<PyAny>> {
    let k = PyDict::new(py);
    k.set_item(
        "tier1",
        a.tier1.as_ref().map(|r| tier1_py(py, r)).transpose()?,
    )?;
    k.set_item(
        "tier2",
        a.tier2.as_ref().map(|r| tier2_py(py, r)).transpose()?,
    )?;
    k.set_item(
        "tier3",
        a.tier3.as_ref().map(|r| tier3_py(py, r)).transpose()?,
    )?;
    k.set_item(
        "floor",
        a.floor.as_ref().map(|r| floor_py(py, r)).transpose()?,
    )?;
    k.set_item("tokens_before", a.tokens_before)?;
    k.set_item("tokens_after", a.tokens_after)?;
    k.set_item("prompt_before", a.prompt_before)?;
    k.set_item("prompt_after", a.prompt_after)?;
    k.set_item("trigger_tokens", a.trigger_tokens)?;
    k.set_item("configured_trigger_tokens", a.configured_trigger_tokens)?;
    k.set_item("trigger_limited_by", &a.trigger_limited_by)?;
    k.set_item("target_tokens", a.target_tokens)?;
    k.set_item("fixed_tokens", a.fixed_tokens)?;
    k.set_item("ledger_tokens", a.ledger_tokens)?;
    k.set_item("outcome", &a.outcome)?;
    Ok(result(py, "CompactionAttempt", &k)?.unbind())
}

/// `CompactionExhaustedError(message)`, chained to the tier's exception.
fn exhausted(py: Python<'_>, message: &str, cause: Option<&TierFailure>) -> PyErr {
    let error = match facade_attr(py, COMPACTION, "CompactionExhaustedError")
        .and_then(|c| c.call1((message,)))
    {
        Ok(error) => error,
        Err(error) => return error,
    };
    if let Some(cause) = cause {
        let cause = match cause {
            TierFailure::Port(e) => port_error_into_py(py, e),
            TierFailure::Crate(class, text) => {
                let (module, name) = class.rsplit_once('.').unwrap_or(("builtins", "Exception"));
                match py
                    .import(module)
                    .and_then(|m| m.getattr(name))
                    .and_then(|c| c.call1((text.as_str(),)))
                {
                    Ok(v) => PyErr::from_value(v),
                    Err(e) => e,
                }
            }
        };
        let _ = error.setattr("__cause__", cause.value(py));
    }
    PyErr::from_value(error)
}

// ---- the coroutine ------------------------------------------------------------

struct PassArgs {
    history: Py<PyAny>,
    state: Py<PyAny>,
    model_name: String,
    observability: Option<Py<PyAny>>,
    record_request: Option<Py<PyAny>>,
    request: PassRequest,
    forced: bool,
}

struct PassRead {
    history: Arc<HostHistory>,
    replaced: Replaced,
    host: Arc<HostArgs>,
    state: CompactionState,
    model: Option<HostModel>,
    ports: protocore::ports::Ports,
}

struct PassCall {
    core: Arc<ContextManager>,
    llm: Py<PyAny>,
    prompts: Option<Arc<dyn PromptTemplateProvider>>,
    /// What the manager was built with, for the tiers the host replaced.
    held: Held,
    args: PassArgs,
    read: Option<PassRead>,
}

/// The objects the manager was built with.
struct Held {
    rc: Py<PyAny>,
    blob_store: Py<PyAny>,
    tool_roles: Py<PyAny>,
    prompts: Py<PyAny>,
}

/// What the pass hands back, made Python objects on the loop's thread.
struct PassDone {
    history_obj: Py<PyAny>,
    history: Arc<HostHistory>,
    view: Vec<Arc<protocore::contracts::types::Message>>,
    state_obj: Py<PyAny>,
    before: CompactionState,
    after: CompactionState,
    tier2_ran: bool,
    outcome: Result<CompactionAttempt, (String, Option<TierFailure>)>,
}

impl IntoPy for PassDone {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if self.history.changed(&self.view) {
            let items = self.history.answer(py, &self.view)?;
            self.history_obj
                .bind(py)
                .set_item(PySlice::full(py), PyList::new(py, items)?)?;
        }
        write_state(
            self.state_obj.bind(py),
            &self.before,
            &self.after,
            self.tier2_ran,
        )?;
        match self.outcome {
            Ok(attempt) => attempt_py(py, &attempt),
            Err((message, cause)) => Err(exhausted(py, &message, cause.as_ref())),
        }
    }
}

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err("a compaction pass emits no events"))
}

impl TurnBody for PassCall {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let a = &self.args;
        let history = HostHistory::read(a.history.bind(py))?;
        let state = state_of(a.state.bind(py))?;
        let llm = self.llm.bind(py);
        let model = if llm.is_none() {
            None
        } else {
            Some(HostModel::read(
                llm,
                a.record_request.as_ref().map(|r| r.bind(py)),
                a.observability.as_ref().map(|o| o.bind(py)),
                self.prompts.clone(),
                a.model_name.clone(),
            )?)
        };
        let port_llm = match &model {
            Some(m) => m.llm.clone(),
            None => detect::llm_provider(&py.None().into_bound(py)),
        };
        let ports = ports_with(py, port_llm, self.core.blob_store().clone());
        let history = Arc::new(history);
        let host = Arc::new(HostArgs {
            history: a.history.clone_ref(py),
            state: a.state.clone_ref(py),
            rc: self.held.rc.clone_ref(py),
            blob_store: self.held.blob_store.clone_ref(py),
            tool_roles: self.held.tool_roles.clone_ref(py),
            llm: self.llm.clone_ref(py),
            prompts: self.held.prompts.clone_ref(py),
            model_name: a.model_name.clone(),
            observability: a.observability.as_ref().map(|o| o.clone_ref(py)),
            record_request: a.record_request.as_ref().map(|r| r.clone_ref(py)),
            read: history.clone(),
        });
        self.read = Some(PassRead {
            history,
            replaced: Replaced::read(py)?,
            host,
            state,
            model,
            ports,
        });
        Ok(())
    }

    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let PassCall {
            core, args, read, ..
        } = *self;
        let read = read.expect("admitted");
        Box::pin(async move {
            let cx = cx_of(&drive, read.ports.clone(), &args.request.tenant_id);
            let model = read.model.as_ref().map(|m| m.for_drive(&drive));
            let mut view = read.history.messages.clone();
            let mut state = read.state.clone();
            let tiers = Hosted {
                replaced: read.replaced,
                host: read.host,
                recording: Recording::default(),
            };
            let result = core
                .pass_with(
                    &tiers,
                    &cx,
                    PassTarget {
                        history: &mut view,
                        state: &mut state,
                        model: model.as_ref(),
                    },
                    &args.request,
                    args.forced,
                )
                .await;
            let tier2_ran = tiers
                .recording
                .tier2_ran
                .load(std::sync::atomic::Ordering::SeqCst);
            let outcome = match result {
                Ok(attempt) => Ok(attempt),
                Err(PassError::Exhausted { message, cause }) => Err((message, cause)),
                Err(PassError::Port(error)) => return Err(TurnFailure::Port(error)),
            };
            Ok(Some(Box::new(PassDone {
                history_obj: args.history,
                history: read.history,
                view,
                state_obj: args.state,
                before: read.state,
                after: state,
                tier2_ran,
                outcome,
            }) as Box<dyn IntoPy>))
        })
    }
}

/// The crate's tiers, noting whether tier 2 returned.
#[derive(Default)]
pub(super) struct Recording {
    pub(super) tier2_ran: std::sync::atomic::AtomicBool,
}

impl PassTiers for Recording {
    fn tier1<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        threshold: i64,
        options: &'a Tier1Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier1Result, CompactionError>> {
        NativeTiers.tier1(args, history, threshold, options, ledger)
    }

    fn tier2<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a Tier2Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier2Result, CompactionError>> {
        Box::pin(async move {
            let result = NativeTiers
                .tier2(args, history, model, state, options, ledger)
                .await;
            if result.is_ok() {
                self.tier2_ran
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            result
        })
    }

    fn fold<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a FoldOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier3Result, CompactionError>> {
        NativeTiers.fold(args, history, model, state, options, ledger)
    }

    fn floor<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        free_target_tokens: i64,
        options: &'a FloorOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<FloorResult, CompactionError>> {
        NativeTiers.floor(args, history, free_target_tokens, options, ledger)
    }
}

/// `detect_active_language(latest_message)`.
#[pyfunction]
fn detect_active_language(latest_message: Option<&Bound<'_, PyAny>>) -> PyResult<&'static str> {
    match latest_message {
        Some(m) if !m.is_none() => Ok(cm::detect_active_language(Some(message_of(m)?.as_ref()))),
        _ => Ok(cm::detect_active_language(None)),
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_class::<PyContextManager>()?;
    // Taken before any host code runs, so a later write to the class is seen.
    original_methods(m.py())?;
    ns.add_class::<PyContextBundle>()?;
    crate::bind::leaves::add_function(&ns, MODULE, wrap_pyfunction!(detect_active_language, &ns)?)?;
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)
}

/// The module's logger, made when the facade module first imports it.
fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (MODULE,))?
                .unbind(),
        ),
        _ => None,
    })
}
