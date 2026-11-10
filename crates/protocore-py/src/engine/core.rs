// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `QueryEngineCore`: the native engine object the facade's `QueryEngine`
//! subclasses.
//!
//! * **Ports.** The constructor's collaborators are kept twice: the Python
//!   object itself (so `engine.llm is provider` holds) and the port made of
//!   it, in an `ArcSwap<Ports>` the turn reads at each call. Assigning a
//!   port (`engine.llm = other`, 128 times in the pin's tests) classifies
//!   the object again and swaps it in; a running turn sees it at its next
//!   call, as the pin reads `self.llm` when it makes the request.
//! * **Host attributes.** The class has a real `__dict__`. `__setattr__`
//!   and `__delattr__` keep a bit per name of `pin_surface::MASKED` (what
//!   only a host sets, and the methods tests replace on an instance), so the
//!   turn tests one atomic word where the pin calls `getattr(engine, name,
//!   None)`.
//! * **Stop.** `stop()` sets `_stop_requested` and, called from another
//!   task than the one driving the turn, cancels that task - the pin's
//!   `stop()` word for word. `_current_turn_task` is a real attribute: a test
//!   may write it by hand and expect `stop()` to cancel that task.
//! * **Not built yet.** A member of the pin's `QueryEngine` this object does
//!   not have raises `UnbuiltError` naming it; a name only a host sets
//!   raises `AttributeError` while it is not set, as on the pin.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pyo3::exceptions::{PyAttributeError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};

use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::Ports;
use protocore::runtime::query_engine::snapshot::EngineSnapshot;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};

use crate::bind::adapters::llm::PyInMemoryLLMProvider;
use crate::bind::adapters::stores::{
    PyInMemoryBlobStore, PyInMemoryEventStream, PyInMemoryHookManager,
};
use crate::bind::contracts_core::run_state::{PyRunScopedState, native_handle};
use crate::compat::convert::{FromHost, ToHost};
use crate::compat::detect;
use crate::rt::turn_stream::TurnStream;
use crate::surface::unbuilt::UnbuiltError;
use protocore::ports::drive::EventStream;
use protocore::ports::hooks::HookManager;
use protocore::ports::llm::LlmProvider;
use protocore::ports::stores::BlobStore;
use protocore::runtime::loop_state::LoopState;

use super::convert::config_to_native;
use super::history::EngineHistory;
use super::host::BindingHost;
use super::pin_surface::{HOST_ONLY, MASKED, PIN_MEMBERS};
use super::slot_attrs;
use super::stop::StopEvent;
use super::turn::EngineTurn;

/// What the binding keeps beside the crate's engine, shared with the
/// engine's host seam ([`super::host::BindingHost`]).
pub(crate) struct EngineCell {
    /// One bit per name of `MASKED` the host has set on the engine.
    pub(crate) host_mask: AtomicU64,
    /// `_current_turn_task`: the task driving the turn.
    pub(crate) current_task: LevelLock<Option<Py<PyAny>>>,
}

impl EngineCell {
    /// Whether the host set `name` on the engine (a name of `MASKED`).
    pub(crate) fn host_has(&self, name: &str) -> bool {
        mask_bit(name).is_some_and(|bit| self.host_mask.load(Ordering::Acquire) & (1 << bit) != 0)
    }

    pub(crate) fn set_current_task(&self, task: Option<Py<PyAny>>) {
        // The previous task is released after the lock.
        let previous = self.current_task.with(|t| std::mem::replace(t, task));
        drop(previous);
    }
}

/// Whether `obj` is exactly `T` with nothing set on the instance: then the
/// port is the native object behind it, not calls into Python. A subclass,
/// or an instance with a method replaced on it, stays a host object.
fn plain_native<'a, 'py, T: pyo3::PyClass + pyo3::type_object::PyTypeInfo>(
    obj: &'a Bound<'py, PyAny>,
) -> Option<&'a Bound<'py, T>> {
    let native = obj.cast::<T>().ok()?;
    if !obj.get_type().is(obj.py().get_type::<T>()) {
        return None;
    }
    let empty = obj
        .getattr("__dict__")
        .ok()
        .and_then(|d| d.len().ok())
        .is_none_or(|n| n == 0);
    empty.then_some(native)
}

/// The engine's LLM port of `obj`.
fn llm_port(obj: &Bound<'_, PyAny>) -> Arc<dyn LlmProvider> {
    match plain_native::<PyInMemoryLLMProvider>(obj) {
        Some(native) => native.borrow().native(),
        None => detect::llm_provider(obj),
    }
}

/// The engine's blob store port of `obj`.
fn blob_port(obj: &Bound<'_, PyAny>) -> Arc<dyn BlobStore> {
    match plain_native::<PyInMemoryBlobStore>(obj) {
        Some(native) => native.borrow().native(),
        None => detect::blob_store(obj),
    }
}

/// The engine's event stream port of `obj`.
fn events_port(obj: &Bound<'_, PyAny>) -> Arc<dyn EventStream> {
    match plain_native::<PyInMemoryEventStream>(obj) {
        Some(native) => Arc::new(native.borrow().core.clone()),
        None => detect::event_stream(obj),
    }
}

/// The engine's hook manager port of `obj`.
fn hooks_port(obj: &Bound<'_, PyAny>) -> Arc<dyn HookManager> {
    match plain_native::<PyInMemoryHookManager>(obj) {
        Some(native) => Arc::new(native.borrow().core.clone()),
        None => detect::hook_manager(obj),
    }
}

/// The name of the object's class, for the messages the pin's object
/// model would give.
fn class_name(obj: &Bound<'_, QueryEngineCore>) -> String {
    obj.get_type()
        .name()
        .map(|n| n.to_string())
        .unwrap_or_else(|_| "QueryEngine".to_string())
}

fn mask_bit(name: &str) -> Option<u32> {
    MASKED.iter().find(|(n, _)| *n == name).map(|(_, bit)| *bit)
}

/// The keys of `objects`: the Python object behind each slot.
const LLM: &str = "llm";
const TOOLS: &str = "tools";
const EVENTS: &str = "events";
const HOOKS: &str = "hooks";
const SKILLS: &str = "skills";
const BLOBS: &str = "blobs";
const PROVIDER_CHAIN: &str = "provider_chain";
const BACKGROUND_POOL: &str = "background_pool";
const LIFECYCLE_HOOKS: &str = "lifecycle_hooks";
const TOOL_SAFETY_POLICIES: &str = "tool_safety_policies";
const TOOL_OUTCOME_STORE: &str = "tool_outcome_store";
const COMPACTION_LLM: &str = "compaction_llm";
const TURN_POLICIES: &str = "turn_policies";
const CONFIG: &str = "config";
const RUN_STATE: &str = "run_state";
const HISTORY: &str = "history";

#[pyclass(
    frozen,
    dict,
    weakref,
    subclass,
    module = "protocore._rs",
    name = "QueryEngineCore"
)]
pub(crate) struct QueryEngineCore {
    /// The crate's engine: ports, config, state, the stop flag, the turn.
    pub(crate) engine: QueryEngine,
    pub(crate) cell: Arc<EngineCell>,
    objects: Py<PyDict>,
    stop_event: Py<StopEvent>,
}

impl QueryEngineCore {
    fn object(&self, py: Python<'_>, slot: &str) -> PyResult<Py<PyAny>> {
        Ok(self
            .objects
            .bind(py)
            .get_item(slot)?
            .map(Bound::unbind)
            .unwrap_or_else(|| py.None()))
    }

    fn rcu(&self, f: impl Fn(&mut Ports)) {
        self.engine.ports_cell().rcu(|cur| {
            let mut next = (**cur).clone();
            f(&mut next);
            next
        });
    }

    /// Put `obj` in `slot`: classify it into its port and swap it in.
    fn put(&self, slot: &str, obj: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = obj.py();
        match slot {
            LLM => {
                let p = llm_port(obj);
                self.engine
                    .ports_cell()
                    .rcu(|cur| Arc::new(cur.with_llm(p.clone())));
            }
            TOOLS => {
                let p = detect::tool_registry(obj);
                self.rcu(|n| n.tools = p.clone());
            }
            EVENTS => {
                let p = events_port(obj);
                self.rcu(|n| n.events = p.clone());
            }
            HOOKS => {
                let p = hooks_port(obj);
                self.rcu(|n| n.hooks = p.clone());
            }
            SKILLS => {
                let p = detect::skill_store(obj);
                self.rcu(|n| n.skills = p.clone());
            }
            BLOBS => {
                let p = blob_port(obj);
                self.rcu(|n| n.blobs = p.clone());
            }
            PROVIDER_CHAIN => {
                let p = (!obj.is_none()).then(|| detect::provider_chain(obj));
                self.rcu(|n| n.provider_chain = p.clone());
            }
            BACKGROUND_POOL => {
                let p = (!obj.is_none()).then(|| detect::background_pool(obj));
                self.rcu(|n| n.background_pool = p.clone());
            }
            LIFECYCLE_HOOKS => {
                let p = (!obj.is_none()).then(|| detect::lifecycle_registry(obj));
                self.rcu(|n| n.lifecycle_hooks = p.clone());
            }
            TOOL_OUTCOME_STORE => {
                let p = (!obj.is_none()).then(|| detect::tool_outcome_store(obj));
                self.rcu(|n| n.tool_outcome_store = p.clone());
            }
            TOOL_SAFETY_POLICIES => {
                // `None` (the core's defaults) and `()` (none) are told apart
                // by the object kept; the ports hold what is listed.
                let listed: Vec<_> = if obj.is_none() {
                    Vec::new()
                } else {
                    obj.try_iter()?
                        .map(|p| p.map(|p| detect::tool_safety_policy(&p)))
                        .collect::<PyResult<_>>()?
                };
                let listed: Arc<[_]> = Arc::from(listed);
                self.rcu(|n| n.tool_safety_policies = listed.clone());
            }
            COMPACTION_LLM => {
                let p = llm_port(obj);
                self.rcu(|n| n.compaction_provider = Some(p.clone()));
            }
            CONFIG => self.engine.set_config(config_to_native(obj)?),
            RUN_STATE => {
                // The crate's handle of a native `RunScopedState` is the same
                // `Arc` for as long as the Python object lives; a host's own
                // object stays the host's.
                if let Ok(state) = obj.cast::<PyRunScopedState>() {
                    self.engine.set_run_state(native_handle(state)?);
                }
            }
            // Kept as the host's object: the turn's policy registry does not
            // take a Python registry yet.
            TURN_POLICIES => {}
            other => return Err(PyValueError::new_err(format!("no engine slot {other}"))),
        }
        self.objects.bind(py).set_item(slot, obj)
    }
}

/// `object.__setattr__(obj, name, value)` (`value` `None`: `__delattr__`).
fn generic_setattr(
    obj: &Bound<'_, PyAny>,
    name: &Bound<'_, PyString>,
    value: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let value_ptr = value.map_or(std::ptr::null_mut(), Bound::as_ptr);
    // SAFETY: both pointers are live for the call (borrowed from `Bound`s),
    // `value_ptr` may be null (delete), and the GIL is held.
    let status =
        unsafe { pyo3::ffi::PyObject_GenericSetAttr(obj.as_ptr(), name.as_ptr(), value_ptr) };
    if status < 0 {
        Err(PyErr::fetch(obj.py()))
    } else {
        Ok(())
    }
}

macro_rules! port_properties {
    ($($slot:ident: $get:ident, $set:ident;)*) => {
        #[pymethods]
        impl QueryEngineCore {
            $(
                #[getter]
                fn $get(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                    self.object(py, $slot)
                }

                #[setter]
                fn $set(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
                    self.put($slot, &value)
                }
            )*
        }
    };
}

port_properties! {
    LLM: llm, set_llm;
    TOOLS: tools, set_tools;
    EVENTS: events, set_events;
    HOOKS: hooks, set_hooks;
    SKILLS: skills, set_skills;
    BLOBS: blobs, set_blobs;
    PROVIDER_CHAIN: provider_chain, set_provider_chain;
    BACKGROUND_POOL: background_pool, set_background_pool;
    LIFECYCLE_HOOKS: lifecycle_hooks, set_lifecycle_hooks;
    TOOL_OUTCOME_STORE: tool_outcome_store, set_tool_outcome_store;
    COMPACTION_LLM: compaction_llm, set_compaction_llm;
    TURN_POLICIES: turn_policies, set_turn_policies;
    CONFIG: config, set_config;
}

#[pymethods]
impl QueryEngineCore {
    #[new]
    #[pyo3(signature = (
        *,
        config,
        llm_provider,
        tool_registry,
        event_stream,
        hook_manager,
        skill_store,
        blob_store,
        compaction_provider = None,
        provider_chain = None,
        background_pool = None,
        lifecycle_hooks = None,
        tool_safety_policies = None,
        compaction_providers = None,
        tool_outcome_store = None,
    ))]
    #[allow(
        clippy::too_many_arguments,
        reason = "the pin's constructor, keyword for keyword"
    )]
    fn new(
        py: Python<'_>,
        config: Bound<'_, PyAny>,
        llm_provider: Bound<'_, PyAny>,
        tool_registry: Bound<'_, PyAny>,
        event_stream: Bound<'_, PyAny>,
        hook_manager: Bound<'_, PyAny>,
        skill_store: Bound<'_, PyAny>,
        blob_store: Bound<'_, PyAny>,
        compaction_provider: Option<Bound<'_, PyAny>>,
        provider_chain: Option<Bound<'_, PyAny>>,
        background_pool: Option<Bound<'_, PyAny>>,
        lifecycle_hooks: Option<Bound<'_, PyAny>>,
        tool_safety_policies: Option<Bound<'_, PyAny>>,
        compaction_providers: Option<Bound<'_, PyAny>>,
        tool_outcome_store: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let compaction_providers = match compaction_providers {
            Some(p) if p.is_truthy()? => Some(p),
            _ => None,
        };
        let compaction_provider = compaction_provider.filter(|p| !p.is_none());
        if compaction_providers.is_some() && compaction_provider.is_some() {
            return Err(PyValueError::new_err(
                "pass compaction_provider or compaction_providers, not both",
            ));
        }
        if compaction_providers.is_some() {
            // The pin wraps them in a `SummariserLadder` falling back to the
            // run's provider; that ladder is not built yet.
            return Err(UnbuiltError::new_err(
                "protocore.runtime.query_engine.QueryEngine(compaction_providers=...) is not \
                 built yet: its native translation has not landed in this wheel",
            ));
        }
        let ports = Ports::new(
            llm_port(&llm_provider),
            detect::tool_registry(&tool_registry),
            events_port(&event_stream),
            hooks_port(&hook_manager),
            detect::skill_store(&skill_store),
            blob_port(&blob_store),
        );
        let native = QueryEngine::new(config_to_native(&config)?, ports)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        native.set_seams(EngineSeams {
            snapshot: Some(EngineSnapshot::shared()),
            ..EngineSeams::default()
        });
        let engine = Self {
            stop_event: Py::new(py, StopEvent::new(py, native.clone()))?,
            engine: native,
            cell: Arc::new(EngineCell {
                host_mask: AtomicU64::new(0),
                current_task: LevelLock::new(Level::Cell, None),
            }),
            objects: PyDict::new(py).unbind(),
        };
        let objects = engine.objects.bind(py);
        for (slot, obj) in [
            (CONFIG, &config),
            (LLM, &llm_provider),
            (TOOLS, &tool_registry),
            (EVENTS, &event_stream),
            (HOOKS, &hook_manager),
            (SKILLS, &skill_store),
            (BLOBS, &blob_store),
        ] {
            objects.set_item(slot, obj)?;
        }
        let none = py.None().into_bound(py);
        engine.put(PROVIDER_CHAIN, provider_chain.as_ref().unwrap_or(&none))?;
        engine.put(BACKGROUND_POOL, background_pool.as_ref().unwrap_or(&none))?;
        engine.put(LIFECYCLE_HOOKS, lifecycle_hooks.as_ref().unwrap_or(&none))?;
        engine.put(
            TOOL_OUTCOME_STORE,
            tool_outcome_store.as_ref().unwrap_or(&none),
        )?;
        let policies = match tool_safety_policies {
            Some(p) if !p.is_none() => {
                PyTuple::new(py, p.try_iter()?.collect::<PyResult<Vec<_>>>()?)?.into_any()
            }
            _ => none.clone(),
        };
        engine.put(TOOL_SAFETY_POLICIES, &policies)?;
        engine.put(
            COMPACTION_LLM,
            compaction_provider.as_ref().unwrap_or(&llm_provider),
        )?;
        objects.set_item(TURN_POLICIES, &none)?;
        // `self.run_state = RunScopedState(rc=config.rc)`, as the pin's
        // constructor makes it.
        engine.run_state(py)?;
        Ok(engine)
    }

    #[getter]
    fn tool_safety_policies(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.object(py, TOOL_SAFETY_POLICIES)
    }

    #[setter]
    fn set_tool_safety_policies(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.put(TOOL_SAFETY_POLICIES, &value)
    }

    /// `engine.run_state`: the `RunScopedState`, held by reference; made by
    /// the constructor (`RunScopedState(rc=config.rc)`).
    #[getter]
    fn run_state(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(found) = self.objects.bind(py).get_item(RUN_STATE)? {
            return Ok(found.unbind());
        }
        let rc = self.object(py, CONFIG)?.bind(py).getattr("rc")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("rc", rc)?;
        let made = py
            .import("protocore.contracts.run_state")?
            .getattr("RunScopedState")?
            .call((), Some(&kwargs))?;
        self.put(RUN_STATE, &made)?;
        Ok(made.unbind())
    }

    #[setter]
    fn set_run_state(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.put(RUN_STATE, &value)
    }

    /// `engine.rc`: the same object as `engine.config.rc`.
    #[getter]
    fn rc(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.object(py, CONFIG)?.bind(py).getattr("rc")?.unbind())
    }

    #[getter]
    fn _stop_requested(&self, py: Python<'_>) -> Py<StopEvent> {
        self.stop_event.clone_ref(py)
    }

    #[getter]
    fn stop_requested(&self) -> bool {
        self.engine.stop_requested()
    }

    /// `engine.history`: a live sequence over the crate's history (one
    /// object per engine).
    #[getter]
    fn history(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(found) = self.objects.bind(py).get_item(HISTORY)? {
            return Ok(found.unbind());
        }
        let made = Py::new(py, EngineHistory::new(py, self.engine.clone()))?.into_any();
        self.objects.bind(py).set_item(HISTORY, &made)?;
        Ok(made)
    }

    /// `engine.history = [...]`: the messages of the iterable, sized as
    /// they are set.
    #[setter]
    fn set_history(&self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<()> {
        let history = self.history(py)?;
        history
            .bind(py)
            .cast::<EngineHistory>()?
            .borrow()
            .assign(&value)
    }

    /// `engine.state`.
    #[getter]
    fn state(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.engine.state().to_host(py)
    }

    /// `engine.state = s`: a plain assignment, as on the pin.
    #[setter]
    fn set_state(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        let state = LoopState::from_host(&value)?;
        self.engine.with_state_host(|s| s.state = state);
        Ok(())
    }

    /// `transition_to(new_state)`: the pin's two checks (the loop-state
    /// module's own, with its exceptions), then the state.
    fn transition_to(&self, py: Python<'_>, new_state: Bound<'_, PyAny>) -> PyResult<()> {
        let module = py.import("protocore.runtime.loop_state")?;
        let current = self.engine.state().to_host(py)?;
        module
            .getattr("assert_transition")?
            .call1((current, &new_state))?;
        let pending = self.engine.with_state_host(|s| s.pending_interrupts.len());
        module
            .getattr("assert_awaiting_is_witnessed")?
            .call1((&new_state, pending))?;
        let state = LoopState::from_host(&new_state)?;
        self.engine.with_state_host(|s| s.state = state);
        Ok(())
    }

    /// `QueryEngine._REARM_PRESERVED_ATTRS`: what a re-arm keeps.
    #[classattr]
    #[pyo3(name = "_REARM_PRESERVED_ATTRS")]
    fn rearm_preserved_attrs(py: Python<'_>) -> PyResult<Py<pyo3::types::PyFrozenSet>> {
        Ok(pyo3::types::PyFrozenSet::new(
            py,
            protocore::runtime::query_engine::rearm::REARM_PRESERVED_ATTRS,
        )?
        .unbind())
    }

    /// `engine.turn_count`.
    #[getter]
    fn turn_count(&self) -> i64 {
        self.engine.turn_count()
    }

    #[setter]
    fn set_turn_count(&self, value: i64) {
        self.engine.with_state_host(|s| s.turn_count = value);
    }

    #[getter]
    fn is_terminal(&self) -> bool {
        self.engine.is_terminal()
    }

    #[getter]
    fn has_final_answer(&self) -> bool {
        self.engine.has_final_answer()
    }

    fn turn_id(&self) -> String {
        self.engine.turn_id()
    }

    #[getter]
    fn _current_turn_task(&self, py: Python<'_>) -> Py<PyAny> {
        self.cell
            .current_task
            .with(|t| t.as_ref().map(|t| t.clone_ref(py)))
            .unwrap_or_else(|| py.None())
    }

    #[setter(_current_turn_task)]
    fn set_current_turn_task(&self, value: Bound<'_, PyAny>) {
        self.cell
            .set_current_task((!value.is_none()).then(|| value.unbind()));
    }

    /// Request a graceful stop: set `_stop_requested`, and when called from
    /// another task than the one driving the turn, cancel that task so a
    /// blocking await is interrupted now. From within the driving task (the
    /// turn's own code, or the body of the `async for`) only the flag.
    fn stop(&self, py: Python<'_>) -> PyResult<()> {
        self.stop_event.get().set_now(py)?;
        let task = self
            .cell
            .current_task
            .with(|t| t.as_ref().map(|t| t.clone_ref(py)));
        let Some(task) = task else {
            return Ok(());
        };
        let task = task.bind(py);
        if task.call_method0("done")?.is_truthy()? {
            return Ok(());
        }
        let current = match py.import("asyncio")?.call_method0("current_task") {
            Ok(current) => Some(current),
            Err(err) if err.is_instance_of::<PyRuntimeError>(py) => None,
            Err(err) => return Err(err),
        };
        if current.is_some_and(|c| c.is(task)) {
            return Ok(());
        }
        task.call_method0("cancel")?;
        Ok(())
    }

    /// The native turn of `run(initial_message)`, as the bridge's stream.
    /// The host seam is (re)bound to this object first: the crate asks it
    /// for host attributes and tells it when the drive enters and leaves.
    #[pyo3(signature = (initial_message = None))]
    fn _open_turn(
        slf: &Bound<'_, Self>,
        initial_message: Option<Py<PyAny>>,
    ) -> PyResult<Py<TurnStream>> {
        let py = slf.py();
        let this = slf.get();
        let weak = py
            .import("weakref")?
            .getattr("ref")?
            .call1((slf,))?
            .unbind();
        this.engine
            .set_host(Box::new(BindingHost::new(this.cell.clone(), weak)));
        let config = this.object(py, CONFIG)?;
        let body = EngineTurn::new(this.engine.clone(), config, initial_message);
        Py::new(py, TurnStream::new(Box::new(body)))
    }

    /// The bits of the host-attribute mask now set (for the binding's tests).
    #[getter]
    fn _host_attr_mask(&self) -> u64 {
        self.cell.host_mask.load(Ordering::Acquire)
    }

    fn __setattr__(
        slf: &Bound<'_, Self>,
        name: Bound<'_, PyString>,
        value: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if let Some(slot) = slot_attrs::lookup(name.to_str()?) {
            return (slot.set)(&slf.get().engine, &value);
        }
        generic_setattr(slf.as_any(), &name, Some(&value))?;
        if let Some(bit) = mask_bit(name.to_str()?) {
            slf.get()
                .cell
                .host_mask
                .fetch_or(1 << bit, Ordering::AcqRel);
        }
        Ok(())
    }

    fn __delattr__(slf: &Bound<'_, Self>, name: Bound<'_, PyString>) -> PyResult<()> {
        if let Some(slot) = slot_attrs::lookup(name.to_str()?) {
            return slot_attrs::delete(&slot, &slf.get().engine, &class_name(slf));
        }
        generic_setattr(slf.as_any(), &name, None)?;
        if let Some(bit) = mask_bit(name.to_str()?) {
            slf.get()
                .cell
                .host_mask
                .fetch_and(!(1 << bit), Ordering::AcqRel);
        }
        Ok(())
    }

    /// `dir(engine)`: `object.__dir__` and every slot whose getter answers
    /// (a slot the pin has only once set is listed only then).
    fn __dir__(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let names = py
            .get_type::<pyo3::types::PyAny>()
            .getattr("__dir__")?
            .call1((slf,))?;
        let names = pyo3::types::PyList::new(py, names.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
        for slot in slot_attrs::all() {
            if (slot.get)(&slf.get().engine, py).is_ok() && !names.contains(slot.name)? {
                names.append(slot.name)?;
            }
        }
        Ok(names.into_any().unbind())
    }

    /// Called when the ordinary lookup found nothing.
    fn __getattr__(slf: &Bound<'_, Self>, name: &str) -> PyResult<Py<PyAny>> {
        if let Some(slot) = slot_attrs::lookup(name) {
            return (slot.get)(&slf.get().engine, slf.py());
        }
        let class = class_name(slf);
        if HOST_ONLY.contains(&name) || !PIN_MEMBERS.contains(&name) {
            return Err(PyAttributeError::new_err(format!(
                "'{class}' object has no attribute '{name}'"
            )));
        }
        Err(UnbuiltError::new_err(format!(
            "{}.QueryEngine.{name} is not built yet: its native translation has not landed in \
             this wheel",
            super::MODULE
        )))
    }
}
