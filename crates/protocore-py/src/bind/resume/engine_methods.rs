// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The public methods of `QueryEngine` that belong to the resume area, as a
//! method block of their own on the native engine object
//! (`multiple-pymethods`): `snapshot()` and the live queue
//! (`queued`, `queue_input`, `withdraw_queued`, `promote_queued`,
//! `load_queued`, `merge_queued`, `query_engine.py:3164`, `:4362-4419`) and
//! `resume_from_snapshot` (`:3622`), a native coroutine on the bridge.
//!
//! Each is a method of the class, so the ordinary lookup finds it before
//! `QueryEngineCore.__getattr__` (the pin-member fallback that raises
//! `UnbuiltError`). The queue methods call the module functions of
//! `protocore.runtime.live_control`, as the pin's methods do; `snapshot()`
//! is the engine's own snapshot seam (the cache the turn's snapshots warm),
//! its payload handed over as a dict.

use futures::future::BoxFuture;
use protocore::ports::DriveScope;
use protocore::runtime::query_engine::resume::{
    ResumeError, ResumeOutcome, ValidationRefusal, resume_from_snapshot_with,
};
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use serde_json::{Map, Value};

use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::engine::core::QueryEngineCore;
use crate::surface::unbuilt::UnbuiltError;

const LIVE_CONTROL: &str = "protocore.runtime.live_control";

/// A refusal of the crate as the Python error the turn raises for it.
fn turn_error(error: TurnError) -> PyErr {
    match error {
        TurnError::Unbuilt { area, what } => UnbuiltError::new_err(format!(
            "{what} is not built yet: its native translation (area {area}) has not landed in \
             this wheel"
        )),
        TurnError::Admission(e) => PyValueError::new_err(e.to_string()),
        other => PyRuntimeError::new_err(other.to_string()),
    }
}

/// The failure of a resume as the bridge raises it.
fn resume_failure(error: ResumeError) -> TurnFailure {
    match error {
        ResumeError::Refused(message) => {
            TurnFailure::Raise(Box::new(move |_py| PyValueError::new_err(message)))
        }
        ResumeError::Deadline(message) => {
            TurnFailure::Raise(Box::new(move |py| match crate::bind::leaves::facade_attr(
                py,
                "protocore.runtime.deadline_clock",
                "InvalidDeadlineSnapshot",
            )
            .and_then(|class| class.call1((message,)))
            {
                Ok(error) => PyErr::from_value(error),
                Err(error) => error,
            }))
        }
        ResumeError::ManifestSchema(message) => {
            TurnFailure::Raise(Box::new(move |py| match crate::bind::leaves::facade_attr(
                py,
                "protocore.contracts.observability",
                "ManifestSchemaError",
            )
            .and_then(|class| class.call1((message,)))
            {
                Ok(error) => PyErr::from_value(error),
                Err(error) => error,
            }))
        }
        ResumeError::UnwitnessedAwait(message) => {
            TurnFailure::Raise(Box::new(move |py| match crate::bind::leaves::facade_attr(
                py,
                "protocore.runtime.loop_state",
                "UnwitnessedAwaitError",
            )
            .and_then(|class| class.call1((message,)))
            {
                Ok(error) => PyErr::from_value(error),
                Err(error) => error,
            }))
        }
        ResumeError::Validation(refusal) => TurnFailure::Raise(Box::new(move |py| {
            let ValidationRefusal {
                module,
                class,
                value,
                message,
            } = *refusal;
            // `Model.model_validate(value)` of the reference: the model's own
            // `ValidationError`, made by validating the value again.
            let raised = crate::rt::snapshot_py::json_to_host(py, &value).and_then(|value| {
                crate::bind::leaves::facade_attr(py, module, class)?
                    .call_method1("model_validate", (value,))
            });
            match raised {
                Err(error) => error,
                Ok(_) => PyValueError::new_err(message),
            }
        })),
        ResumeError::Turn(TurnError::Cancelled) => TurnFailure::Cancelled,
        ResumeError::Turn(TurnError::Port(port)) => TurnFailure::Port(port),
        ResumeError::Turn(other) => {
            let error = turn_error_text(other);
            TurnFailure::Raise(Box::new(move |_py| error.into_err()))
        }
    }
}

/// A [`TurnError`] carried to the loop's thread, where it becomes the
/// Python error.
enum Carried {
    Unbuilt(String),
    Runtime(String),
}

impl Carried {
    fn into_err(self) -> PyErr {
        match self {
            Self::Unbuilt(text) => UnbuiltError::new_err(text),
            Self::Runtime(text) => PyRuntimeError::new_err(text),
        }
    }
}

fn turn_error_text(error: TurnError) -> Carried {
    match error {
        TurnError::Unbuilt { area, what } => Carried::Unbuilt(format!(
            "{what} is not built yet: its native translation (area {area}) has not landed in \
             this wheel"
        )),
        other => Carried::Runtime(other.to_string()),
    }
}

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err(
        "resume_from_snapshot emits no events",
    ))
}

/// `await engine.resume_from_snapshot(snapshot)` on the bridge.
struct Resume {
    engine: QueryEngine,
    host: Py<QueryEngineCore>,
    /// What the host handed over, until the first step reads it.
    given: Option<Py<PyAny>>,
    snapshot: Map<String, Value>,
    /// The history's messages the host handed over as messages.
    messages: Vec<super::snapshot_input::GivenMessage>,
}

/// After the native resume: the host's config takes what the resume put on
/// the engine's (`self.config = replace(self.config, model_name=..., rc=...)`).
struct Resumed {
    host: Py<QueryEngineCore>,
    outcome: ResumeOutcome,
    /// The engine's lists before the resume assigned them afresh.
    lists: crate::engine::state_list::ListsBefore,
    engine: QueryEngine,
    /// The objects the host handed as the history's messages: they are the
    /// restored history's objects, as the pin's list holds them.
    objects: Vec<(
        std::sync::Arc<protocore::contracts::types::Message>,
        Py<PyAny>,
    )>,
}

impl IntoPy for Resumed {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::engine::state_list::let_go_after_resume(
            py,
            &self.engine,
            self.host.bind(py).get().objects.bind(py),
            &self.lists,
        )?;
        // The restored history holds none of the messages before it: their
        // objects are let go of, as the reference's list of them is.
        if let Some(history) = self.host.bind(py).get().history_object(py)? {
            for (message, object) in &self.objects {
                history.borrow().adopt(object.bind(py), message)?;
            }
            history.borrow().forget_dropped(py)?;
        }
        let engine = self.host.bind(py).as_any();
        let config = engine.getattr("config")?;
        let rc = config.getattr("rc")?;
        let update = PyDict::new(py);
        update.set_item(
            "token_estimate_calibration",
            self.outcome.token_estimate_calibration,
        )?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", update)?;
        let calibrated = rc.call_method("model_copy", (), Some(&kwargs))?;
        let fields = PyDict::new(py);
        fields.set_item("model_name", &self.outcome.model_name)?;
        fields.set_item("rc", calibrated)?;
        let replaced = py
            .import("dataclasses")?
            .getattr("replace")?
            .call((config,), Some(&fields))?;
        engine.setattr("config", replaced)?;
        Ok(py.None())
    }
}

impl TurnBody for Resume {
    /// The coroutine's first step, as the reference's body starts: the
    /// input budget, then `migrate_snapshot` as `query_engine` names it
    /// (`query_engine.py:3658`, a global of the module read when the line
    /// runs, so a patch of `protocore.runtime.query_engine.migrate_snapshot`
    /// is what is called), then the host's config. Whatever refuses is
    /// raised from that `await`, not from the call that made the coroutine.
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let Some(given) = self.given.take() else {
            return Ok(());
        };
        let given = given.into_bound(py);
        // The input budget is spent before anything is copied for the
        // snapshot: the mapping the host handed over is counted before the
        // migration copies it (and, for an older version, rebuilds it),
        // and the migrated payload as it is converted. Only the payload's
        // fields are converted; any other key is ignored unread, as the
        // reference ignores it.
        let budget = super::snapshot_input::SnapshotBudget::from_env()?;
        super::snapshot_input::precheck(&given, &budget)?;
        let migrated = py
            .import("protocore.runtime.query_engine")?
            .getattr("migrate_snapshot")?
            .call1((given,))?;
        let input = super::snapshot_input::snapshot_document(&migrated, &budget)?;
        self.snapshot = input.document;
        self.messages = input.given;
        let host = self.host.bind(py);
        self.engine.set_config(
            host.get()
                .native_config(&host.as_any().getattr("config")?)?,
        );
        Ok(())
    }

    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let this = *self;
        Box::pin(async move {
            // The reference reads `time.time()` / `time.monotonic()` (`:3694-3699`,
            // the deadline re-anchor) and every later reading of the run's
            // clock (the snapshot's elapsed seconds, the deadline, the run's
            // stamp) reads them too: from here on the engine reads the host's
            // clock, patched or not.
            this.engine
                .set_clock(Box::new(crate::rt::py_clock::PyClock::new(drive.clone())));
            let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
            let cx = this.engine.call_cx(scope, drive.id());
            let lists = crate::engine::state_list::ListsBefore::capture(&this.engine);
            let given: Vec<_> = this
                .messages
                .iter()
                .map(|given| (given.index, given.message.clone()))
                .collect();
            match resume_from_snapshot_with(&this.engine, &cx, &this.snapshot, &given).await {
                Ok(outcome) => Ok(Some(Box::new(Resumed {
                    host: this.host,
                    outcome,
                    lists,
                    engine: this.engine.clone(),
                    objects: this
                        .messages
                        .into_iter()
                        .filter_map(|given| given.object.map(|object| (given.message, object)))
                        .collect(),
                }) as Box<dyn IntoPy>)),
                Err(error) => Err(resume_failure(error)),
            }
        })
    }
}

/// What the snapshot reads off a pool or a chain, read here off the host's
/// objects as the reference reads them (`query_engine.py:3407-3411`,
/// `_live_background_task_ids` at `:3532`): the caller is on the loop's
/// thread, outside any drive. `None` when the engine has neither.
fn host_reads(
    slf: &Bound<'_, QueryEngineCore>,
    engine: &QueryEngine,
) -> PyResult<Option<protocore::runtime::query_engine::snapshot::HostReads>> {
    let ports = engine.ports();
    if ports.background_pool.is_none() && ports.provider_chain.is_none() {
        return Ok(None);
    }
    let mut reads = protocore::runtime::query_engine::snapshot::HostReads::default();
    reads.background_task_ids = live_background_task_ids(slf.as_any())?;
    let chain = slf.as_any().getattr("provider_chain")?;
    if !chain.is_none() {
        reads.provider_chain_model_name = Some(
            chain
                .call_method0("current_model_name")?
                .extract::<String>()?,
        );
    }
    Ok(Some(reads))
}

#[pymethods]
impl QueryEngineCore {
    /// `async resume_from_snapshot(snapshot)`: at the coroutine's first step
    /// the snapshot is brought to the current schema (`migrate_snapshot`,
    /// [`Resume::admit`]), then the engine is restored from it, or nothing
    /// changes. Making the coroutine reads nothing.
    fn resume_from_snapshot<'py>(
        slf: &Bound<'py, Self>,
        snapshot: Bound<'py, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let engine = slf.get().engine("resume_from_snapshot")?;
        Ok(host_awaitable(
            py,
            Box::new(Resume {
                engine: engine.clone(),
                host: slf.clone().unbind(),
                given: Some(snapshot.unbind()),
                snapshot: Map::new(),
                messages: Vec::new(),
            }),
        )?
        .into_any())
    }

    /// `snapshot()`: the flat payload another process resumes the run from.
    fn snapshot<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let engine = slf.get().engine("snapshot")?;
        // The config as the host holds it now (`engine.config = replace(...)`).
        engine.set_config(slf.get().native_config(&slf.as_any().getattr("config")?)?);
        let source = engine
            .seams()
            .snapshot
            .clone()
            .ok_or_else(|| turn_error(TurnError::unbuilt("resume", "engine.snapshot()")))?;
        // `self.run_state` is the host's object: what the host put on it is
        // read in first, and what the snapshot minted on it written back.
        let run_state = slf.as_any().getattr("run_state")?;
        let run_state = run_state
            .cast::<crate::bind::contracts_core::run_state::PyRunScopedState>()
            .ok();
        let handle = match run_state {
            Some(state) => Some(crate::bind::contracts_core::run_state::native_handle(
                state,
            )?),
            None => None,
        };
        // The history is held shared: each message's dump is kept as Python
        // objects beside the engine and a snapshot is handed a copy
        // (`rt::snapshot_py`).
        let payload = source
            .snapshot_outside_a_drive(engine, host_reads(slf, engine)?.as_ref())
            .map_err(turn_error)?;
        if let (Some(state), Some(handle)) = (run_state, handle.as_ref()) {
            crate::bind::contracts_core::run_state::adopt_allowances(state, handle)?;
        }
        let made = crate::rt::snapshot_py::snapshot_to_py(py, engine, &payload);
        // The payload's drop walks its values as deep as they nest: on the
        // stack the crate's walks are measured against, not on what is left
        // of a small host thread's.
        protocore::exec::stack::deep(move || drop(payload));
        Ok(made?.into_any())
    }

    /// `queued()`.
    fn queued<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        call(slf, "queued_items", (slf,), None)
    }

    /// `queue_input(kind, text, *, attachments=None, item_id=None)`.
    #[pyo3(signature = (kind, text, *, attachments = None, item_id = None))]
    fn queue_input<'py>(
        slf: &Bound<'py, Self>,
        kind: Bound<'py, PyAny>,
        text: Bound<'py, PyAny>,
        attachments: Option<Bound<'py, PyAny>>,
        item_id: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(slf.py());
        kwargs.set_item("attachments", attachments)?;
        kwargs.set_item("item_id", item_id)?;
        call(slf, "queue_input", (slf, kind, text), Some(&kwargs))
    }

    /// `withdraw_queued(item_id)`.
    fn withdraw_queued<'py>(
        slf: &Bound<'py, Self>,
        item_id: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        call(slf, "withdraw_queued", (slf, item_id), None)
    }

    /// `promote_queued(item_id)`.
    fn promote_queued<'py>(
        slf: &Bound<'py, Self>,
        item_id: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        call(slf, "promote_queued", (slf, item_id), None)
    }

    /// `load_queued(steer, follow_up)`.
    fn load_queued<'py>(
        slf: &Bound<'py, Self>,
        steer: Bound<'py, PyAny>,
        follow_up: Bound<'py, PyAny>,
    ) -> PyResult<()> {
        call(slf, "load_queued", (slf, steer, follow_up), None)?;
        Ok(())
    }

    /// `merge_queued(stored_steer, stored_follow_up)`.
    fn merge_queued<'py>(
        slf: &Bound<'py, Self>,
        stored_steer: Bound<'py, PyAny>,
        stored_follow_up: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        call(
            slf,
            "merge_queued",
            (slf, stored_steer, stored_follow_up),
            None,
        )
    }
}

/// `from protocore.runtime.live_control import <name>; return <name>(...)`.
fn call<'py, A>(
    slf: &Bound<'py, QueryEngineCore>,
    name: &str,
    args: A,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>>
where
    A: pyo3::call::PyCallArgs<'py>,
{
    crate::bind::leaves::facade_attr(slf.py(), LIVE_CONTROL, name)?.call(args, kwargs)
}

/// `_live_background_task_ids()` (`query_engine.py:3544`): the ids of this
/// session's background commands that have not finished, sorted, read off
/// the host's pool as the reference reads them.
pub(crate) fn live_background_task_ids(engine: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let pool = engine.getattr("background_pool")?;
    if pool.is_none() {
        return Ok(Vec::new());
    }
    let session = engine.getattr("config")?.getattr("session_id")?;
    let terminal = crate::bind::leaves::facade_attr(
        engine.py(),
        "protocore.contracts.background",
        "BACKGROUND_TERMINAL_STATUSES",
    )?;
    let mut ids = Vec::new();
    for item in pool.call_method1("list", (session,))?.try_iter()? {
        let item = item?;
        if !terminal.contains(item.getattr("status")?)? {
            ids.push(item.getattr("id")?.extract::<String>()?);
        }
    }
    ids.sort();
    Ok(ids)
}

/// The keys `_restore_provider_chain_position` reads off a snapshot.
const CHAIN_KEYS: [&str; 3] = [
    "model_name",
    "provider_chain_advances",
    "provider_chain_model_name",
];

/// `await engine._restore_provider_chain_position(snapshot)` on the bridge.
struct SeatChain {
    engine: QueryEngine,
    host: Py<QueryEngineCore>,
    snapshot: Map<String, Value>,
}

/// After the native walk: `self.config = replace(self.config, model_name=...)`.
struct Seated {
    host: Py<QueryEngineCore>,
    model_name: String,
}

impl IntoPy for Seated {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let engine = self.host.bind(py).as_any();
        let fields = PyDict::new(py);
        fields.set_item("model_name", &self.model_name)?;
        let replaced = py
            .import("dataclasses")?
            .getattr("replace")?
            .call((engine.getattr("config")?,), Some(&fields))?;
        engine.setattr("config", replaced)?;
        Ok(py.None())
    }
}

impl TurnBody for SeatChain {
    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let this = *self;
        Box::pin(async move {
            let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
            let cx = this.engine.call_cx(scope, drive.id());
            match protocore::runtime::query_engine::resume::restore_provider_chain_position(
                &this.engine,
                &cx,
                &this.snapshot,
            )
            .await
            {
                Ok(model_name) => Ok(Some(Box::new(Seated {
                    host: this.host,
                    model_name,
                }) as Box<dyn IntoPy>)),
                Err(error) => Err(resume_failure(error)),
            }
        })
    }
}

#[pymethods]
impl QueryEngineCore {
    /// The native half of `async _restore_provider_chain_position(snapshot)`
    /// (`wrapper.py` awaits it from a coroutine function): the three keys
    /// the reference reads, with `snapshot.get`, and the walk on a drive.
    /// A value JSON cannot carry reads as absent, which every check of the
    /// reference treats as it treats a value of the wrong type.
    fn _seat_provider_chain(
        slf: &Bound<'_, Self>,
        snapshot: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let engine = slf.get().engine("_restore_provider_chain_position")?;
        let mut read = Map::new();
        for key in CHAIN_KEYS {
            let value = snapshot.call_method1("get", (key,))?;
            if value.is_none() {
                continue;
            }
            if let Ok(value) = crate::types::pydantic::depythonize::<Value>(&value) {
                read.insert(key.to_owned(), value);
            }
        }
        engine.set_config(slf.get().native_config(&slf.as_any().getattr("config")?)?);
        Ok(host_awaitable(
            py,
            Box::new(SeatChain {
                engine: engine.clone(),
                host: slf.clone().unbind(),
                snapshot: read,
            }),
        )?
        .into_any())
    }
}

/// `engine._provider_chain_advances`: the rungs the run stepped down,
/// which the snapshot writes and a resume walks from.
fn get_chain_advances(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .with_state_host(|s| s.provider_chain_advances)
        .into_py_any(py)
}

fn set_chain_advances(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = crate::engine::slot_attrs::engine_count("_provider_chain_advances", value)?;
    engine.with_state_host(|s| s.provider_chain_advances = value);
    Ok(())
}

/// `engine._skill_catalog_block`: the run's catalogue block, `None` until
/// built.
fn get_catalog_block(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .with_state_host(|s| s.skill_catalog_block.clone())
        .into_py_any(py)
}

fn set_catalog_block(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: Option<String> = value.extract()?;
    engine.with_state_host(|s| s.skill_catalog_block = value);
    Ok(())
}

/// `engine._resumed_skill_catalog_sha256`: the digest a resume recorded.
fn get_resumed_digest(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .with_state_host(|s| s.resumed_skill_catalog_sha256.clone())
        .into_py_any(py)
}

fn set_resumed_digest(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: Option<String> = value.extract()?;
    engine.with_state_host(|s| s.resumed_skill_catalog_sha256 = value);
    Ok(())
}

/// `engine._resumed_background_task_ids`: a tuple of the ids a resume
/// recorded.
fn get_resumed_tasks(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let ids = engine.with_state_host(|s| s.resumed_background_task_ids.clone());
    Ok(pyo3::types::PyTuple::new(py, ids)?.into_any().unbind())
}

fn set_resumed_tasks(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let ids = value
        .try_iter()?
        .map(|i| i?.extract::<String>())
        .collect::<PyResult<Vec<_>>>()?;
    engine.with_state_host(|s| s.resumed_background_task_ids = ids);
    Ok(())
}

/// `engine._run_delegated`.
fn get_delegated(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine.with_state_host(|s| s.run_delegated).into_py_any(py)
}

fn set_delegated(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = value.is_truthy()?;
    engine.with_state_host(|s| s.run_delegated = value);
    Ok(())
}

/// `engine._run_started_monotonic` / `engine._run_started_epoch`: the
/// deadline clock's anchors (0.0 until the run is stamped).
fn get_started_monotonic(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .with_state_host(|s| s.run_started_monotonic)
        .into_py_any(py)
}

fn set_started_monotonic(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: f64 = value.extract()?;
    engine.with_state_host(|s| s.run_started_monotonic = value);
    Ok(())
}

fn get_started_epoch(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .with_state_host(|s| s.run_started_epoch)
        .into_py_any(py)
}

fn set_started_epoch(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: f64 = value.extract()?;
    engine.with_state_host(|s| s.run_started_epoch = value);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    use crate::engine::slot_attrs::{SlotAttr, SlotGet, SlotSet, register};
    for (name, get, set) in [
        (
            "_provider_chain_advances",
            get_chain_advances as SlotGet,
            set_chain_advances as SlotSet,
        ),
        ("_skill_catalog_block", get_catalog_block, set_catalog_block),
        (
            "_resumed_skill_catalog_sha256",
            get_resumed_digest,
            set_resumed_digest,
        ),
        (
            "_resumed_background_task_ids",
            get_resumed_tasks,
            set_resumed_tasks,
        ),
        ("_run_delegated", get_delegated, set_delegated),
        (
            "_run_started_monotonic",
            get_started_monotonic,
            set_started_monotonic,
        ),
        ("_run_started_epoch", get_started_epoch, set_started_epoch),
    ] {
        register(
            m.py(),
            SlotAttr {
                name,
                area: "resume",
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}
