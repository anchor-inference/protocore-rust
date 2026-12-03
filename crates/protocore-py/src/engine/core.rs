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

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use pyo3::exceptions::{PyAttributeError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};

use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::Ports;
use protocore::runtime::query_engine::snapshot::EngineSnapshot;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};

use crate::bind::adapters::llm::PyInMemoryLLMProvider;
use crate::bind::adapters::stores::{PyInMemoryBlobStore, PyInMemoryEventStream};
use crate::bind::context_manager::manager::PyContextManager;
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

use super::convert::{config_to_native, engine_config};
use super::history::EngineHistory;
use super::host::BindingHost;
use super::pin_surface::{HOST_ONLY, MASKED, PIN_MEMBERS};
use super::slot_attrs;
use super::stop::StopEvent;
use super::turn::EngineTurn;

/// What the binding keeps beside the crate's engine, shared with the
/// engine's host seam ([`super::host::BindingHost`]).
pub(crate) struct EngineCell {
    /// One bit per name of `MASKED` the host has set on the instance.
    pub(crate) host_mask: AtomicU64,
    /// Of those, the bits whose value is not `None`.
    pub(crate) host_values: AtomicU64,
    /// One bit per name of `MASKED` the object's class defines (not `None`,
    /// and not `QueryEngineCore`'s own member): a subclass's method.
    pub(crate) class_mask: AtomicU64,
    /// The other names the host put a value (not `None`) under in the
    /// instance's `__dict__`.
    pub(crate) dict_names: LevelLock<Vec<String>>,
    /// `_current_turn_task`: the task driving the turn.
    pub(crate) current_task: LevelLock<Option<Py<PyAny>>>,
    /// The turn reaches compaction through the host's manager
    /// (`EngineHost::host_manager`), settled when the turn opens.
    pub(crate) host_manager: std::sync::atomic::AtomicBool,
    /// The turn's context is the bundle the host's `build_context` returns
    /// (`EngineHost::host_build_context`), settled when the turn opens.
    pub(crate) host_build_context: std::sync::atomic::AtomicBool,
    /// `correctness_bind.fire_lifecycle` is the host's
    /// (`EngineHost::host_lifecycle`), settled when the turn opens.
    pub(crate) host_lifecycle: std::sync::atomic::AtomicBool,
    /// `request_budget.estimate_request_prompt_tokens` is the host's
    /// (`EngineHost::host_request_estimate`), settled when the turn opens.
    pub(crate) host_request_estimate: std::sync::atomic::AtomicBool,
    /// One bit per name of `held::SNAPSHOT_ONLY` whose record the snapshot
    /// cannot carry yet: a non-empty list, or a held value.
    pub(crate) records: AtomicU64,
    /// The `ToolDefinition` objects a host's `build_context` was last
    /// handed, kept from turn to turn while the surface stays the same.
    pub(crate) tool_objects: LevelLock<Option<Arc<super::host::ToolObjects>>>,
}

impl EngineCell {
    /// `getattr(engine, name, None) is not None`: for a name of `MASKED`
    /// the instance's value when the host set one there, else the class's;
    /// for any other name, whether the host put a value other than `None`
    /// in the instance's `__dict__` (a pin attribute the native engine does
    /// not keep, which the snapshot then refuses rather than miss).
    pub(crate) fn host_has(&self, name: &str) -> bool {
        if let Some(bit) = super::held::SNAPSHOT_ONLY.iter().position(|n| *n == name) {
            return self.records.load(Ordering::Acquire) & (1 << bit) != 0;
        }
        match mask_bit(name) {
            Some(bit) => self.effective_mask() & (1 << bit) != 0,
            None => self
                .dict_names
                .with(|names| names.iter().any(|n| n == name)),
        }
    }

    /// Note whether the continuity record `name` (`held::SNAPSHOT_ONLY`)
    /// holds anything now: a value held for it, or a non-empty list in the
    /// state (`not_empty`; `None` reads the held value only).
    pub(crate) fn note_record_state(&self, name: &str, holds: bool) {
        if let Some(bit) = super::held::SNAPSHOT_ONLY.iter().position(|n| *n == name) {
            if holds {
                self.records.fetch_or(1 << bit, Ordering::AcqRel);
            } else {
                self.records.fetch_and(!(1 << bit), Ordering::AcqRel);
            }
        }
    }

    /// [`Self::note_record_state`] after a hold or a let-go of `name`: a
    /// held value counts, else the state's list is not known here and the
    /// bit is left to the list (which notes it on every store).
    fn note_record(&self, py: Python<'_>, name: &str, held: &super::held::Held) {
        if held.holds(py, name).unwrap_or(false) {
            self.note_record_state(name, true);
        }
    }

    /// Note `name` set on the instance (`Some(true)`: a value, `Some(false)`:
    /// `None`) or deleted (`None`).
    fn note_dict_name(&self, name: &str, value: Option<bool>) {
        self.dict_names.with(|names| {
            names.retain(|n| n != name);
            if value == Some(true) {
                names.push(name.to_string());
            }
        });
    }

    /// The bits `host_has` answers.
    pub(crate) fn effective_mask(&self) -> u64 {
        let set = self.host_mask.load(Ordering::Acquire);
        let values = self.host_values.load(Ordering::Acquire);
        let class = self.class_mask.load(Ordering::Acquire);
        (set & values) | (!set & class)
    }

    /// The instance's value of a masked name: set (`Some`), `None` or
    /// deleted (`None` as the argument).
    fn set_instance(&self, bit: u32, value: Option<bool>) {
        let b = 1u64 << bit;
        match value {
            Some(present) => {
                self.host_mask.fetch_or(b, Ordering::AcqRel);
                if present {
                    self.host_values.fetch_or(b, Ordering::AcqRel);
                } else {
                    self.host_values.fetch_and(!b, Ordering::AcqRel);
                }
            }
            None => {
                self.host_mask.fetch_and(!b, Ordering::AcqRel);
                self.host_values.fetch_and(!b, Ordering::AcqRel);
            }
        }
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
/// The extension's in-memory provider is the native one, watched for a
/// method replaced on the instance later (`engine.llm.stream_with_tools =
/// fake`), which the next call then reaches (`watched.rs`).
fn llm_port(obj: &Bound<'_, PyAny>) -> Arc<dyn LlmProvider> {
    match plain_native::<PyInMemoryLLMProvider>(obj) {
        Some(native) => {
            let this = native.borrow();
            Arc::new(super::watched::WatchedLlm {
                native: this.native(),
                host: detect::llm_provider(obj),
                watch: this.watch.clone(),
                epoch: this.watch.epoch(),
            })
        }
        None => detect::llm_provider(obj),
    }
}

/// The engine's blob store port of `obj`; the in-memory one watched like
/// the provider (`watched.rs`).
fn blob_port(obj: &Bound<'_, PyAny>) -> Arc<dyn BlobStore> {
    match plain_native::<PyInMemoryBlobStore>(obj) {
        Some(native) => {
            let this = native.borrow();
            Arc::new(super::watched::Watched::<dyn BlobStore> {
                native: this.native(),
                host: detect::blob_store(obj),
                watch: this.watch.clone(),
                epoch: this.watch.epoch(),
            })
        }
        None => detect::blob_store(obj),
    }
}

/// The engine's event stream port of `obj`; the in-memory one watched.
fn events_port(obj: &Bound<'_, PyAny>) -> Arc<dyn EventStream> {
    match plain_native::<PyInMemoryEventStream>(obj) {
        Some(native) => {
            let this = native.borrow();
            Arc::new(super::watched::Watched::<dyn EventStream> {
                native: Arc::new(this.core.clone()),
                host: detect::event_stream(obj),
                watch: this.watch.clone(),
                epoch: this.watch.epoch(),
            })
        }
        None => detect::event_stream(obj),
    }
}

/// The engine's hook manager port of `obj`: always through its Python
/// `invoke`. The extension's in-memory manager records each invocation in
/// its `invocations` list when it is called, under the GIL, which a native
/// call from the turn's worker would not do.
fn hooks_port(obj: &Bound<'_, PyAny>) -> Arc<dyn HookManager> {
    detect::hook_manager(obj)
}

/// The name of the object's class, for the messages the pin's object
/// model would give.
fn class_name(obj: &Bound<'_, QueryEngineCore>) -> String {
    obj.get_type()
        .name()
        .map(|n| n.to_string())
        .unwrap_or_else(|_| "QueryEngine".to_string())
}

/// What the facade's `QueryEngine` (`wrapper.py`) has under each name of
/// `MASKED` when the extension loads, before host code can write to the
/// class: what it defines in Python (`_persist_snapshot`) is the engine's
/// own, not a host's override; the same name replaced on the class later
/// (`monkeypatch.setattr(QueryEngine, "_persist_snapshot", fake)`) is.
static ENGINE_ORIGINALS: pyo3::sync::PyOnceLock<Vec<(u32, Option<Py<PyAny>>)>> =
    pyo3::sync::PyOnceLock::new();

/// Record the engine class's own values of the masked names (once).
pub(crate) fn record_engine_class(cls: &Bound<'_, pyo3::types::PyType>) -> PyResult<()> {
    let originals = MASKED
        .iter()
        .map(|(name, bit)| (*bit, cls.getattr(*name).ok().map(Bound::unbind)))
        .collect();
    ENGINE_ORIGINALS
        .set(cls.py(), originals)
        .map_err(|_| PyRuntimeError::new_err("the engine class was built twice"))
}

/// The methods of the in-memory adapters the engine calls natively, as
/// each class's own `__dict__` held them when the extension loaded, before
/// any host code could write to the class.
static ADAPTER_ORIGINALS: pyo3::sync::PyOnceLock<Vec<AdapterMethods>> =
    pyo3::sync::PyOnceLock::new();

/// One in-memory adapter class and its port methods as it defined them.
pub(crate) type AdapterMethods = (Py<pyo3::types::PyType>, Vec<(String, Py<PyAny>)>);

/// The methods of `ILLMProvider` (`contracts/llm.py:589`) and its
/// optional capabilities the native port calls.
const LLM_PORT_METHODS: &[&str] = &[
    "stream_with_tools",
    "complete_structured",
    "complete_text",
    "count_tokens",
    "count_request_tokens",
];
/// `IBlobStore` (`contracts/blob.py:27`).
const BLOB_PORT_METHODS: &[&str] = &[
    "put",
    "get",
    "get_stream",
    "head",
    "exists",
    "delete",
    "list_prefix",
];
/// `IEventStream` (`contracts/events.py:168`).
const EVENT_PORT_METHODS: &[&str] = &["emit", "subscribe", "trim"];

pub(crate) fn adapter_originals(py: Python<'_>) -> PyResult<&'static [AdapterMethods]> {
    ADAPTER_ORIGINALS
        .get_or_try_init(py, || {
            [
                (py.get_type::<PyInMemoryLLMProvider>(), LLM_PORT_METHODS),
                (py.get_type::<PyInMemoryBlobStore>(), BLOB_PORT_METHODS),
                (py.get_type::<PyInMemoryEventStream>(), EVENT_PORT_METHODS),
            ]
            .into_iter()
            .map(|(cls, names)| {
                let own = cls.getattr("__dict__")?;
                let mut methods = Vec::new();
                for name in names {
                    if own.contains(*name)? {
                        methods.push(((*name).to_string(), own.get_item(*name)?.unbind()));
                    }
                }
                Ok((cls.unbind(), methods))
            })
            .collect()
        })
        .map(Vec::as_slice)
}

/// What a class lookup of `name` on `cls` finds, without binding it.
fn class_lookup<'py>(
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

/// The bits of `MASKED` names `cls` defines as something other than `None`
/// and other than what the engine class had under the name when it was
/// built (a subclass's `reload_live_control`, an overridden or replaced
/// `_persist_snapshot`).
fn class_mask(cls: &Bound<'_, pyo3::types::PyType>) -> u64 {
    let py = cls.py();
    let base = py.get_type::<QueryEngineCore>();
    let originals = ENGINE_ORIGINALS.get(py);
    MASKED.iter().fold(0, |mask, (name, bit)| {
        let own = cls.getattr(*name).ok().filter(|v| !v.is_none());
        let inherited = match originals {
            Some(originals) => originals
                .iter()
                .find(|(b, _)| b == bit)
                .and_then(|(_, v)| v.as_ref().map(|v| v.bind(py).clone())),
            None => base.getattr(*name).ok(),
        };
        match own {
            Some(own) if !inherited.is_some_and(|b| b.is(&own)) => mask | (1 << bit),
            _ => mask,
        }
    })
}

/// Whether `name` is a member of the pin's engine that the wheel's engine
/// does not have: no slot (checked by the caller), no attribute of the
/// class, and not a name only a host puts on the engine (`HOST_ONLY`, the
/// masked seams). Reading it is `UnbuiltError` (`__getattr__`), so writing
/// or deleting it is too: in the instance's `__dict__` the value would
/// shadow the error while the turn never reads it. A host's own attribute
/// on the pin (`_REARM_ATTACHED_DROPPED` / `_REARM_ATTACHED_KEPT`, the
/// seams of `MASKED`) still goes where the host put it. Before `__init__`
/// built the engine there is nothing to keep it from.
fn unbuilt_member(obj: &Bound<'_, QueryEngineCore>, name: &str) -> bool {
    obj.get().built.get().is_some()
        && PIN_MEMBERS.contains(&name)
        && !HOST_ONLY.contains(&name)
        && mask_bit(name).is_none()
        && !obj.get_type().hasattr(name).unwrap_or(true)
}

/// Whether `protocore.runtime.request_budget.estimate_request_prompt_tokens`
/// is the host's: the reference's measured fit looks it up in its module at
/// every request, so the turn asks the replacement (`EngineHost::
/// host_request_estimate`).
fn request_estimate_replaced(py: Python<'_>) -> PyResult<bool> {
    let facade = py.import("protocore.runtime.request_budget")?;
    let native = py.import("protocore._rs.runtime.request_budget")?;
    Ok(!facade
        .getattr("estimate_request_prompt_tokens")?
        .is(&native.getattr("estimate_request_prompt_tokens")?))
}

/// The masked names a host sets on the pin's engine that the native turn
/// does not read off the instance: the pin's turn reuses
/// `engine._tool_dispatcher` (`:13582`), which the binding reads when it is
/// assigned (a `ToolDispatcher` becomes the engine's
/// `Ports::tool_dispatcher`, anything else is passed over as the pin passes
/// it over), and reads the warning latch
/// `_outbound_system_normalized_warned` (`:5032`) (the rule sources
/// `rule_files` / `list_rule_files` / `rule_project_roots` are read through
/// `EngineHost::host_rule_files`). A class that defines one of them would be
/// a seam the turn never looks at: refused when a turn opens.
pub(crate) const NATIVE_UNREAD: &[&str] =
    &["_outbound_system_normalized_warned", "_tool_dispatcher"];

/// The masked names the pin's turn calls rather than reads with a `None`
/// default (`engine.needs_compaction()`, `query.py:2531-2533`). The native
/// turn calls the host's own when one is set (`EngineHost::call_attr_truthy`);
/// `None` put there is a `TypeError` at the pin's next gate, not an absent
/// seam, so it is refused.
const CALLED_UNREAD: &[&str] = &["needs_compaction", "needs_emergency_compaction"];

/// `UnbuiltError` when the engine's class defines a name of
/// [`NATIVE_UNREAD`] (a subclass's `needs_compaction`): the turn would not
/// call it.
pub(crate) fn refuse_unread_class_seams(cls: &Bound<'_, pyo3::types::PyType>) -> PyResult<()> {
    let mask = class_mask(cls);
    match NATIVE_UNREAD
        .iter()
        .find(|name| mask_bit(name).is_some_and(|bit| mask & (1 << bit) != 0))
    {
        Some(name) => Err(UnbuiltError::new_err(format!(
            "{}.QueryEngine.{name} defined by {} is not built yet: the native turn does not \
             call it",
            super::MODULE,
            cls.qualname().map(|n| n.to_string()).unwrap_or_default()
        ))),
        None => Ok(()),
    }
}

fn mask_bit(name: &str) -> Option<u32> {
    MASKED.iter().find(|(n, _)| *n == name).map(|(_, bit)| *bit)
}

/// The keys of `objects`: the Python object behind each slot.
const LLM: &str = "llm";
pub(crate) const LLM_SLOT: &str = LLM;
pub(crate) const CONFIG_SLOT: &str = CONFIG;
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
const CONTEXT_MANAGER: &str = "context_manager";
const TOOL_SHARED_STATE_LOCK: &str = "_tool_shared_state_lock";
const TOOL_DISPATCHER: &str = "_tool_dispatcher";

#[pyclass(
    frozen,
    dict,
    weakref,
    subclass,
    module = "protocore._rs",
    name = "QueryEngineCore"
)]
pub(crate) struct QueryEngineCore {
    /// What `__init__` builds; empty on an object `QueryEngine.__new__`
    /// made without it, as the pin's object then has no attributes.
    built: OnceLock<Built>,
    pub(crate) cell: Arc<EngineCell>,
    pub(crate) objects: Py<PyDict>,
    /// The values the host set that the engine's state cannot hold
    /// (`held`).
    pub(crate) held: Arc<super::held::Held>,
    /// The host objects the engine's ports hold, for the collector
    /// (`crate::gc::HostRefs`).
    host_refs: Arc<crate::gc::HostRefs>,
}

/// The key of `objects` under which the objects the slots last read as are
/// kept (`QueryEngineCore::remembered`).
const MEMO: &str = "\0memo";

/// Slots whose value is an object the engine makes once, not a value of
/// the state: read, each is the first object made.
const STABLE: &[&str] = &["_exact_token_counts", "_candidate_delivery_gate"];

/// Slots whose assigned object is the one the attribute reads as next (the
/// pin's engine holds the very object): a `CompactionState`, which becomes
/// a view of the engine's state, and a `CompactCheckpoint`, which becomes
/// the engine's checkpoint.
const ASSIGNED_IS_READ: &[&str] = &["compaction_state", "compact_checkpoint"];

/// The engine's properties whose getter answers a held value first, so a
/// value their setter refuses is held (`held`) rather than refused.
/// (`context_manager` is not one: its setter refuses a manager whose
/// methods the native turn would not call, which is a seam, not a type.)
const HELD_PROPERTIES: &[&str] = &["_stop_requested", "total_usage", "turn_count"];

std::thread_local! {
    /// The object `__copy__` hands the next native `__new__` on this thread.
    static COPYING: std::cell::RefCell<Option<QueryEngineCore>> =
        const { std::cell::RefCell::new(None) };
}

/// The engine `__init__` built.
struct Built {
    /// The crate's engine: ports, config, state, the stop flag, the turn.
    engine: QueryEngine,
    /// What `engine.history` watches: the messages Python can change in
    /// place.
    watch: Arc<super::history::Watch>,
    /// What the live-control queues hold of the host's: a plain list it
    /// assigned, put into the state before the crate reads the queues
    /// (`history::look`, `state_list::read_queues`).
    queues: Arc<super::state_list::QueueWatch>,
    stop_event: Py<StopEvent>,
    /// `weakref.ref(self)`: the object as native callbacks hand it to the
    /// host, without a cycle through the crate's engine.
    weak: Py<PyAny>,
}

/// The pin's `SummariserLadder` over `rungs` for the engine `slf`, from the
/// session-compaction module (`query_engine.py:1163-1170`).
fn summariser_ladder<'py>(
    slf: &Bound<'py, QueryEngineCore>,
    config: &Bound<'py, PyAny>,
    rungs: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = slf.py();
    let module = py.import("protocore.runtime.context.session_compaction")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("fallback", module.getattr("_weak_fallback")?.call1((slf,))?)?;
    kwargs.set_item(
        "per_call_timeout_seconds",
        config
            .getattr("rc")?
            .getattr("compaction_summary_timeout_seconds")?,
    )?;
    module
        .getattr("SummariserLadder")?
        .call((rungs,), Some(&kwargs))
}

/// The rungs as the crate's `Summariser`s: each one's provider as a port,
/// its model and its label.
fn summariser_rungs(
    rungs: &Bound<'_, PyAny>,
) -> PyResult<Arc<[protocore::ports::llm::Summariser]>> {
    let mut out = Vec::new();
    for rung in rungs.try_iter()? {
        let rung = rung?;
        out.push(protocore::ports::llm::Summariser {
            provider: llm_port(&rung.getattr("provider")?),
            model: rung.getattr("model")?.extract()?,
            label: rung.getattr("label")?.extract()?,
        });
    }
    Ok(Arc::from(out))
}

/// The `AttributeError` of a member read on an engine `__init__` never
/// built (`QueryEngine.__new__(QueryEngine)`), as the pin's object gives.
fn not_built(name: &str) -> PyErr {
    PyAttributeError::new_err(format!("'QueryEngine' object has no attribute '{name}'"))
}

impl QueryEngineCore {
    /// The object `name` read as last time, when it reads as the same value
    /// now: a slot builds a new object of the state on each read, and the
    /// pin's attribute is one object until it is assigned. Kept per engine
    /// (`objects[MEMO]`), made on the first read from the host; the turn
    /// never reads it. A name of [`STABLE`] is the first object read for as
    /// long as nothing assigns the attribute.
    fn remembered(&self, py: Python<'_>, name: &str, value: Py<PyAny>) -> PyResult<Py<PyAny>> {
        let objects = self.objects.bind(py);
        let memo = match objects.get_item(MEMO)? {
            Some(memo) => memo.cast_into::<PyDict>()?,
            None => {
                let made = PyDict::new(py);
                objects.set_item(MEMO, &made)?;
                made
            }
        };
        if let Some(old) = memo.get_item(name)? {
            let new = value.bind(py);
            let same = old.is(new)
                || STABLE.contains(&name)
                || match crate::bind::context::engine_state::same_checkpoint(&old, new) {
                    Some(same) => same,
                    None => old.get_type().is(new.get_type()) && old.eq(new).unwrap_or(false),
                };
            if same {
                return Ok(old.unbind());
            }
        }
        memo.set_item(name, &value)?;
        Ok(value)
    }

    /// Whether `value` is the object `name` last read as.
    fn memo_is(&self, py: Python<'_>, name: &str, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(match self.objects.bind(py).get_item(MEMO)? {
            Some(memo) => memo
                .cast_into::<PyDict>()?
                .get_item(name)?
                .is_some_and(|old| old.is(value)),
            None => false,
        })
    }

    /// Forget the object `name` read as (the attribute was assigned).
    pub(crate) fn forget(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        if let Some(memo) = self.objects.bind(py).get_item(MEMO)? {
            let memo = memo.cast_into::<PyDict>()?;
            if memo.contains(name)? {
                memo.del_item(name)?;
            }
        }
        Ok(())
    }

    /// Forget every remembered object but those of `keep` (a re-arm, which
    /// starts the other attributes over).
    pub(crate) fn forget_all_but(&self, py: Python<'_>, keep: &[&str]) -> PyResult<()> {
        if let Some(memo) = self.objects.bind(py).get_item(MEMO)? {
            let memo = memo.cast_into::<PyDict>()?;
            let names: Vec<String> = memo.keys().extract()?;
            for name in names.iter().filter(|n| !keep.contains(&n.as_str())) {
                memo.del_item(name)?;
            }
        }
        Ok(())
    }

    /// The value held for `name`, if one is.
    pub(crate) fn held_value(&self, py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
        self.held.value(py, name)
    }

    /// Hold `value` for `name`.
    pub(crate) fn hold(
        &self,
        py: Python<'_>,
        name: &str,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.held.hold(py, name, value)?;
        self.cell.note_record(py, name, &self.held);
        Ok(())
    }

    /// Let go of the value held for `name`; whether one was.
    pub(crate) fn unhold(&self, py: Python<'_>, name: &str) -> PyResult<bool> {
        let was = self.held.unhold(py, name)?;
        if was && super::state_list::ListField::of_record(name).is_some() {
            // The record is the state's list again, which the snapshot
            // carries.
            self.cell.note_record_state(name, false);
        }
        Ok(was)
    }

    /// Let go of every held value but the ones of `keep` (a re-arm, which
    /// keeps the pin's preserved attributes as they are).
    pub(crate) fn unhold_all_but(&self, py: Python<'_>, keep: &[&str]) -> PyResult<()> {
        self.held.unhold_all_but(py, keep)
    }

    /// The engine's own stop flag.
    fn own_stop_event(&self, py: Python<'_>) -> PyResult<Py<StopEvent>> {
        self.built
            .get()
            .map(|b| b.stop_event.clone_ref(py))
            .ok_or_else(|| not_built("_stop_requested"))
    }

    /// Whether `__init__` built the engine.
    pub(crate) fn is_built(&self) -> bool {
        self.built.get().is_some()
    }

    /// The crate's engine, or the pin's `AttributeError` for `name` on an
    /// object `__init__` did not build.
    pub(crate) fn engine(&self, name: &str) -> PyResult<&QueryEngine> {
        if self.held.refuses(name) {
            // Called on a thread of the host, which holds the GIL already.
            return Err(
                crate::rt::gil::py_try_enter(|py| self.held.refusal(py, name)).unwrap_or_else(
                    |_| {
                        UnbuiltError::new_err(format!(
                            "{}.QueryEngine.{name} with a value the native engine cannot hold is \
                         not built yet",
                            super::MODULE
                        ))
                    },
                ),
            );
        }
        self.engine_unheld(name)
    }

    /// [`Self::engine`] without the refusal of held values: the attribute
    /// protocol and the re-arm, which read and write attributes, not the
    /// engine's behaviour.
    pub(crate) fn engine_unheld(&self, name: &str) -> PyResult<&QueryEngine> {
        let built = self.built.get().ok_or_else(|| not_built(name))?;
        // Code of the host ran before this call: what it reads of the
        // history natively is read after a look at the messages that may
        // have been changed in place (`history::look`), and of the queues
        // after the lists of the host's they hold are put in.
        built.watch.mark();
        built.queues.mark();
        // A look before this one could not read a message of the history:
        // looked at again now, and raised while it still cannot be read.
        if built.watch.failure().is_some() {
            self.look_now()?;
        }
        Ok(&built.engine)
    }

    /// Look at the messages of `engine.history` now, on a thread of the
    /// host, and raise when one of them does not read as a message
    /// (`history::look_failure`). The look the next native read would make
    /// is made here, so that read does not make it again.
    pub(crate) fn look_now(&self) -> PyResult<()> {
        let Some(built) = self.built.get() else {
            return Ok(());
        };
        // Under a native lock the GIL is not taken: what the last look
        // found is what is raised.
        let failure = crate::rt::gil::py_try_enter(|py| {
            built.watch.looked();
            let _ = self.sync_history(py);
            built.watch.failure()
        })
        .unwrap_or_else(|_| built.watch.failure());
        match failure {
            Some(what) => Err(super::history::look_failure(&what)),
            None => Ok(()),
        }
    }

    /// Put the messages of `engine.history` Python changed in place into
    /// the crate's history as they stand now (`EngineHistory::sync`).
    pub(crate) fn sync_history(&self, py: Python<'_>) -> PyResult<()> {
        let Some(built) = self.built.get() else {
            return Ok(());
        };
        if !built.watch.may_have_changed() {
            return Ok(());
        }
        // No sequence yet: no object of a message was handed to Python.
        let Some(history) = self.objects.bind(py).get_item(HISTORY)? else {
            return Ok(());
        };
        let noted = self
            .objects
            .bind(py)
            .get_item(crate::bind::resume::history_marker::NOTED)?;
        history
            .cast::<EngineHistory>()?
            .borrow()
            .sync(py, noted.as_ref())
    }

    /// What tells, without the GIL, whether [`Self::sync_history`] has
    /// anything to look at.
    /// The engine's `engine.history` object when Python has read it once,
    /// `None` otherwise (nothing of the host holds a message object then).
    /// The engine's `engine.history` object, made when nothing asked for it
    /// yet; `None` on an engine `__init__` never built.
    pub(crate) fn history_object<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<Option<Bound<'py, EngineHistory>>> {
        if self.built.get().is_none() {
            return Ok(None);
        }
        Ok(Some(
            self.history(py)?
                .into_bound(py)
                .cast_into::<EngineHistory>()?,
        ))
    }

    pub(crate) fn history_watch(&self) -> Option<Arc<super::history::Watch>> {
        self.built.get().map(|b| b.watch.clone())
    }

    /// What the live-control queues hold of the host's.
    pub(crate) fn queue_watch(&self) -> Option<Arc<super::state_list::QueueWatch>> {
        self.built.get().map(|b| b.queues.clone())
    }

    /// Put the plain lists the host assigned to the live-control queues into
    /// the state; a list the turn has since assigned afresh is let go of (the
    /// attribute reads the engine's new queue), one holding an item the state
    /// cannot hold is held as the attribute's value.
    pub(crate) fn settle_queues(&self, py: Python<'_>) -> PyResult<()> {
        let Some(built) = self.built.get() else {
            return Ok(());
        };
        for field in super::state_list::queue_fields() {
            self.settle_queue(py, &built.queues, &built.engine, field)?;
        }
        Ok(())
    }

    /// [`Self::settle_queues`] for one queue.
    pub(crate) fn settle_queue(
        &self,
        py: Python<'_>,
        watch: &super::state_list::QueueWatch,
        engine: &QueryEngine,
        field: super::state_list::ListField,
    ) -> PyResult<()> {
        use super::state_list::Settled;
        if !super::state_list::is_attached(watch, field) {
            return Ok(());
        }
        let name = field.name();
        let objects = self.objects.bind(py);
        let Some(list) = objects
            .get_item(name)?
            .and_then(|held| held.cast_into_exact::<pyo3::types::PyList>().ok())
        else {
            super::state_list::detach_queue(watch, field);
            return Ok(());
        };
        match super::state_list::settle_attached(watch, engine, field, &list)? {
            Settled::Kept => {}
            Settled::Replaced => {
                objects.del_item(name)?;
            }
            Settled::Foreign => {
                objects.del_item(name)?;
                self.hold(py, name, list.as_any())?;
                self.cell.note_record_state(name, true);
            }
        }
        Ok(())
    }

    /// The crate's config of the Python config `cfg` for this engine (the
    /// self-verify trigger called with this object).
    pub(crate) fn native_config(
        &self,
        cfg: &Bound<'_, PyAny>,
    ) -> PyResult<protocore::runtime::query_engine::QueryEngineConfig> {
        let built = self.built.get().ok_or_else(|| not_built("config"))?;
        engine_config(cfg, &built.weak)
    }

    /// Keep `obj` as the Python object of `slot` without making a port of
    /// it: the crate already holds the port (a provider swap of the turn).
    pub(crate) fn keep_object(
        &self,
        py: Python<'_>,
        slot: &str,
        obj: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.objects.bind(py).set_item(slot, obj)
    }

    /// `self.context_manager.update_rc(rc)` on the manager object the
    /// engine handed out, when it did (`_calibrate_token_estimate`,
    /// `query.py:5772`): the object's `rc` follows the crate's.
    pub(crate) fn follow_manager_rc(&self, py: Python<'_>, rc: &Bound<'_, PyAny>) -> PyResult<()> {
        if let Some(found) = self.objects.bind(py).get_item(CONTEXT_MANAGER)?
            && let Ok(held) = found.cast::<PyContextManager>()
        {
            held.borrow_mut().set_rc_object(rc);
        }
        Ok(())
    }

    /// The crate engine and `weakref.ref(self)`, for a turn opened on this
    /// object by a module function (`_query`).
    pub(crate) fn native_and_weak(
        &self,
        py: Python<'_>,
        name: &str,
    ) -> PyResult<(QueryEngine, Py<PyAny>)> {
        let built = self.built.get().ok_or_else(|| not_built(name))?;
        Ok((built.engine.clone(), built.weak.clone_ref(py)))
    }

    /// A method of the engine's `ContextManager` replaced on its class
    /// since the manager was handed over is one the pin's turn would call:
    /// `force_compaction`, `run_compaction` and `has_proactive_work`
    /// (replaced on the class or on the manager object), or a tier of the
    /// manager's module, send the turn's compaction through the host's
    /// manager (`EngineCell::host_manager`, settled here once per turn);
    /// `build_context` replaced makes every round's context the bundle the
    /// host's method returns (`EngineCell::host_build_context`, settled here
    /// too); any other method refuses the turn when it opens. The class is the
    /// manager object's when the engine made one, `ContextManager` otherwise.
    ///
    /// The same holds for the in-memory provider, blob store and event
    /// stream the engine calls natively (`refuse_replaced_adapter_methods`).
    pub(crate) fn refuse_replaced_manager_methods(&self, py: Python<'_>) -> PyResult<()> {
        let manager = self.objects.bind(py).get_item(CONTEXT_MANAGER)?;
        let cls = match &manager {
            Some(manager) => manager.get_type(),
            None => py.get_type::<PyContextManager>(),
        };
        let hosting = PyContextManager::settle_for_turn(manager.as_ref(), &cls)?;
        let hosted =
            hosting.compaction || crate::bind::context_manager::replaced::tiers_replaced(py)?;
        self.cell.host_manager.store(hosted, Ordering::Release);
        self.cell
            .host_build_context
            .store(hosting.build_context, Ordering::Release);
        let lifecycle = !py
            .import("protocore.runtime.correctness_bind")?
            .getattr("fire_lifecycle")?
            .is(&py
                .import("protocore._rs.runtime.correctness_bind")?
                .getattr("fire_lifecycle")?);
        self.cell.host_lifecycle.store(lifecycle, Ordering::Release);
        // The pin's turn asks `correctness_bind.lifecycle_registry` by its
        // module name for every coordinate and every dispatch; the native
        // turn reads the registry itself, so a replacement is refused here
        // rather than skipped (a direct `fire_lifecycle` call calls it).
        if crate::bind::policies::lifecycle_registry_replaced(py)? {
            crate::surface::unbuilt::note_unbuilt_hit();
            return Err(UnbuiltError::new_err(
                "protocore.runtime.correctness_bind.lifecycle_registry replaced by the host is \
                 not built yet: the native turn reads the engine's lifecycle registry itself \
                 and would not call the replacement",
            ));
        }
        self.cell
            .host_request_estimate
            .store(request_estimate_replaced(py)?, Ordering::Release);
        self.refuse_replaced_adapter_methods(py)
    }

    /// `UnbuiltError` when the engine holds the extension's own
    /// `InMemoryLLMProvider`, `InMemoryBlobStore` or `InMemoryEventStream`
    /// (exactly that class: its port is the native adapter) and a method
    /// of that class was replaced since the extension loaded
    /// (`InMemoryBlobStore.get = f`). The reference's turn would call the
    /// replacement; the native adapter does not. A method replaced on the
    /// instance is seen at the next call (`watched.rs`) and is not refused.
    fn refuse_replaced_adapter_methods(&self, py: Python<'_>) -> PyResult<()> {
        let objects = self.objects.bind(py);
        for slot in [LLM, BLOBS, EVENTS] {
            let Some(object) = objects.get_item(slot)? else {
                continue;
            };
            let cls = object.get_type();
            let Some(originals) = adapter_originals(py)?
                .iter()
                .find(|(class, _)| class.bind(py).is(&cls))
            else {
                continue;
            };
            for (name, original) in &originals.1 {
                let now = class_lookup(&cls, name)?;
                if !now.is_some_and(|value| value.is(original)) {
                    return Err(UnbuiltError::new_err(format!(
                        "protocore._rs._testing.{}.{name} replaced on the class is not \
                         built yet: the engine calls the native adapter, not the replacement",
                        cls.name()?
                    )));
                }
            }
        }
        Ok(())
    }

    fn object(&self, py: Python<'_>, slot: &str) -> PyResult<Py<PyAny>> {
        self.objects
            .bind(py)
            .get_item(slot)?
            .map(Bound::unbind)
            .ok_or_else(|| not_built(slot))
    }

    fn rcu(&self, slot: &str, f: impl Fn(&mut Ports)) -> PyResult<()> {
        self.engine(slot)?.ports_cell().rcu(|cur| {
            let mut next = (**cur).clone();
            f(&mut next);
            next
        });
        Ok(())
    }

    /// `engine._tool_dispatcher = value` (or `del`, `value` `None`): the
    /// engine's dispatcher port is the host's object when it is a
    /// `ToolDispatcher`, and none otherwise. Read here, once, not at every
    /// dispatch of a turn.
    fn put_tool_dispatcher(
        &self,
        py: Python<'_>,
        value: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let Some(built) = self.built.get() else {
            return Ok(());
        };
        let _adopt = crate::gc::Adopt::enter(&self.host_refs);
        let port = match value.filter(|v| !v.is_none()) {
            Some(value) => crate::bind::dispatch::host_dispatcher(value, built.weak.bind(py))?,
            None => None,
        };
        self.rcu(TOOL_DISPATCHER, |n| n.tool_dispatcher = port.clone())
    }

    /// `RunScopedState(rc=config.rc)`, as the pin's constructor makes it.
    fn make_run_state<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let rc = self.object(py, CONFIG)?.bind(py).getattr("rc")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("rc", rc)?;
        py.import("protocore.contracts.run_state")?
            .getattr("RunScopedState")?
            .call((), Some(&kwargs))
    }

    /// Put `obj` in `slot`: classify it into its port and swap it in.
    fn put(&self, slot: &str, obj: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = obj.py();
        let _adopt = crate::gc::Adopt::enter(&self.host_refs);
        if self.built.get().is_none() {
            return Err(PyRuntimeError::new_err(format!(
                "QueryEngine.{slot} cannot be set on an engine __init__ did not build: the \
                 native engine it would be a port of does not exist"
            )));
        }
        match slot {
            LLM => {
                let p = llm_port(obj);
                self.engine(slot)?
                    .ports_cell()
                    .rcu(|cur| Arc::new(cur.with_llm(p.clone())));
            }
            TOOLS => {
                let p = detect::tool_registry(obj);
                self.rcu(slot, |n| n.tools = p.clone())?;
            }
            EVENTS => {
                let p = events_port(obj);
                self.rcu(slot, |n| n.events = p.clone())?;
            }
            HOOKS => {
                let p = hooks_port(obj);
                self.rcu(slot, |n| n.hooks = p.clone())?;
            }
            SKILLS => {
                let p = detect::skill_store(obj);
                self.rcu(slot, |n| n.skills = p.clone())?;
            }
            BLOBS => {
                let p = blob_port(obj);
                self.rcu(slot, |n| n.blobs = p.clone())?;
            }
            PROVIDER_CHAIN => {
                let p = (!obj.is_none()).then(|| detect::provider_chain(obj));
                self.rcu(slot, |n| n.provider_chain = p.clone())?;
            }
            BACKGROUND_POOL => {
                let p = (!obj.is_none()).then(|| detect::background_pool(obj));
                self.rcu(slot, |n| n.background_pool = p.clone())?;
            }
            LIFECYCLE_HOOKS => {
                let p = (!obj.is_none()).then(|| detect::lifecycle_registry(obj));
                self.rcu(slot, |n| n.lifecycle_hooks = p.clone())?;
            }
            TOOL_OUTCOME_STORE => {
                let p = (!obj.is_none()).then(|| detect::tool_outcome_store(obj));
                self.rcu(slot, |n| n.tool_outcome_store = p.clone())?;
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
                let default = obj.is_none();
                self.rcu(slot, |n| {
                    n.tool_safety_policies = listed.clone();
                    n.tool_safety_policies_default = default;
                })?;
            }
            COMPACTION_LLM => {
                let p = llm_port(obj);
                self.rcu(slot, |n| n.compaction_provider = Some(p.clone()))?;
            }
            CONFIG => self.engine(slot)?.set_config(self.native_config(obj)?),
            RUN_STATE => {
                // The crate's handle of a native `RunScopedState` is the same
                // `Arc` for as long as the Python object lives; a host's own
                // object stays the host's.
                if let Ok(state) = obj.cast::<PyRunScopedState>() {
                    self.engine(slot)?.set_run_state(native_handle(state)?);
                }
            }
            // `engine.turn_policies = TurnPolicyRegistry([...])`: the
            // registry's policies, which the turn merges into the core's set
            // by name at its start (`_effective_policies`, `query.py:1003`);
            // `None` is the core's set alone. An object of
            // `_CORE_TURN_POLICIES` as it was built is the core's own policy
            // of its name, which the merge keeps in its place: it is left to
            // the core's set.
            TURN_POLICIES => {
                let mut listed = Vec::new();
                if !obj.is_none() {
                    for policy in obj.getattr("policies")?.try_iter()? {
                        let policy = policy?;
                        if crate::bind::query_a::core_policies::pristine(&policy)?.is_none() {
                            listed.push(detect::turn_policy(&policy));
                        }
                    }
                }
                let listed: Arc<[_]> = Arc::from(listed);
                self.rcu(slot, |n| n.turn_policies = listed.clone())?;
            }
            other => return Err(PyValueError::new_err(format!("no engine slot {other}"))),
        }
        self.objects.bind(py).set_item(slot, obj)
    }
}

/// What the collector sees of an engine: the objects of its slots, the
/// values the host set that the state cannot hold, its stop event and weak
/// reference, and - while no drive runs on it - the host objects only its
/// ports hold (`crate::gc`). A turn under way holds the engine and its ports
/// from outside, so the engine is not collected under it.
#[pymethods]
impl QueryEngineCore {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        use crate::gc::Trace;
        crate::gc::guarded(|| {
            self.objects.trace(&visit)?;
            if crate::gc::follows(&self.held) {
                self.held.values().trace(&visit)?;
            }
            if let Some(built) = self.built.get() {
                built.stop_event.trace(&visit)?;
                built.weak.trace(&visit)?;
                if crate::gc::engine_ports_visited_of(&self.host_refs, || {
                    !built.engine.drive_active()
                }) {
                    self.host_refs.trace(&visit)?;
                }
            }
            Ok(())
        })
    }

    /// The objects of the slots and the held values go: the crate's engine
    /// (frozen with the object) stays, holding its ports, and a cycle
    /// through a port is broken by the host object's own clear (its
    /// `__dict__`) once nothing of the engine keeps the engine.
    fn __clear__(&self, py: Python<'_>) {
        if protocore::exec::lock::locks_held() > 0 {
            return;
        }
        self.objects.bind(py).clear();
        if Arc::strong_count(&self.held) == 1 {
            self.held.values().bind(py).clear();
        }
    }
}

/// `object.__setattr__(obj, name, value)` (`value` `None`: `__delattr__`).
fn generic_setattr(
    obj: &Bound<'_, PyAny>,
    name: &Bound<'_, PyString>,
    value: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    crate::rt::pyobj::generic_setattr(obj, name.as_any(), value)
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
    /// `QueryEngine.__new__`: the object without its engine, as the pin's
    /// `object.__new__` makes it; `__init__` (the Python class's, with the
    /// pin's signature) builds the engine through `_init_native`.
    #[new]
    #[classmethod]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(
        cls: &Bound<'_, pyo3::types::PyType>,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> Self {
        let py = cls.py();
        if let Some(alias) = COPYING.with(|c| c.borrow_mut().take()) {
            return alias;
        }
        Self {
            built: OnceLock::new(),
            cell: Arc::new(EngineCell {
                host_mask: AtomicU64::new(0),
                host_values: AtomicU64::new(0),
                class_mask: AtomicU64::new(class_mask(cls)),
                dict_names: LevelLock::new(Level::Cell, Vec::new()),
                current_task: LevelLock::new(Level::Cell, None),
                host_manager: std::sync::atomic::AtomicBool::new(false),
                host_build_context: std::sync::atomic::AtomicBool::new(false),
                host_lifecycle: std::sync::atomic::AtomicBool::new(false),
                host_request_estimate: std::sync::atomic::AtomicBool::new(false),
                records: AtomicU64::new(0),
                tool_objects: LevelLock::new(Level::Cell, None),
            }),
            objects: PyDict::new(py).unbind(),
            held: Arc::new(super::held::Held::new(py)),
            host_refs: crate::gc::HostRefs::new(),
        }
    }

    /// `copy.copy(engine)`: the pin's shallow copy is an object of the same
    /// class whose attributes are the original's objects - the history, the
    /// ports, the state's containers are the same objects. The native
    /// engine is one object with its state inside, so the copy is a second
    /// object over the same engine: every attribute reads and writes what
    /// the original's does, and the instance `__dict__` (attributes the host
    /// added) is copied as the pin copies it.
    fn __copy__(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let this = slf.get();
        let built = OnceLock::new();
        if let Some(b) = this.built.get() {
            let _ = built.set(Built {
                engine: b.engine.clone(),
                watch: b.watch.clone(),
                queues: b.queues.clone(),
                stop_event: b.stop_event.clone_ref(py),
                weak: b.weak.clone_ref(py),
            });
        }
        let alias = Self {
            built,
            cell: this.cell.clone(),
            objects: this.objects.clone_ref(py),
            held: this.held.clone(),
            host_refs: this.host_refs.clone(),
        };
        let cls = slf.get_type();
        COPYING.with(|c| *c.borrow_mut() = Some(alias));
        let made = cls.call_method1("__new__", (&cls,));
        // A `__new__` of a subclass that did not reach the native one leaves
        // the alias unused: drop it rather than hand it to the next object.
        COPYING.with(|c| c.borrow_mut().take());
        let made = made?;
        if let (Ok(from), Ok(to)) = (slf.getattr("__dict__"), made.getattr("__dict__")) {
            to.call_method1("update", (from,))?;
        }
        Ok(made.unbind())
    }

    /// The body of the pin's `__init__` (`query_engine.py:1130`), keyword
    /// for keyword. An engine is built once: a second `__init__` is refused
    /// rather than rebuilt behind the object's back.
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
    fn _init_native(
        slf: &Bound<'_, Self>,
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
    ) -> PyResult<()> {
        // Building the engine reads the whole configuration at once: run with\nthe stack a walk keeps in hand, on a segment when a small host thread\nhas less.
        protocore::exec::stack::grow(move || {
            let py = slf.py();
            let engine = slf.get();
            let _adopt = crate::gc::Adopt::enter(&engine.host_refs);
            if engine.built.get().is_some() {
                return Err(PyRuntimeError::new_err(
                    "QueryEngine.__init__ on an engine already built: the native engine is built \
                 once, and rebuilding it under live references is not supported",
                ));
            }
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
            // `SummariserLadder(compaction_providers, fallback=_weak_fallback(self),
            // per_call_timeout_seconds=rc.compaction_summary_timeout_seconds)`
            // (`:1163-1170`): the session-compaction module's own ladder, made
            // as the pin makes it, before anything else of the engine is built.
            let ladder = match &compaction_providers {
                Some(rungs) => Some(summariser_ladder(slf, &config, rungs)?),
                None => None,
            };
            let mut ports = Ports::new(
                llm_port(&llm_provider),
                detect::tool_registry(&tool_registry),
                events_port(&event_stream),
                hooks_port(&hook_manager),
                detect::skill_store(&skill_store),
                blob_port(&blob_store),
            );
            // The summariser is known before the crate engine is made, as the
            // pin's `compaction_llm` is before its `ContextManager`
            // (`query_engine.py:1163-1170`, `:1838`): the crate builds its
            // manager from these ports.
            match &ladder {
                Some(ladder) => {
                    ports.compaction_provider = Some(llm_port(ladder));
                    ports.compaction_providers = summariser_rungs(&ladder.getattr("rungs")?)?;
                }
                None => {
                    ports.compaction_provider = Some(llm_port(
                        compaction_provider.as_ref().unwrap_or(&llm_provider),
                    ));
                }
            }
            let native = QueryEngine::new(config_to_native(&config)?, ports)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            native.set_seams(EngineSeams {
                snapshot: Some(EngineSnapshot::shared()),
                ..EngineSeams::default()
            });
            let weak = py
                .import("weakref")?
                .getattr("ref")?
                .call1((slf,))?
                .unbind();
            // Before the crate reads its history, the messages Python may have
            // changed in place are looked at (`history::look`).
            // So are the lists of the host's the live-control queues hold, in
            // the same look (`state_list::QueueWatch::due`): every reader of
            // the queues looks first too.
            let watch = super::history::Watch::new();
            let queues = super::state_list::QueueWatch::new();
            native.look_before_history({
                let watch = watch.clone();
                let queues = queues.clone();
                let weak = Arc::new(weak.clone_ref(py));
                Arc::new(move || super::history::look(&watch, &queues, &weak))
            });
            // A placement out of a queue reads the host's list of it where
            // that list can no longer change (`state_list::read_queues`).
            native.read_queues_with({
                let queues = queues.clone();
                let weak = Arc::new(weak.clone_ref(py));
                Arc::new(move |job| super::state_list::read_queues(&queues, &weak, job))
            });
            let built = Built {
                stop_event: Py::new(py, StopEvent::new(py, native.clone()))?,
                engine: native,
                watch,
                queues,
                weak,
            };
            if engine.built.set(built).is_err() {
                return Err(PyRuntimeError::new_err(
                    "QueryEngine.__init__ raced another __init__",
                ));
            }
            // The host seam from the start, not only from the first run: a
            // snapshot or a hook outside a turn asks it too.
            {
                let built = engine.built.get().ok_or_else(|| not_built("__init__"))?;
                built.engine.set_host(Box::new(BindingHost::new(
                    engine.cell.clone(),
                    built.weak.clone_ref(py),
                )));
            }
            // The config again, now with what needs the object (the trigger).
            engine
                .engine("config")?
                .set_config(engine.native_config(&config)?);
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
            match &ladder {
                Some(ladder) => {
                    engine.put(COMPACTION_LLM, ladder)?;
                    // The ladder's `rungs` (a tuple): the providers given once.
                    let rungs = summariser_rungs(&ladder.getattr("rungs")?)?;
                    engine.rcu(COMPACTION_LLM, |n| n.compaction_providers = rungs.clone())?;
                }
                None => engine.put(
                    COMPACTION_LLM,
                    compaction_provider.as_ref().unwrap_or(&llm_provider),
                )?,
            }
            objects.set_item(TURN_POLICIES, &none)?;
            // `self._tool_shared_state_lock = asyncio.Lock()` (`:1797`), then
            // `self.run_state = RunScopedState(rc=config.rc)` carrying it
            // (`:1806-1807`): set on the state before the crate takes its handle.
            let lock = py.import("asyncio")?.getattr("Lock")?.call0()?;
            objects.set_item(TOOL_SHARED_STATE_LOCK, &lock)?;
            let run_state = engine.make_run_state(py)?;
            run_state.setattr("tool_shared_state_lock", &lock)?;
            engine.put(RUN_STATE, &run_state)?;
            Ok(())
        })
    }

    /// `engine.context_manager`: the crate engine's own manager (the one
    /// the turn uses), as one Python object while the crate keeps that
    /// manager; a manager the crate replaced (a resume) gets a new object.
    #[getter]
    fn context_manager(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let engine = self.engine(CONTEXT_MANAGER)?;
        let core = engine.context_manager();
        if let Some(found) = self.objects.bind(py).get_item(CONTEXT_MANAGER)?
            && let Ok(held) = found.cast::<PyContextManager>()
            && Arc::ptr_eq(&held.borrow().core, &core)
        {
            return Ok(found.unbind());
        }
        let config = self.object(py, CONFIG)?.into_bound(py);
        // The object's `rc` is the manager's own (`self._rc`, the config's
        // when the engine made it): a config replaced since does not move it.
        let rc = config.getattr("rc")?;
        let held = core.rc();
        let rc = match crate::types::runtime_constants::snapshot_of(&rc) {
            Ok(given) if Arc::ptr_eq(&given, &held) || *given == *held => rc,
            _ => crate::compat::convert::model_to_host(
                py,
                "protocore.contracts.runtime_constants.LoopConstants",
                &*held,
            )?
            .into_bound(py),
        };
        let made = PyContextManager::from_native(
            py,
            core,
            rc,
            self.object(py, BLOBS)?.into_bound(py),
            self.object(py, COMPACTION_LLM)?.into_bound(py),
            config.getattr("prompt_provider")?,
            config.getattr("tool_roles")?,
        )?;
        let made = Bound::new(py, made)?;
        PyContextManager::hold_for_engine(&made)?;
        let made = made.into_any().unbind();
        self.objects.bind(py).set_item(CONTEXT_MANAGER, &made)?;
        Ok(made)
    }

    /// `engine.context_manager = manager`: the crate's turn uses the
    /// manager's own state from now on. A manager that is not the
    /// extension's has no native state to hand over.
    #[setter]
    fn set_context_manager(&self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<()> {
        let engine = self.engine(CONTEXT_MANAGER)?;
        let Ok(manager) = value.cast::<PyContextManager>() else {
            return Err(UnbuiltError::new_err(format!(
                "{}.QueryEngine.context_manager = {} is not built yet: the native turn takes \
                 only the extension's ContextManager",
                super::MODULE,
                value.get_type().qualname()?
            )));
        };
        PyContextManager::hold_for_engine(manager)?;
        engine.set_context_manager(manager.borrow().core.clone());
        self.objects.bind(py).set_item(CONTEXT_MANAGER, &value)
    }

    /// `engine._tool_shared_state_lock`: the `asyncio.Lock` the constructor
    /// made and put on `run_state` for tool handlers' cross-call appends.
    #[getter(_tool_shared_state_lock)]
    fn tool_shared_state_lock(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.object(py, TOOL_SHARED_STATE_LOCK)
    }

    #[setter(_tool_shared_state_lock)]
    fn set_tool_shared_state_lock(&self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.engine(TOOL_SHARED_STATE_LOCK)?;
        self.objects
            .bind(py)
            .set_item(TOOL_SHARED_STATE_LOCK, value)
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
        self.object(py, RUN_STATE)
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
    fn _stop_requested(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(held) = self.held_value(py, "_stop_requested")? {
            return Ok(held);
        }
        Ok(self.own_stop_event(py)?.into_any())
    }

    /// `engine._stop_requested = event`: the engine's own flag assigned
    /// back is kept; any other object would be a flag the native turn never
    /// reads, so it is refused loudly rather than silently ignored.
    #[setter(_stop_requested)]
    fn set_stop_flag(&self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<()> {
        let own = self.own_stop_event(py)?;
        if value.is(own.bind(py)) {
            return Ok(());
        }
        Err(UnbuiltError::new_err(format!(
            "{}.QueryEngine._stop_requested = {} is not built yet: the native turn reads only \
             the engine's own stop flag",
            super::MODULE,
            value.get_type().qualname()?
        )))
    }

    #[getter]
    fn stop_requested(&self) -> PyResult<bool> {
        Ok(self.engine("stop_requested")?.stop_requested())
    }

    /// `engine.history`: a live sequence over the crate's history (one
    /// object per engine).
    #[getter]
    fn history(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(found) = self.objects.bind(py).get_item(HISTORY)? {
            return Ok(found.unbind());
        }
        let watch = self.history_watch().ok_or_else(|| not_built(HISTORY))?;
        let made = Py::new(
            py,
            EngineHistory::new(py, self.engine(HISTORY)?.clone(), watch),
        )?
        .into_any();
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
        self.engine("state")?.state().to_host(py)
    }

    /// `engine.state = s`: a plain assignment, as on the pin.
    #[setter]
    fn set_state(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        let engine = self.engine("state")?;
        let state = LoopState::from_host(&value)?;
        engine.with_state_host(|s| s.state = state);
        Ok(())
    }

    /// `transition_to(new_state)`: the pin's two checks (the loop-state
    /// module's own, with its exceptions), then the state.
    fn transition_to(&self, py: Python<'_>, new_state: Bound<'_, PyAny>) -> PyResult<()> {
        let engine = self.engine("transition_to")?;
        let module = py.import("protocore.runtime.loop_state")?;
        let current = engine.state().to_host(py)?;
        module
            .getattr("assert_transition")?
            .call1((current, &new_state))?;
        let pending = engine.with_state_host(|s| s.pending_interrupts.len());
        module
            .getattr("assert_awaiting_is_witnessed")?
            .call1((&new_state, pending))?;
        let state = LoopState::from_host(&new_state)?;
        engine.with_state_host(|s| s.state = state);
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
    fn turn_count(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(held) = self.held_value(py, "turn_count")? {
            return Ok(held);
        }
        use pyo3::IntoPyObjectExt;
        self.engine("turn_count")?.turn_count().into_py_any(py)
    }

    #[setter]
    fn set_turn_count(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        let value = crate::engine::slot_attrs::engine_count("turn_count", &value)?;
        self.engine("turn_count")?
            .with_state_host(|s| s.turn_count = value);
        Ok(())
    }

    #[getter]
    fn is_terminal(&self) -> PyResult<bool> {
        Ok(self.engine("is_terminal")?.is_terminal())
    }

    #[getter]
    fn refused_tool_calls_count(&self) -> PyResult<usize> {
        Ok(self
            .engine("refused_tool_calls_count")?
            .refused_tool_calls_count())
    }

    #[getter]
    fn has_final_answer(&self) -> PyResult<bool> {
        Ok(self.engine("has_final_answer")?.has_final_answer())
    }

    fn turn_id(&self) -> PyResult<String> {
        Ok(self.engine("turn_id")?.turn_id())
    }

    /// `begin_wire_round()` (`query_engine.py:2730`): the next assistant
    /// message's round, with `turn_id()` suffixed and the block index at 0.
    fn begin_wire_round(&self) -> PyResult<()> {
        self.engine("begin_wire_round")?
            .with_state_host(|s| s.begin_wire_round());
        Ok(())
    }

    /// `next_block_idx()` (`:2747`).
    fn next_block_idx(&self) -> PyResult<i64> {
        Ok(self
            .engine("next_block_idx")?
            .with_state_host(|s| s.next_block_idx()))
    }

    /// `reset_block_idx()` (`:2753`).
    fn reset_block_idx(&self) -> PyResult<()> {
        self.engine("reset_block_idx")?
            .with_state_host(|s| s.reset_block_idx());
        Ok(())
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
        self.own_stop_event(py)?.get().set_now(py)?;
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
        let engine = this.engine("run")?;
        // A class assigned or patched since construction is read again.
        refuse_unread_class_seams(&slf.get_type())?;
        this.refuse_replaced_manager_methods(py)?;
        this.cell
            .class_mask
            .store(class_mask(&slf.get_type()), Ordering::Release);
        let weak = this
            .built
            .get()
            .map(|b| b.weak.clone_ref(py))
            .ok_or_else(|| not_built("run"))?;
        engine.set_host(Box::new(BindingHost::new(
            this.cell.clone(),
            weak.clone_ref(py),
        )));
        let config = this.object(py, CONFIG)?;
        let body = EngineTurn::new(engine.clone(), config, weak, initial_message);
        Py::new(py, TurnStream::new(Box::new(body)))
    }

    /// The bits of the host-attribute mask now set (for the binding's tests).
    #[getter]
    fn _host_attr_mask(&self) -> u64 {
        self.cell.effective_mask()
    }

    fn __setattr__(
        slf: &Bound<'_, Self>,
        name: Bound<'_, PyString>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let py = slf.py();
        let this = slf.get();
        if let Some(slot) = slot_attrs::lookup(name.to_str()?) {
            // The pin's attribute takes any value; one the native state
            // cannot hold is held as it is (`held`).
            let engine = this.engine_unheld(slot.name)?;
            if STABLE.contains(&slot.name) && this.memo_is(py, slot.name, value)? {
                // The object the attribute reads as, assigned back.
                return Ok(());
            }
            let before = (slot.get)(engine, py).ok();
            slot_attrs::take_count_refusal();
            let set = (slot.set)(engine, value);
            if set.is_err() && slot_attrs::take_count_refusal() {
                // A count past the range a native engine counts in: refused
                // at the write, loudly, and nothing changed.
                return set;
            }
            this.unhold(py, slot.name)?;
            this.forget(py, slot.name)?;
            match set {
                Ok(()) => {
                    // A slot that took a value for its truth keeps a `bool`
                    // where the pin keeps the object: the object is held,
                    // and the slot keeps what it had.
                    let coerced = !value.is_instance_of::<pyo3::types::PyBool>()
                        && (slot.get)(engine, py)
                            .is_ok_and(|now| now.bind(py).is_instance_of::<pyo3::types::PyBool>());
                    if coerced {
                        if let Some(before) = before {
                            (slot.set)(engine, before.bind(py))?;
                        }
                        this.hold(py, slot.name, value)?;
                    } else if ASSIGNED_IS_READ.contains(&slot.name) {
                        // The engine holds the object assigned to it: it is
                        // what the attribute reads as while it stands for
                        // the state's value.
                        this.remembered(py, slot.name, value.clone().unbind())?;
                    }
                    return Ok(());
                }
                Err(_) => return this.hold(py, slot.name, value),
            }
        }
        if unbuilt_member(slf, name.to_str()?) {
            // A pin attribute the native engine does not model: held.
            return this.hold(py, name.to_str()?, value);
        }
        // The two names of [`NATIVE_UNREAD`] take any value on the instance:
        // `_tool_dispatcher` is read below, when it is assigned, and the
        // warning latch is read only where the native turn refuses loudly
        // whatever it says (`_normalize_outbound_system_messages` in
        // `query/stream.rs`, the pin's `query.py:5028-5040`).
        if slf.get().built.get().is_some()
            && CALLED_UNREAD.contains(&name.to_str()?)
            && value.is_none()
        {
            return Err(UnbuiltError::new_err(format!(
                "{}.QueryEngine.{} = {} is not built yet: the native turn does not read this \
                 seam off the engine, so the value would change nothing the pin's turn would \
                 change",
                super::MODULE,
                name.to_str()?,
                value
                    .get_type()
                    .name()
                    .map(|n| n.to_string())
                    .unwrap_or_default()
            )));
        }
        if name.to_str()? == TOOL_DISPATCHER {
            // Refused (a class whose cap the turn would skip) before the
            // attribute changes.
            this.put_tool_dispatcher(py, Some(value))?;
        }
        let overlaid = this.is_built() && HELD_PROPERTIES.contains(&name.to_str()?);
        if overlaid
            && name.to_str()? == "turn_count"
            && value.is_instance_of::<pyo3::types::PyInt>()
        {
            // A count past the range is refused before anything changes, as
            // a counter slot's is.
            slot_attrs::engine_count("turn_count", value)?;
        }
        if overlaid {
            this.unhold(py, name.to_str()?)?;
        }
        if let Err(err) = generic_setattr(slf.as_any(), &name, Some(value)) {
            // A property whose getter answers what is held: the value is
            // held as a slot's would be.
            if overlaid {
                return this.hold(py, name.to_str()?, value);
            }
            // A typed property of the engine (`turn_count`, …) given a value
            // the pin's attribute takes and the state cannot: a gap of the
            // translation, said as one. (A property is not held: its getter
            // would answer past the held value.)
            if this.is_built()
                && PIN_MEMBERS.contains(&name.to_str()?)
                && (err.is_instance_of::<pyo3::exceptions::PyTypeError>(py)
                    || err.is_instance_of::<pyo3::exceptions::PyValueError>(py))
            {
                return Err(UnbuiltError::new_err(format!(
                    "{}.QueryEngine.{} = {} is not built yet: the native engine keeps this \
                     attribute as typed state and cannot hold that value ({err})",
                    super::MODULE,
                    name.to_str()?,
                    value
                        .get_type()
                        .name()
                        .map(|n| n.to_string())
                        .unwrap_or_default()
                )));
            }
            return Err(err);
        }
        match mask_bit(name.to_str()?) {
            // `engine.x = None` is what `getattr(engine, "x", None)` reads
            // as absent (`query.py:1587`), whatever the class defines.
            Some(bit) => slf.get().cell.set_instance(bit, Some(!value.is_none())),
            // The continuity records note what the snapshot cannot carry
            // themselves (`EngineCell::records`).
            None if super::held::SNAPSHOT_ONLY.contains(&name.to_str()?) => {}
            // A data descriptor of the class (a property over the crate's
            // state, `engine.open_intents = [...]`) took the value: nothing
            // is set on the instance, so the host has not set the name.
            None if !slf.as_any().getattr("__dict__")?.contains(&name)? => {}
            None => slf
                .get()
                .cell
                .note_dict_name(name.to_str()?, Some(!value.is_none())),
        }
        Ok(())
    }

    fn __delattr__(slf: &Bound<'_, Self>, name: Bound<'_, PyString>) -> PyResult<()> {
        // The live-control queues: the pin deletes the attribute.
        if slf.get().is_built() {
            let field = match name.to_str()? {
                "_steer_queue" => Some(super::state_list::ListField::SteerQueue),
                "_follow_up_queue" => Some(super::state_list::ListField::FollowUpQueue),
                _ => None,
            };
            if let Some(field) = field {
                return slf.get().delete_queue(slf.py(), field);
            }
        }
        // A held value is let go of; the state keeps what it had.
        if slf.get().unhold(slf.py(), name.to_str()?)? {
            return Ok(());
        }
        if let Some(slot) = slot_attrs::lookup(name.to_str()?) {
            slf.get().forget(slf.py(), slot.name)?;
            return slot_attrs::delete(
                &slot,
                slf.get().engine_unheld(slot.name)?,
                &class_name(slf),
            );
        }
        if unbuilt_member(slf, name.to_str()?) {
            return Err(UnbuiltError::new_err(format!(
                "del {}.QueryEngine.{} is not built yet: the native engine does not keep this \
                 attribute",
                super::MODULE,
                name.to_str()?
            )));
        }
        generic_setattr(slf.as_any(), &name, None)?;
        if name.to_str()? == TOOL_DISPATCHER {
            slf.get().put_tool_dispatcher(slf.py(), None)?;
        }
        match mask_bit(name.to_str()?) {
            Some(bit) => slf.get().cell.set_instance(bit, None),
            None => slf.get().cell.note_dict_name(name.to_str()?, None),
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
        if let Some(built) = slf.get().built.get() {
            for slot in slot_attrs::all() {
                if (slot.get)(&built.engine, py).is_ok() && !names.contains(slot.name)? {
                    names.append(slot.name)?;
                }
            }
            // An attribute the host deleted is not listed.
            for gone in slf.get().held.deleted(py) {
                if names.contains(&gone)? {
                    let at = names.call_method1("index", (&gone,))?;
                    names.call_method1("pop", (at,))?;
                }
            }
        }
        Ok(names.into_any().unbind())
    }

    /// Called when the ordinary lookup found nothing.
    fn __getattr__(slf: &Bound<'_, Self>, name: &str) -> PyResult<Py<PyAny>> {
        if let Some(value) = slf.get().held_value(slf.py(), name)? {
            // An attribute the host deleted (`del engine._steer_queue`).
            if super::held::is_deleted(slf.py(), value.bind(slf.py())) {
                return Err(PyAttributeError::new_err(format!(
                    "'{}' object has no attribute '{name}'",
                    class_name(slf)
                )));
            }
            return Ok(value);
        }
        if let Some(slot) = slot_attrs::lookup(name) {
            let value = (slot.get)(slf.get().engine_unheld(name)?, slf.py())?;
            return slf.get().remembered(slf.py(), name, value);
        }
        let class = class_name(slf);
        // An object `__init__` did not build has no attribute at all.
        if slf.get().built.get().is_none() {
            return Err(PyAttributeError::new_err(format!(
                "'{class}' object has no attribute '{name}'"
            )));
        }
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

/// What only the binding's tests read: the crate's side of a port.
#[cfg(feature = "rt-testing")]
#[pymethods]
impl QueryEngineCore {
    /// `Ports::tool_safety_policies_default` and the number of policies the
    /// crate holds.
    #[getter]
    fn _native_tool_safety_policies(&self) -> PyResult<(bool, usize)> {
        let ports = self.engine("tool_safety_policies")?.ports_cell().load();
        Ok((
            ports.tool_safety_policies_default,
            ports.tool_safety_policies.len(),
        ))
    }

    /// The crate's summariser rungs: `(model, label)` of each.
    #[getter]
    fn _native_compaction_rungs(&self) -> PyResult<Vec<(String, String)>> {
        let ports = self.engine("compaction_llm")?.ports_cell().load();
        Ok(ports
            .compaction_providers
            .iter()
            .map(|r| (r.model.clone(), r.label.clone()))
            .collect())
    }

    /// `await engine._await_self_verify_trigger()`: the crate config's
    /// self-verify trigger called as the turn calls it, from a drive on a
    /// worker; its answer, or `False` when the config has no trigger.
    fn _await_self_verify_trigger(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        use pyo3::IntoPyObjectExt;

        let engine = self.engine("config")?;
        let Some(call) = engine.config().pre_terminal_self_verify_call.clone() else {
            return false.into_py_any(py);
        };
        let body = super::self_verify::testing::CallTrigger {
            engine: engine.clone(),
            call,
        };
        Ok(crate::rt::host_awaitable::host_awaitable(py, Box::new(body))?.into_any())
    }

    /// The number of host turn policies the crate holds.
    #[getter]
    fn _native_turn_policies(&self) -> PyResult<usize> {
        Ok(self
            .engine("turn_policies")?
            .ports_cell()
            .load()
            .turn_policies
            .len())
    }
}
