// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.history_persist`: `persist_history`,
//! `history_rewrite`, `HistoryPersister`, `OrderedHistoryPersister` and
//! `_whole`. `HistoryDelta` is the facade's copy of the pin's field-only
//! dataclass; `HistoryPersistError` is the facade's exception.
//!
//! `persist_history` reads the engine's attributes as the reference does and
//! lets the crate decide (`delta_shape`) from lengths and identities: the
//! marker's weak references are called and compared with `is`.
//!
//! `OrderedHistoryPersister` keeps the reference's tasks: each hand-over is an
//! `asyncio.Task` on the running loop, named by the persister, discarded
//! from `_tasks` by its done-callback; its coroutine is native. The rules of
//! the chain (`history_persist.py:236-290`) are the crate's `WriteChain`:
//! whether a write still has work when its turn comes, whether it writes the
//! history whole, what a landed or a lost write does to the chain, and
//! whether a loss queues a repair. The persister's Python references (the
//! tail, the repair task, the store's error) sit behind a lock that is only
//! ever held to copy or swap a reference, never across a Python call.

use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::PortError;
use protocore::runtime::history_persist::{
    DEFAULT_PERSIST_TASK_NAME, LOGGER, PERSIST_BEHIND_MESSAGE, StartPlan, WRITE_FAILED_MESSAGE,
    WriteChain, delta_shape, history_rewrite_by, prefer_live,
};
use pyo3::exceptions::PyNotImplementedError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySet, PyTuple};

use super::convert::{Awaiting, Resumed, dict_of};
use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};
use crate::bind::leaves::{add_function, facade_attr};
use crate::bind::resume::history_marker::marker_object;
use crate::engine::core::QueryEngineCore;
use crate::rt::host_error::is_cancelled;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.history_persist";

/// `_whole(history, state_changed)`: a delta that replaces what the store
/// holds with ``history``.
#[pyfunction]
fn _whole<'py>(
    py: Python<'py>,
    history: Bound<'py, PyAny>,
    state_changed: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("history", history)?;
    kwargs.set_item("appended", PyTuple::empty(py))?;
    kwargs.set_item("persisted_through", 0)?;
    kwargs.set_item("rewritten", true)?;
    kwargs.set_item("session_state_changed", state_changed)?;
    facade_attr(py, MODULE, "HistoryDelta")?.call((), Some(&kwargs))
}

fn tuple_of<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(obj.py(), obj.try_iter()?.collect::<PyResult<Vec<_>>>()?)
}

/// Whether `engine.<name>` is the engine's own descriptor: no class between
/// the engine's and the instance's replaced it (a data descriptor, so the
/// instance's dictionary cannot).
fn reads_own(engine: &Bound<'_, QueryEngineCore>, name: &str) -> bool {
    let own = engine.py().get_type::<QueryEngineCore>().getattr(name);
    let found = engine.get_type().getattr(name);
    matches!((own, found), (Ok(own), Ok(found)) if own.is(&found))
}

/// `callable(getattr(engine, name, None))`.
fn callable_attr<'py>(engine: &Bound<'py, PyAny>, name: &str) -> Option<Bound<'py, PyAny>> {
    engine.getattr(name).ok().filter(|attr| attr.is_callable())
}

/// Hand the store what changed in the working history, if anything did.
#[pyfunction]
pub(crate) fn persist_history(py: Python<'_>, engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let incremental = callable_attr(engine, "persist_history_delta");
    let persister = callable_attr(engine, "persist_session_history");
    if incremental.is_none() && persister.is_none() {
        return Ok(());
    }
    // The engine's own attributes, when the host replaced neither (its
    // class reads both through the engine's own descriptors): the marker
    // and the history are then
    // compared without handing the host any message, so a round with
    // nothing to hand over leaves every message nothing of the host reaches
    // as it was (`engine/history.rs`, a sealed message). What the store is
    // handed it can reach, and is handed as the reference hands it.
    let own = engine
        .cast::<QueryEngineCore>()
        .ok()
        .filter(|core| reads_own(core, "history") && reads_own(core, "persisted_history_marker"));
    let persisted = match own {
        Some(core) => marker_object(core, false)?.into_bound(py),
        None => engine.getattr("persisted_history_marker")?,
    };
    let kept = match own {
        Some(core) => core.get().history_object(py)?,
        None => None,
    };
    let kept = kept.map(|history| {
        let snapshot = history.borrow().snapshot_kept();
        (history, snapshot)
    });
    let handed = match kept {
        Some(_) => None,
        None => Some(tuple_of(&engine.getattr("history")?)?),
    };
    let history_len = match (&kept, &handed) {
        (Some((_, snapshot)), _) => snapshot.len(),
        (None, Some(handed)) => handed.len(),
        (None, None) => 0,
    };
    let known: Option<Bound<'_, PyTuple>> = if persisted.is_none() {
        None
    } else {
        Some(tuple_of(&persisted)?)
    };
    let mut failure: Option<PyErr> = None;
    let mut same = |index: usize| -> bool {
        if failure.is_some() {
            return true;
        }
        let result = (|| -> PyResult<bool> {
            let before = known
                .as_ref()
                .expect("a marker to compare")
                .get_item(index)?
                .call0()?;
            let now = match (&kept, &handed) {
                (Some((history, snapshot)), _) => match snapshot.get_shared(index) {
                    Some(message) => history.borrow().object_kept(py, message)?,
                    None => None,
                },
                (None, Some(handed)) => Some(handed.get_item(index)?),
                (None, None) => None,
            };
            Ok(now.is_some_and(|now| before.is(now)))
        })();
        result.unwrap_or_else(|error| {
            failure = Some(error);
            true
        })
    };
    let state_changed = engine.getattr("session_state_changed")?;
    let shape = delta_shape(
        known.as_ref().map(|k| k.len()),
        history_len,
        &mut same,
        state_changed.is_truthy()?,
    );
    if let Some(error) = failure {
        return Err(error);
    }
    let Some(shape) = shape else {
        return Ok(());
    };
    // Handed to the store from here on.
    let history = match handed {
        Some(handed) => handed,
        None => tuple_of(&engine.getattr("history")?)?,
    };
    let epoch = engine.getattr("persisted_history_epoch")?;
    if let Some(incremental) = incremental {
        let appended = if shape.rewritten {
            PyTuple::empty(py)
        } else {
            history.get_slice(shape.known, history.len())
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("history", &history)?;
        kwargs.set_item("appended", appended)?;
        kwargs.set_item("persisted_through", shape.persisted_through())?;
        kwargs.set_item("rewritten", shape.rewritten)?;
        kwargs.set_item("session_state_changed", &state_changed)?;
        let delta = facade_attr(py, MODULE, "HistoryDelta")?.call((), Some(&kwargs))?;
        incremental.call1((engine, delta))?;
    } else if let Some(persister) = persister {
        persister.call1((engine,))?;
    }
    if engine.getattr("persisted_history_epoch")?.ne(&epoch)? {
        // The store disowned the write from inside it. Believe the store.
        return Ok(());
    }
    engine.call_method1("note_history_persisted", (history,))?;
    engine.call_method0("note_session_state_persisted")?;
    Ok(())
}

/// Which messages of ``before`` are gone from ``after``, and which of
/// ``after`` are new, by position.
#[pyfunction]
fn history_rewrite<'py>(
    py: Python<'py>,
    before: &Bound<'py, PyAny>,
    after: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let ids = |seq: &Bound<'py, PyAny>| -> PyResult<Vec<usize>> {
        seq.try_iter()?
            .map(|item| Ok(item?.as_ptr() as usize))
            .collect()
    };
    dict_of(py, &history_rewrite_by(&ids(before)?, &ids(after)?))
}

/// The store's side of the contract, for a host that would rather subclass.
#[pyclass(
    name = "HistoryPersister",
    module = "protocore.runtime.history_persist",
    subclass,
    frozen
)]
pub(crate) struct PyHistoryPersister;

#[pymethods]
impl PyHistoryPersister {
    /// The pin's class defines no `__init__`: arguments are refused unless
    /// a subclass's `__init__` takes them.
    #[new]
    #[classmethod]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        cls: &Bound<'_, pyo3::types::PyType>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        if (!args.is_empty() || kwargs.is_some_and(|kw| !kw.is_empty()))
            && crate::types::interpreter::takes_objects_init(cls)?
            && let Some(error) = crate::types::interpreter::no_arguments(
                cls.py(),
                &cls.name()?.to_string(),
                args,
                kwargs,
            )
        {
            return Err(error);
        }
        Ok(Self)
    }

    /// Write the engine's working history out in full.
    fn persist_session_history(&self, _engine: &Bound<'_, PyAny>) -> PyResult<()> {
        Err(PyNotImplementedError::new_err(()))
    }

    /// Write what changed. Falls back to the full write.
    fn persist_history_delta(
        slf: &Bound<'_, Self>,
        engine: &Bound<'_, PyAny>,
        _delta: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        slf.call_method1("persist_session_history", (engine,))?;
        Ok(())
    }
}

/// The persister's Python references besides its tasks.
#[derive(Default)]
struct Refs {
    tail: Option<Py<PyAny>>,
    repair: Option<Py<PyAny>>,
    error: Option<Py<PyAny>>,
}

crate::gc::trace_fields!(Refs {
    tail,
    repair,
    error
});

/// A store's write deferred off the loop, in order, with a flush.
#[pyclass(
    name = "OrderedHistoryPersister",
    module = "protocore.runtime.history_persist",
    extends = PyHistoryPersister,
    subclass,
    frozen
)]
pub(crate) struct PyOrderedHistoryPersister {
    write: Py<PyAny>,
    name: Py<PyAny>,
    tasks: Py<PySet>,
    chain: WriteChain,
    refs: LevelLock<Refs>,
}

crate::gc::gc_class!(PyOrderedHistoryPersister {
    traverse: [write, name, tasks, refs],
    clear_shared: [refs]
});

fn clone_opt(py: Python<'_>, value: &Option<Py<PyAny>>) -> Option<Py<PyAny>> {
    value.as_ref().map(|v| v.clone_ref(py))
}

fn none_or(py: Python<'_>, value: Option<Py<PyAny>>) -> Py<PyAny> {
    value.unwrap_or_else(|| py.None())
}

impl PyOrderedHistoryPersister {
    fn tail(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.refs.with(|refs| clone_opt(py, &refs.tail))
    }

    fn enqueue<'py>(
        slf: &Bound<'py, Self>,
        engine: &Bound<'py, PyAny>,
        delta: &Bound<'py, PyAny>,
        repair: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let this = slf.get();
        let event_loop = py.import("asyncio")?.call_method0("get_running_loop")?;
        let prior = this.tail(py);
        let body = RunBody {
            persister: slf.clone().unbind(),
            engine: engine.clone().unbind(),
            delta: delta.clone().unbind(),
            prior,
            repair,
            state: RunState::Start,
        };
        let coro = NativeCoroutine::new(py, "OrderedHistoryPersister._run", body)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("name", this.name.bind(py))?;
        let task = event_loop.call_method("create_task", (coro,), Some(&kwargs))?;
        let stored = task.clone().unbind();
        this.refs.with(|refs| refs.tail = Some(stored));
        let tasks = this.tasks.bind(py);
        tasks.add(&task)?;
        task.call_method1("add_done_callback", (tasks.getattr("discard")?,))?;
        Ok(task)
    }

    fn lost(
        slf: &Bound<'_, Self>,
        engine: &Bound<'_, PyAny>,
        error: &Bound<'_, PyAny>,
        schedule_repair: bool,
    ) -> PyResult<()> {
        let py = slf.py();
        let this = slf.get();
        let repair = this.refs.with(|refs| clone_opt(py, &refs.repair));
        let repair_running = match repair {
            Some(task) => !task.bind(py).call_method0("done")?.is_truthy()?,
            None => false,
        };
        let queue = this.chain.lost(
            PortError::exception(["Exception"], error.str()?.to_str()?.to_string()),
            schedule_repair,
            repair_running,
        );
        let stored = error.clone().unbind();
        this.refs.with(|refs| refs.error = Some(stored));
        engine.call_method0("forget_persisted_history")?;
        if !queue {
            return Ok(());
        }
        let history = tuple_of(&engine.getattr("history")?)?;
        let delta = _whole(
            py,
            history.into_any(),
            pyo3::types::PyBool::new(py, false).to_owned().into_any(),
        )?;
        let task = Self::enqueue(slf, engine, &delta, true)?.unbind();
        this.refs.with(|refs| refs.repair = Some(task));
        Ok(())
    }
}

#[pymethods]
impl PyOrderedHistoryPersister {
    #[new]
    #[pyo3(signature = (write, *, name = None))]
    fn new(
        py: Python<'_>,
        write: Py<PyAny>,
        name: Option<Py<PyAny>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        Ok(
            PyClassInitializer::from(PyHistoryPersister).add_subclass(Self {
                write,
                name: match name {
                    Some(name) => name,
                    None => DEFAULT_PERSIST_TASK_NAME
                        .into_pyobject(py)?
                        .into_any()
                        .unbind(),
                },
                tasks: PySet::empty(py)?.unbind(),
                chain: WriteChain::new(),
                refs: LevelLock::new(Level::Cell, Refs::default()),
            }),
        )
    }

    /// Make ``engine`` hand its history to this persister.
    fn attach(slf: &Bound<'_, Self>, engine: &Bound<'_, PyAny>) -> PyResult<()> {
        engine.setattr(
            "persist_session_history",
            slf.getattr("persist_session_history")?,
        )?;
        engine.setattr(
            "persist_history_delta",
            slf.getattr("persist_history_delta")?,
        )?;
        Ok(())
    }

    /// Writes queued or running.
    #[getter]
    fn pending(&self, py: Python<'_>) -> usize {
        self.tasks.bind(py).len()
    }

    /// Whether a write was lost and nothing has written the history whole since.
    #[getter]
    fn behind(&self) -> bool {
        self.chain.behind()
    }

    #[getter]
    fn _write(&self, py: Python<'_>) -> Py<PyAny> {
        self.write.clone_ref(py)
    }

    #[getter]
    fn _name(&self, py: Python<'_>) -> Py<PyAny> {
        self.name.clone_ref(py)
    }

    #[getter]
    fn _tasks(&self, py: Python<'_>) -> Py<PySet> {
        self.tasks.clone_ref(py)
    }

    #[getter]
    fn _tail(&self, py: Python<'_>) -> Py<PyAny> {
        none_or(py, self.tail(py))
    }

    #[getter]
    fn _repair(&self, py: Python<'_>) -> Py<PyAny> {
        none_or(py, self.refs.with(|refs| clone_opt(py, &refs.repair)))
    }

    #[getter]
    fn _error(&self, py: Python<'_>) -> Py<PyAny> {
        none_or(py, self.refs.with(|refs| clone_opt(py, &refs.error)))
    }

    #[getter]
    fn _behind(&self) -> bool {
        self.chain.behind()
    }

    /// Queue a whole write of the engine's history.
    fn persist_session_history(slf: &Bound<'_, Self>, engine: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        let history = tuple_of(&engine.getattr("history")?)?;
        let delta = _whole(
            py,
            history.into_any(),
            engine.getattr("session_state_changed")?,
        )?;
        Self::enqueue(slf, engine, &delta, false)?;
        Ok(())
    }

    /// Queue ``delta`` behind every write handed over before it.
    fn persist_history_delta(
        slf: &Bound<'_, Self>,
        engine: &Bound<'_, PyAny>,
        delta: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        Self::enqueue(slf, engine, delta, false)?;
        Ok(())
    }

    /// Wait until every queued write has finished; raise if the store is behind.
    fn flush(slf: &Bound<'_, Self>) -> PyResult<Py<NativeCoroutine>> {
        NativeCoroutine::new(
            slf.py(),
            "OrderedHistoryPersister.flush",
            FlushBody {
                persister: slf.clone().unbind(),
                waiting: None,
            },
        )
    }

    /// Cancel every queued write, for a shutdown that cannot wait for them.
    fn cancel(&self, py: Python<'_>) -> PyResult<()> {
        let tasks = PyList::new(py, self.tasks.bind(py).iter())?;
        for task in tasks.iter() {
            task.call_method0("cancel")?;
        }
        Ok(())
    }

    #[pyo3(signature = (engine, delta, *, repair = false))]
    fn _enqueue<'py>(
        slf: &Bound<'py, Self>,
        engine: &Bound<'py, PyAny>,
        delta: &Bound<'py, PyAny>,
        repair: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        Self::enqueue(slf, engine, delta, repair)
    }

    #[pyo3(signature = (engine, exc, *, schedule_repair))]
    fn _lost(
        slf: &Bound<'_, Self>,
        engine: &Bound<'_, PyAny>,
        exc: &Bound<'_, PyAny>,
        schedule_repair: bool,
    ) -> PyResult<()> {
        Self::lost(slf, engine, exc, schedule_repair)
    }
}

enum RunState {
    Start,
    WaitPrior(Awaiting),
    Writing(Awaiting, bool),
    Done,
}

impl crate::gc::Trace for RunState {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        match self {
            RunState::WaitPrior(awaiting) | RunState::Writing(awaiting, _) => {
                crate::gc::Trace::trace(awaiting, visit)
            }
            RunState::Start | RunState::Done => Ok(()),
        }
    }
}

/// The coroutine of one queued write (`OrderedHistoryPersister._run`).
struct RunBody {
    persister: Py<PyOrderedHistoryPersister>,
    engine: Py<PyAny>,
    delta: Py<PyAny>,
    prior: Option<Py<PyAny>>,
    repair: bool,
    state: RunState,
}

impl RunBody {
    /// The write's turn has come: skip it, or start the store's write.
    fn begin(&mut self, py: Python<'_>) -> PyResult<Step> {
        let persister = self.persister.bind(py);
        let this = persister.get();
        let delta = match this.chain.plan_start(self.repair) {
            StartPlan::Skip => return Ok(Step::Return(py.None())),
            StartPlan::AsHanded => self.delta.bind(py).clone(),
            StartPlan::Whole => {
                let delta = self.delta.bind(py);
                let live = tuple_of(&self.engine.bind(py).getattr("history")?)?;
                let handed = delta.getattr("history")?;
                let history = if prefer_live(live.len(), handed.len()?) {
                    live.into_any()
                } else {
                    handed
                };
                _whole(py, history, delta.getattr("session_state_changed")?)?
            }
        };
        let rewritten = delta.getattr("rewritten")?.is_truthy()?;
        let write = this.write.bind(py).call1((delta,))?;
        let (awaiting, first) = Awaiting::start(&write)?;
        self.writing(py, awaiting, rewritten, first)
    }

    fn writing(
        &mut self,
        py: Python<'_>,
        awaiting: Awaiting,
        rewritten: bool,
        resumed: Resumed,
    ) -> PyResult<Step> {
        match resumed {
            Resumed::Yield(value) => {
                self.state = RunState::Writing(awaiting, rewritten);
                Ok(Step::Yield(value))
            }
            Resumed::Done(_) => {
                self.persister.bind(py).get().chain.landed(rewritten);
                Ok(Step::Return(py.None()))
            }
        }
    }

    /// The `except` clauses of the reference's `_run`.
    fn failed(&mut self, py: Python<'_>, error: PyErr) -> PyResult<Step> {
        self.state = RunState::Done;
        let persister = self.persister.bind(py);
        let engine = self.engine.bind(py);
        let value = error.value(py).clone().into_any();
        if is_cancelled(py, &error) {
            PyOrderedHistoryPersister::lost(persister, engine, &value, false)?;
            return Err(error);
        }
        if !crate::surface::unbuilt::caught_by_except_exception(py, &error) {
            return Err(error);
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("exc_info", &value)?;
        py.import("logging")?
            .call_method1("getLogger", (LOGGER,))?
            .call_method("warning", (WRITE_FAILED_MESSAGE,), Some(&kwargs))?;
        PyOrderedHistoryPersister::lost(persister, engine, &value, !self.repair)?;
        Ok(Step::Return(py.None()))
    }

    fn advance(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match std::mem::replace(&mut self.state, RunState::Done) {
            RunState::Start => {
                if let Some(prior) = self.prior.take() {
                    let prior = prior.bind(py);
                    if !prior.call_method0("done")?.is_truthy()? {
                        let wait = py
                            .import("asyncio")?
                            .call_method1("wait", (PyList::new(py, [prior])?,))?;
                        let (awaiting, first) = Awaiting::start(&wait)?;
                        return match first {
                            Resumed::Yield(value) => {
                                self.state = RunState::WaitPrior(awaiting);
                                Ok(Step::Yield(value))
                            }
                            Resumed::Done(_) => self.begin(py),
                        };
                    }
                }
                self.begin(py)
            }
            RunState::WaitPrior(awaiting) => match awaiting.resume(py, input)? {
                Resumed::Yield(value) => {
                    self.state = RunState::WaitPrior(awaiting);
                    Ok(Step::Yield(value))
                }
                Resumed::Done(_) => self.begin(py),
            },
            RunState::Writing(awaiting, rewritten) => {
                let resumed = awaiting.resume(py, input)?;
                self.writing(py, awaiting, rewritten, resumed)
            }
            RunState::Done => Err(pyo3::exceptions::PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
        }
    }
}

crate::gc::trace_fields!(RunBody {
    persister,
    engine,
    delta,
    prior,
    state
});

impl Body for RunBody {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::Trace::trace(self, visit)
    }

    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match (&self.state, input) {
            // Thrown before the body started: the reference's `try` is not
            // entered either.
            (RunState::Start, Input::Throw(error)) | (RunState::Done, Input::Throw(error)) => {
                self.state = RunState::Done;
                Err(error)
            }
            (RunState::Done, Input::Send(_)) => Err(pyo3::exceptions::PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
            (_, input) => match self.advance(py, input) {
                Ok(step) => Ok(step),
                Err(error) => self.failed(py, error),
            },
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        match std::mem::replace(&mut self.state, RunState::Done) {
            RunState::WaitPrior(awaiting) | RunState::Writing(awaiting, _) => awaiting.close(py),
            _ => Ok(()),
        }
    }
}

/// The coroutine of `OrderedHistoryPersister.flush`.
struct FlushBody {
    persister: Py<PyOrderedHistoryPersister>,
    waiting: Option<Awaiting>,
}

impl FlushBody {
    fn check(&mut self, py: Python<'_>) -> PyResult<Step> {
        loop {
            let this = self.persister.bind(py).get();
            let Some(tail) = this.tail(py) else {
                break;
            };
            let tail = tail.bind(py);
            if tail.call_method0("done")?.is_truthy()? {
                break;
            }
            // A failing write queues its repair before it finishes, so a
            // tail that is done is the last write there is.
            let wait = py
                .import("asyncio")?
                .call_method1("wait", (PyList::new(py, [tail])?,))?;
            let (awaiting, first) = Awaiting::start(&wait)?;
            match first {
                Resumed::Yield(value) => {
                    self.waiting = Some(awaiting);
                    return Ok(Step::Yield(value));
                }
                Resumed::Done(_) => continue,
            }
        }
        let this = self.persister.bind(py).get();
        if this.chain.behind() {
            let error =
                facade_attr(py, MODULE, "HistoryPersistError")?.call1((PERSIST_BEHIND_MESSAGE,))?;
            let cause = this.refs.with(|refs| clone_opt(py, &refs.error));
            error.setattr("__cause__", none_or(py, cause))?;
            return Err(PyErr::from_value(error));
        }
        Ok(Step::Return(py.None()))
    }
}

crate::gc::trace_fields!(FlushBody { persister, waiting });

impl Body for FlushBody {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::Trace::trace(self, visit)
    }

    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match self.waiting.take() {
            None => match input {
                Input::Throw(error) => Err(error),
                Input::Send(_) => self.check(py),
            },
            Some(awaiting) => match awaiting.resume(py, input)? {
                Resumed::Yield(value) => {
                    self.waiting = Some(awaiting);
                    Ok(Step::Yield(value))
                }
                Resumed::Done(_) => self.check(py),
            },
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        match self.waiting.take() {
            Some(awaiting) => awaiting.close(py),
            None => Ok(()),
        }
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add(
        "logger",
        py.import("logging")?.call_method1("getLogger", (MODULE,))?,
    )?;
    ns.add("HistoryPersister", py.get_type::<PyHistoryPersister>())?;
    ns.add(
        "OrderedHistoryPersister",
        py.get_type::<PyOrderedHistoryPersister>(),
    )?;
    for function in [
        wrap_pyfunction!(_whole, &ns)?,
        wrap_pyfunction!(persist_history, &ns)?,
        wrap_pyfunction!(history_rewrite, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
