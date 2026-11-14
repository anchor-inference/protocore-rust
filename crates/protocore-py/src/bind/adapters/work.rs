// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InMemoryWorkHandle`, `InMemoryWorkPool` and `InMemoryAgentDispatch`
//! (`tests_support/adapters.py:1625-1876`).
//!
//! Launched work is a task of the host's event loop, so a handle keeps the
//! `asyncio.Task` its work runs in and settles the work's record from the
//! task's done callback. The pool keeps the reference's public containers
//! (`records`, `handles`, `attached_sessions`, `observers`,
//! `stopped_sessions`) as the Python objects tests read and append to; its
//! counters and its logic are here. Records (`TaskRecord`), specs
//! (`WorkSpec`, `AgentRef`) and results (`SubagentResult`) are the
//! contract's classes - the types area's.

use indexmap::IndexMap;
use protocore::exec::lock::{Level, LevelLock};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyList, PySet, PyTuple};

use super::asyncdef::{AsyncMethod, Kind};
use super::llm::{MODULE, ready};
use super::then::{Next, coroutine};

const BACKGROUND: &str = "protocore.contracts.background";

fn arg<'py>(a: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    a.get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing argument {name:?}")))
}

fn is_cancelled(py: Python<'_>, error: &PyErr) -> bool {
    py.import("asyncio")
        .and_then(|m| m.getattr("CancelledError"))
        .is_ok_and(|class| error.is_instance(py, &class))
}

fn is_timeout(py: Python<'_>, error: &PyErr) -> bool {
    py.import("asyncio")
        .and_then(|m| m.getattr("TimeoutError"))
        .is_ok_and(|class| error.is_instance(py, &class))
}

// Handle ---------------------------------------------------------------------

/// `InMemoryWorkHandle(*, task_id, pool, run)`.
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryWorkHandle",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryWorkHandle {
    task_id: String,
    pool: Py<PyAny>,
    task: Py<PyAny>,
}

crate::gc::gc_class!(PyInMemoryWorkHandle {
    traverse: [pool, task]
});

/// `_settle(task)`: the record of finished work, announced once.
fn settle(
    py: Python<'_>,
    task_id: &str,
    pool: &Bound<'_, PyAny>,
    task: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let record = pool.call_method1("get", (task_id,))?;
    if record.is_none() || record.getattr("terminal")?.is_truthy()? {
        return Ok(());
    }
    record.setattr("finished_at", pool.call_method0("clock")?)?;
    if task.call_method0("cancelled")?.is_truthy()? {
        record.setattr("status", "stopped")?;
    } else {
        let exception = task.call_method0("exception")?;
        if !exception.is_none() {
            record.setattr("status", "failed")?;
            record.setattr("error", exception.str()?)?;
            record.setattr("exit_code", 1)?;
        } else {
            record.setattr("status", "succeeded")?;
            record.setattr("exit_code", 0)?;
        }
    }
    let _ = py;
    pool.call_method1("announce", (record,))?;
    Ok(())
}

#[pymethods]
impl PyInMemoryWorkHandle {
    #[new]
    #[pyo3(signature = (*, task_id, pool, run))]
    fn new(
        py: Python<'_>,
        task_id: String,
        pool: Py<PyAny>,
        run: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let task = py
            .import("asyncio")?
            .call_method1("ensure_future", (run,))?;
        let settled_id = task_id.clone();
        let settled_pool = pool.clone_ref(py);
        let callback = PyCFunction::new_closure(
            py,
            Some(c"_settle"),
            None,
            move |args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>| -> PyResult<()> {
                let py = args.py();
                settle(py, &settled_id, settled_pool.bind(py), &args.get_item(0)?)
            },
        )?;
        task.call_method1("add_done_callback", (callback,))?;
        Ok(Self {
            task_id,
            pool,
            task: task.unbind(),
        })
    }

    #[getter]
    fn _task_id(&self) -> &str {
        &self.task_id
    }

    #[getter]
    fn _pool(&self, py: Python<'_>) -> Py<PyAny> {
        self.pool.clone_ref(py)
    }

    #[getter]
    fn _task(&self, py: Python<'_>) -> Py<PyAny> {
        self.task.clone_ref(py)
    }

    fn identity(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let record = self.pool.bind(py).call_method1("get", (&self.task_id,))?;
        if record.is_none() {
            return Err(pyo3::exceptions::PyRuntimeError::new_err(format!(
                "pool lost the record for {}",
                self.task_id
            )));
        }
        Ok(record.unbind())
    }
}

fn handle_wait(i: &Bound<'_, PyAny>, _a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let task = i
        .cast::<PyInMemoryWorkHandle>()?
        .get()
        .task
        .clone_ref(i.py());
    coroutine(i.py(), "InMemoryWorkHandle.wait", move |py| {
        let shielded = py
            .import("asyncio")?
            .call_method1("shield", (task.bind(py),))?;
        Ok(Next::then(shielded, |_py, outcome| Next::done(outcome?)))
    })
}

fn handle_stop(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let handle = i.cast::<PyInMemoryWorkHandle>()?.clone().unbind();
    let grace: f64 = arg(a, "grace_seconds")?.extract()?;
    coroutine(i.py(), "InMemoryWorkHandle.stop", move |py| {
        let task = handle.get().task.clone_ref(py);
        if task.bind(py).call_method0("done")?.is_truthy()? {
            return Next::done(handle.get().identity(py)?);
        }
        let shield_target = task.clone_ref(py);
        // `task.cancel()`, then `await task` with `CancelledError` suppressed.
        let cancel_and_collect = move |py: Python<'_>| -> PyResult<Next> {
            task.bind(py).call_method0("cancel")?;
            let awaited = task.bind(py).clone();
            Ok(Next::then(awaited, move |py, outcome| match outcome {
                Err(error) if !is_cancelled(py, &error) => Err(error),
                _ => Next::done(handle.get().identity(py)?),
            }))
        };
        if grace > 0.0 {
            // `wait_for(shield(task), timeout=grace)` with `TimeoutError` and
            // `CancelledError` suppressed.
            let asyncio = py.import("asyncio")?;
            let shielded = asyncio.call_method1("shield", (shield_target.bind(py),))?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("timeout", grace)?;
            let waiting = asyncio.call_method("wait_for", (shielded,), Some(&kwargs))?;
            return Ok(Next::then(waiting, move |py, outcome| match outcome {
                Err(error) if !(is_cancelled(py, &error) || is_timeout(py, &error)) => Err(error),
                _ => cancel_and_collect(py),
            }));
        }
        cancel_and_collect(py)
    })
}

// Pool -------------------------------------------------------------------------

#[derive(Default)]
struct Counters {
    minted: u64,
    now: f64,
    woken: Vec<String>,
}

/// `InMemoryWorkPool()`.
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryWorkPool",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryWorkPool {
    records: Py<PyList>,
    handles: Py<PyDict>,
    attached_sessions: Py<PySet>,
    observers: Py<PyList>,
    stopped_sessions: Py<PyList>,
    counters: LevelLock<Counters>,
}

crate::gc::gc_class!(PyInMemoryWorkPool {
    traverse: [
        records,
        handles,
        attached_sessions,
        observers,
        stopped_sessions
    ]
});

impl PyInMemoryWorkPool {
    fn records_of<'py>(
        &self,
        py: Python<'py>,
        session_id: Option<&str>,
        scope: Option<&str>,
    ) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let mut out = Vec::new();
        for record in self.records.bind(py).iter() {
            let keep = match (session_id, scope) {
                (Some(session), _) => record.getattr("session_id")?.eq(session)?,
                (None, Some(scope)) => {
                    record.getattr("owner_scope")?.eq(scope)?
                        || record.getattr("session_id")?.eq(scope)?
                }
                (None, None) => true,
            };
            if keep {
                out.push(record);
            }
        }
        Ok(out)
    }
}

#[pymethods]
impl PyInMemoryWorkPool {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        Ok(Self {
            records: PyList::empty(py).unbind(),
            handles: PyDict::new(py).unbind(),
            attached_sessions: PySet::empty(py)?.unbind(),
            observers: PyList::empty(py).unbind(),
            stopped_sessions: PyList::empty(py).unbind(),
            counters: LevelLock::new(Level::Cell, Counters::default()),
        })
    }

    #[getter]
    fn records(&self, py: Python<'_>) -> Py<PyList> {
        self.records.clone_ref(py)
    }

    #[getter]
    fn handles(&self, py: Python<'_>) -> Py<PyDict> {
        self.handles.clone_ref(py)
    }

    #[getter]
    fn attached_sessions(&self, py: Python<'_>) -> Py<PySet> {
        self.attached_sessions.clone_ref(py)
    }

    #[getter]
    fn observers(&self, py: Python<'_>) -> Py<PyList> {
        self.observers.clone_ref(py)
    }

    #[getter]
    fn stopped_sessions(&self, py: Python<'_>) -> Py<PyList> {
        self.stopped_sessions.clone_ref(py)
    }

    #[getter]
    fn _minted(&self) -> u64 {
        self.counters.with(|c| c.minted)
    }

    #[getter]
    fn _now(&self) -> f64 {
        self.counters.with(|c| c.now)
    }

    #[getter]
    fn _woken<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PySet>> {
        PySet::new(py, self.counters.with(|c| c.woken.clone()))
    }

    fn clock(&self) -> f64 {
        self.counters.with(|c| c.now)
    }

    fn advance(&self, seconds: f64) {
        self.counters.with(|c| c.now += seconds);
    }

    fn announce(&self, py: Python<'_>, record: &Bound<'_, PyAny>) -> PyResult<()> {
        let observers: Vec<Bound<'_, PyAny>> = self.observers.bind(py).iter().collect();
        for observer in observers {
            observer.call1((record,))?;
        }
        Ok(())
    }

    fn handle(&self, py: Python<'_>, task_id: &str) -> PyResult<Py<PyAny>> {
        Ok(self
            .handles
            .bind(py)
            .get_item(task_id)?
            .map_or_else(|| py.None(), Bound::unbind))
    }

    fn owned_by<'py>(&self, py: Python<'py>, scope: &str) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, self.records_of(py, None, Some(scope))?)
    }

    fn subscribe(slf: &Bound<'_, Self>, on_terminal: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let observers = slf.get().observers.clone_ref(py);
        observers.bind(py).append(&on_terminal)?;
        let observer = on_terminal.unbind();
        let cancel = PyCFunction::new_closure(
            py,
            Some(c"_cancel"),
            None,
            move |args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>| -> PyResult<()> {
                let py = args.py();
                let observers = observers.bind(py);
                if observers.contains(observer.bind(py))? {
                    observers.call_method1("remove", (observer.bind(py),))?;
                }
                Ok(())
            },
        )?;
        Ok(cancel.into_any().unbind())
    }

    fn mark_session_attached(&self, py: Python<'_>, session_id: Bound<'_, PyAny>) -> PyResult<()> {
        self.attached_sessions.bind(py).add(session_id)
    }

    fn list<'py>(&self, py: Python<'py>, session_id: &str) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, self.records_of(py, Some(session_id), None)?)
    }

    fn get(&self, py: Python<'_>, task_id: &str) -> PyResult<Py<PyAny>> {
        for record in self.records.bind(py).iter() {
            if record.getattr("id")?.eq(task_id)? {
                return Ok(record.unbind());
            }
        }
        Ok(py.None())
    }

    fn drain_wakes<'py>(&self, py: Python<'py>, session_id: &str) -> PyResult<Bound<'py, PyList>> {
        let terminal = py
            .import(BACKGROUND)?
            .getattr("BACKGROUND_TERMINAL_STATUSES")?;
        let woken = self.counters.with(|c| c.woken.clone());
        let mut ids = Vec::new();
        for record in self.records_of(py, Some(session_id), None)? {
            let id: String = record.getattr("id")?.extract()?;
            if record.getattr("notify_on_finish")?.is_truthy()?
                && terminal.contains(record.getattr("status")?)?
                && !woken.contains(&id)
            {
                ids.push(id);
            }
        }
        self.counters.with(|c| {
            for id in &ids {
                if !c.woken.contains(id) {
                    c.woken.push(id.clone());
                }
            }
        });
        PyList::new(py, ids)
    }
}

fn pool_launch(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let pool = i.cast::<PyInMemoryWorkPool>()?.clone().unbind();
    let spec = arg(a, "spec")?.unbind();
    let start = arg(a, "start")?.unbind();
    coroutine(i.py(), "InMemoryWorkPool.launch", move |py| {
        let me = pool.get();
        let minted = me.counters.with(|c| {
            c.minted += 1;
            c.minted
        });
        let record = py
            .import(BACKGROUND)?
            .getattr("TaskRecord")?
            .call_method1("minted", (format!("task-{minted}"), spec.bind(py)))?;
        me.records.bind(py).append(&record)?;
        me.attached_sessions
            .bind(py)
            .add(spec.bind(py).getattr("session_id")?)?;
        record.setattr("status", "running")?;
        record.setattr("started_at", me.counters.with(|c| c.now))?;
        let id = record.getattr("id")?;
        let started = start.bind(py).call1((&id,))?;
        let record = record.unbind();
        let id = id.unbind();
        Ok(Next::then(started, move |py, handle| {
            pool.get().handles.bind(py).set_item(id.bind(py), handle?)?;
            Next::done(record)
        }))
    })
}

fn pool_stop(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let pool = i.cast::<PyInMemoryWorkPool>()?.clone().unbind();
    let task_id: String = arg(a, "task_id")?.extract()?;
    let grace = arg(a, "grace_seconds")?.unbind();
    coroutine(i.py(), "InMemoryWorkPool.stop", move |py| {
        let handle = pool.get().handles.bind(py).get_item(&task_id)?;
        match handle {
            None => Next::done(pool.get().get(py, &task_id)?),
            Some(handle) => {
                let stopping = handle.call_method1("stop", (grace.bind(py),))?;
                Ok(Next::then(stopping, |_py, outcome| Next::done(outcome?)))
            }
        }
    })
}

/// The rest of `stop_session`: stop each record in turn.
fn stop_each(
    py: Python<'_>,
    pool: Py<PyInMemoryWorkPool>,
    grace: Py<PyAny>,
    mut pending: std::vec::IntoIter<Py<PyAny>>,
    stopped: Py<PyList>,
) -> PyResult<Next> {
    for record in pending.by_ref() {
        if record.bind(py).getattr("terminal")?.is_truthy()? {
            continue;
        }
        let id = record.bind(py).getattr("id")?;
        let stopping = pool.bind(py).call_method1("stop", (id, grace.bind(py)))?;
        return Ok(Next::then(stopping, move |py, outcome| {
            let result = outcome?;
            if !result.is_none(py) {
                stopped.bind(py).append(result)?;
            }
            stop_each(py, pool, grace, pending, stopped)
        }));
    }
    Next::done(stopped.into_any())
}

fn pool_stop_session(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let pool = i.cast::<PyInMemoryWorkPool>()?.clone().unbind();
    let scope: String = arg(a, "scope")?.extract()?;
    let grace = arg(a, "grace_seconds")?.unbind();
    coroutine(i.py(), "InMemoryWorkPool.stop_session", move |py| {
        let me = pool.get();
        me.stopped_sessions.bind(py).append(PyTuple::new(
            py,
            [
                scope.clone().into_pyobject(py)?.into_any(),
                grace.bind(py).clone(),
            ],
        )?)?;
        let records: Vec<Py<PyAny>> = me
            .records_of(py, None, Some(&scope))?
            .into_iter()
            .map(Bound::unbind)
            .collect();
        stop_each(
            py,
            pool.clone_ref(py),
            grace,
            records.into_iter(),
            PyList::empty(py).unbind(),
        )
    })
}

fn pool_ensure_session_attached(
    i: &Bound<'_, PyAny>,
    a: &Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    let pool = i.cast::<PyInMemoryWorkPool>()?.clone().unbind();
    let session_id: String = arg(a, "session_id")?.extract()?;
    ready(
        i.py(),
        "InMemoryWorkPool.ensure_session_attached",
        move |py| {
            let me = pool.get();
            let answer = if !me.attached_sessions.bind(py).contains(&session_id)? {
                false
            } else {
                let mut all = true;
                for record in me.records_of(py, Some(&session_id), None)? {
                    if !(record.getattr("terminal")?.is_truthy()?
                        || me.handles.bind(py).contains(record.getattr("id")?)?)
                    {
                        all = false;
                        break;
                    }
                }
                all
            };
            Ok(pyo3::types::PyBool::new(py, answer)
                .to_owned()
                .into_any()
                .unbind())
        },
    )
}

fn pool_refresh(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let pool = i.cast::<PyInMemoryWorkPool>()?.clone().unbind();
    let task_id: String = arg(a, "task_id")?.extract()?;
    ready(i.py(), "InMemoryWorkPool.refresh", move |py| {
        pool.get().get(py, &task_id)
    })
}

// Agent dispatch ----------------------------------------------------------------

#[derive(Default)]
struct Agents {
    defs: IndexMap<(String, String), Py<PyAny>>,
    next_result: Option<Py<PyAny>>,
}

crate::gc::trace_fields!(Agents { defs, next_result });

/// `InMemoryAgentDispatch(pool=None)`.
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryAgentDispatch",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryAgentDispatch {
    state: LevelLock<Agents>,
    pool: LevelLock<Py<PyAny>>,
}

crate::gc::gc_class!(PyInMemoryAgentDispatch {
    traverse: [state, pool],
    clear_shared: [state]
});

#[pymethods]
impl PyInMemoryAgentDispatch {
    #[new]
    #[pyo3(signature = (pool = None))]
    fn new(py: Python<'_>, pool: Option<Py<PyAny>>) -> PyResult<Self> {
        let pool = match pool {
            Some(pool) if !pool.is_none(py) => pool,
            _ => Py::new(py, PyInMemoryWorkPool::new(py, &PyTuple::empty(py), None)?)?.into_any(),
        };
        Ok(Self {
            state: LevelLock::new(Level::Cell, Agents::default()),
            pool: LevelLock::new(Level::Cell, pool),
        })
    }

    #[getter]
    fn pool(&self, py: Python<'_>) -> Py<PyAny> {
        self.pool.with(|p| p.clone_ref(py))
    }

    #[setter]
    fn set_pool(&self, pool: Py<PyAny>) {
        self.pool.with(|p| *p = pool);
    }

    fn register(&self, definition: &Bound<'_, PyAny>) -> PyResult<()> {
        let key: (String, String) = (
            definition.getattr("tenant_id")?.extract()?,
            definition.getattr("id")?.extract()?,
        );
        let definition = definition.clone().unbind();
        self.state.with(|s| s.defs.insert(key, definition));
        Ok(())
    }

    fn queue_result(&self, result: Py<PyAny>) {
        self.state.with(|s| s.next_result = Some(result));
    }
}

fn agents_of(i: &Bound<'_, PyAny>) -> PyResult<Py<PyInMemoryAgentDispatch>> {
    Ok(i.cast::<PyInMemoryAgentDispatch>()?.clone().unbind())
}

fn agents_list(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = agents_of(i)?;
    let tenant: String = arg(a, "tenant_id")?.extract()?;
    ready(i.py(), "InMemoryAgentDispatch.list_subagents", move |py| {
        let items: Vec<Py<PyAny>> = me.get().state.with(|s| {
            s.defs
                .iter()
                .filter(|((t, _), _)| *t == tenant)
                .map(|(_, d)| d.clone_ref(py))
                .collect()
        });
        Ok(PyList::new(py, items)?.into_any().unbind())
    })
}

fn agents_get(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = agents_of(i)?;
    let key: (String, String) = (
        arg(a, "tenant_id")?.extract()?,
        arg(a, "subagent_id")?.extract()?,
    );
    ready(i.py(), "InMemoryAgentDispatch.get", move |py| {
        let found = me
            .get()
            .state
            .with(|s| s.defs.get(&key).map(|d| d.clone_ref(py)));
        found.ok_or_else(|| {
            match py
                .import("protocore.contracts.agent_dispatch")
                .and_then(|m| m.getattr("SubagentNotFoundError"))
                .and_then(|c| c.call1((&key.1,)))
            {
                Ok(error) => PyErr::from_value(error),
                Err(error) => error,
            }
        })
    })
}

fn agents_dispatch(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = agents_of(i)?;
    let task = arg(a, "task")?.unbind();
    coroutine(i.py(), "InMemoryAgentDispatch.dispatch", move |py| {
        let task = task.bind(py);
        let scripted = me.get().state.with(|s| s.next_result.take());
        let result = match scripted {
            Some(result) if !result.is_none(py) => result,
            _ => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("subagent_id", task.getattr("subagent_id")?)?;
                kwargs.set_item("parent_run_id", task.getattr("parent_run_id")?)?;
                kwargs.set_item("output", "")?;
                kwargs.set_item("success", true)?;
                py.import("protocore.contracts.types")?
                    .getattr("SubagentResult")?
                    .call((), Some(&kwargs))?
                    .unbind()
            }
        };
        let pool = me.get().pool.with(|p| p.clone_ref(py));
        // `_start(task_id)`: a coroutine that makes the handle of a run that
        // returns the settled result.
        let start_pool = pool.clone_ref(py);
        let start = PyCFunction::new_closure(
            py,
            Some(c"_start"),
            None,
            move |args: &Bound<'_, PyTuple>,
                  _kwargs: Option<&Bound<'_, PyDict>>|
                  -> PyResult<Py<PyAny>> {
                let py = args.py();
                let task_id = args.get_item(0)?.unbind();
                let pool = start_pool.clone_ref(py);
                let settled = result.clone_ref(py);
                ready(py, "InMemoryAgentDispatch.dispatch._start", move |py| {
                    let run = ready(py, "InMemoryAgentDispatch.dispatch._run", move |_py| {
                        Ok(settled)
                    })?;
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("task_id", task_id)?;
                    kwargs.set_item("pool", pool)?;
                    kwargs.set_item("run", run)?;
                    Ok(py
                        .get_type::<PyInMemoryWorkHandle>()
                        .call((), Some(&kwargs))?
                        .unbind())
                })
            },
        )?;
        let background = py.import(BACKGROUND)?;
        let agent = {
            let kwargs = PyDict::new(py);
            kwargs.set_item("name", task.getattr("subagent_id")?)?;
            background.getattr("AgentRef")?.call((), Some(&kwargs))?
        };
        let spec = {
            let kwargs = PyDict::new(py);
            kwargs.set_item("session_id", task.getattr("parent_run_id")?)?;
            kwargs.set_item("kind", "agent")?;
            kwargs.set_item("label", task.getattr("subagent_id")?)?;
            kwargs.set_item("notify_on_finish", task.getattr("notify_on_finish")?)?;
            kwargs.set_item("expected_seconds", task.getattr("expected_seconds")?)?;
            kwargs.set_item("timeout_seconds", task.getattr("timeout_seconds")?)?;
            kwargs.set_item("agent", agent)?;
            background.getattr("WorkSpec")?.call((), Some(&kwargs))?
        };
        let launching = pool.bind(py).call_method1("launch", (spec, start))?;
        Ok(Next::then(launching, move |py, record| {
            let id = record?.bind(py).getattr("id")?.unbind();
            let handle = pool.bind(py).call_method1("handle", (id.bind(py),))?;
            if handle.is_none() {
                return Err(pyo3::exceptions::PyRuntimeError::new_err(format!(
                    "pool lost the handle for {}",
                    id.bind(py).str()?
                )));
            }
            Next::done(handle.unbind())
        }))
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let co = Kind::Coroutine;
    let handle = py.get_type::<PyInMemoryWorkHandle>();
    AsyncMethod::install(&handle, "wait", "self", co, handle_wait)?;
    AsyncMethod::install(&handle, "stop", "self, grace_seconds=0.0", co, handle_stop)?;
    let pool = py.get_type::<PyInMemoryWorkPool>();
    AsyncMethod::install(&pool, "launch", "self, spec, start", co, pool_launch)?;
    AsyncMethod::install(
        &pool,
        "stop",
        "self, task_id, grace_seconds=0.0",
        co,
        pool_stop,
    )?;
    AsyncMethod::install(
        &pool,
        "stop_session",
        "self, scope, grace_seconds=0.0",
        co,
        pool_stop_session,
    )?;
    AsyncMethod::install(
        &pool,
        "ensure_session_attached",
        "self, session_id",
        co,
        pool_ensure_session_attached,
    )?;
    AsyncMethod::install(&pool, "refresh", "self, task_id", co, pool_refresh)?;
    let agents = py.get_type::<PyInMemoryAgentDispatch>();
    AsyncMethod::install(
        &agents,
        "list_subagents",
        "self, tenant_id",
        co,
        agents_list,
    )?;
    AsyncMethod::install(
        &agents,
        "get",
        "self, tenant_id, subagent_id",
        co,
        agents_get,
    )?;
    AsyncMethod::install(&agents, "dispatch", "self, task", co, agents_dispatch)?;
    let publish = |name: &str, value: Bound<'_, PyAny>| {
        crate::surface::namespace::publish(m, MODULE, name, value)
    };
    publish("InMemoryWorkHandle", handle.into_any())?;
    publish("InMemoryWorkPool", pool.into_any())?;
    publish("InMemoryAgentDispatch", agents.into_any())?;
    Ok(())
}
