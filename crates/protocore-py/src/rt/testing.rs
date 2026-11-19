// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_TestTurn`: a scripted native turn without an engine, for the bridge's
//! own tests.
//!
//! A script is a list of steps the turn runs on a worker, in order, and a
//! list of steps it runs afterwards whatever happened (its `finally` part).
//! Each step uses the bridge the way the engine's turn will: lockstep
//! events, inline calls into the host awaited with `cancellable_task`, sync
//! calls through the trampoline, host tasks, native sleeps on the drive's
//! cancellation signal, log records, a native state behind a `LevelLock`
//! read and written around host calls (snapshot, release, call, apply).
//!
//! Steps (tuples):
//!
//! | step | what the turn does |
//! |---|---|
//! | `("emit", value)` | emit `value` |
//! | `("emit_range", n)` | emit `0 .. n` |
//! | `("sleep", secs)` | native sleep, cancellable |
//! | `("sleep_shielded", secs)` | native sleep, not cancellable |
//! | `("host", i, args, emit)` | inline `hosts[i](*args)`, awaited and cancelled-and-awaited |
//! | `("host_sync", i, args, emit)` | `hosts[i](*args)` as a sync port method (worker blocks) |
//! | `("task", i, args, emit)` | `hosts[i](*args)` as a separate host task |
//! | `("timeout", secs, i, args)` | inline call under `timeout_task`; emits `"timeout"` on expiry |
//! | `("loop_timeout", secs, i, args)` | the same on the host loop's timer |
//! | `("gather", [(i, args), ...], secs)` | each call inline in a branch of `gather`, under the loop's timer when `secs` is not `None`; emits the list of values (`"timeout"` for an expired one) |
//! | `("raise", msg)` | fail with `RuntimeError(msg)` |
//! | `("panic", msg)` | panic |
//! | `("log", logger, level, msg)` | a `tracing` record for `logger` |
//! | `("log_locked", logger, level, msg)` | the same, written under the state's lock |
//! | `("state_push", n)` | push `n` onto the native state |
//! | `("policy", i)` | snapshot the state's length, call `hosts[i](state, length)` inline, push its result |
//! | `("loop_sleep", secs)` | sleep on the host loop's timer, cancellable |
//! | `("monotonic",)` | emit `time.monotonic()` read through the trampoline |
//! | `("loop_now",)` | emit the host loop's timer's `now()`, in seconds |
//! | `("loop_job", i)` | call `hosts[i]()` as a job of the loop's queue (`on_loop`) |
//! | `("log_exc", logger, msg, exc)` | a WARNING record for `logger` with the exception `exc` as its `exc_info` |
//! | `("return", value)` | end the body with `value` (the value of an awaited coroutine) |
//! | `("fail_fast", [steps, ...])` | each list of steps a branch of a fail-fast `gather`; the first branch to fail fails the turn the same way, the others are left running on the drive |
//! | `("shield", steps)` | the steps under `shield`: a cancellation leaves them running on the drive |
//! | `("detach", steps)` | hand the steps to the drive to run beside the turn; nothing waits for them |
//! | `("around", i, j, args)` | inline `hosts[i](next_)`, where `next_()` is a native awaitable the turn answers by calling `hosts[j](*args)` inline itself and handing back its value; emits what `hosts[i]` returned |
//!
//! Work left running records how it ended in `outcomes` as `"left:..."`.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use protocore::exec::cancel::{Cancelled, Native, Settled, cancellable, cancellable_task, shield};
use protocore::exec::clock::{Clock, Timer, TokioTimer};
use protocore::exec::join::{GatherError, gather, gather_fail_fast};
use protocore::exec::lock::{Level, LevelLock};
use protocore::exec::timeout::{Timed, timeout_task};
use protocore::ports::{DriveScope, PortError};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyList, PyTuple};

use super::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use super::host_awaitable::host_awaitable;
use super::host_error::port_error_from_py;
use super::py_clock::{PyClock, PyLoopTimer};
use super::turn_next::TurnNext;
use super::turn_stream::TurnStream;

/// A Python object shared by the script and the steps that hand it out.
#[derive(Clone)]
struct Shared(Arc<Py<PyAny>>);

impl IntoPy for Shared {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.0.clone_ref(py))
    }
}

struct Int(i64);

impl IntoPy for Int {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.0.into_pyobject(py)?.into_any().unbind())
    }
}

struct Float(f64);

impl IntoPy for Float {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.0.into_pyobject(py)?.into_any().unbind())
    }
}

/// Values of a gather: `"timeout"` for a call whose time ran out.
struct Values(Vec<Option<Shared>>);

impl IntoPy for Values {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .0
            .into_iter()
            .map(|v| match v {
                Some(v) => v.0.clone_ref(py),
                None => pyo3::types::PyString::new(py, "timeout")
                    .into_any()
                    .unbind(),
            })
            .collect();
        Ok(PyList::new(py, items)?.into_any().unbind())
    }
}

struct Text(&'static str);

impl IntoPy for Text {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(pyo3::types::PyString::new(py, self.0).into_any().unbind())
    }
}

/// A native state the turn and the host both read and write: an engine's
/// state in miniature.
#[pyclass(frozen, module = "protocore.native", name = "_TestState")]
pub(crate) struct TestState {
    cell: Arc<LevelLock<Vec<i64>>>,
}

#[pymethods]
impl TestState {
    #[new]
    fn new() -> Self {
        Self {
            cell: Arc::new(LevelLock::new(Level::Engine, Vec::new())),
        }
    }

    /// A copy of the values. The loop's thread takes the lock without
    /// waiting when it can and otherwise waits with the GIL released, as the
    /// engine's properties do.
    fn values(&self, py: Python<'_>) -> Vec<i64> {
        if let Some(v) = self.cell.try_with(|v| v.clone()) {
            return v;
        }
        let cell = self.cell.clone();
        py.detach(move || cell.with(|v| v.clone()))
    }

    fn push(&self, py: Python<'_>, value: i64) {
        if self.cell.try_with(|v| v.push(value)).is_some() {
            return;
        }
        let cell = self.cell.clone();
        py.detach(move || cell.with(|v| v.push(value)));
    }

    fn __len__(&self, py: Python<'_>) -> usize {
        self.values(py).len()
    }
}

/// Entry points that panic, one of each kind PyO3 makes (a method, a
/// getter, a slot, a function): what a panic of native code is in Python.
#[pymethods]
impl TestState {
    fn panic(&self, message: String) {
        panic!("{message}");
    }

    #[getter]
    fn panicking(&self) -> i64 {
        panic!("a getter panicked");
    }

    fn __getitem__(&self, index: i64) -> i64 {
        panic!("a slot panicked at {index}");
    }
}

#[pyfunction]
pub(crate) fn _panic(message: String) {
    panic!("{message}");
}

/// A value whose traversal panics (`crate::gc::guarded` is what keeps the
/// interpreter alive through it).
struct PanicsOnTrace;

impl crate::gc::Trace for PanicsOnTrace {
    fn trace(&self, _visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        panic!("a traversal that panics, for the guard's test");
    }
}

/// Holds one object and panics while the collector traverses it, before it
/// visits that object: `_TraversePanics(obj)`.
#[pyclass(module = "protocore.native", name = "_TraversePanics")]
pub(crate) struct TraversePanics {
    held: Option<Py<PyAny>>,
    bomb: PanicsOnTrace,
}

#[pymethods]
impl TraversePanics {
    #[new]
    fn new(held: Py<PyAny>) -> Self {
        Self {
            held: Some(held),
            bomb: PanicsOnTrace,
        }
    }
}

crate::gc::gc_class!(TraversePanics {
    traverse: [bomb, held],
    clear: [held]
});

/// What a [`GcRaceProbe`]'s thread does to the probe's state while the
/// host collects.
struct GcRaceShared {
    /// Taken and held a moment, again and again (the `lock` mode).
    lock: LevelLock<Vec<Py<PyAny>>>,
    stop: std::sync::atomic::AtomicBool,
}

/// One host object held behind native state a thread of its own changes
/// without the GIL, the way a worker of the runtime changes a store's lock or
/// the count of a port's `Arc` while a turn runs: `_GcRaceProbe(obj, mode)`,
/// `mode` `"lock"` (the thread takes the lock the object is under and holds
/// it a moment, again and again) or `"arc"` (it clones the `Arc` the object
/// is in and drops the clone, again and again). The object is reachable
/// through the probe all along; a collection that clears it has seen the
/// probe hold it in one pass and not in the other.
#[pyclass(module = "protocore.native", name = "_GcRaceProbe")]
pub(crate) struct GcRaceProbe {
    shared: Arc<GcRaceShared>,
    arc: Option<Arc<Vec<Py<PyAny>>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[pymethods]
impl GcRaceProbe {
    #[new]
    fn new(held: Py<PyAny>, mode: &str) -> PyResult<Self> {
        use std::sync::atomic::Ordering;
        let (lock, arc) = match mode {
            "lock" => (vec![held], None),
            "arc" => (Vec::new(), Some(Arc::new(vec![held]))),
            other => return Err(PyValueError::new_err(format!("no probe mode {other:?}"))),
        };
        let shared = Arc::new(GcRaceShared {
            lock: LevelLock::new(Level::Cell, lock),
            stop: std::sync::atomic::AtomicBool::new(false),
        });
        let weak = arc.as_ref().map(Arc::downgrade);
        let theirs = shared.clone();
        let worker = std::thread::spawn(move || {
            let pause = Duration::from_micros(40);
            while !theirs.stop.load(Ordering::Relaxed) {
                match &weak {
                    None => theirs.lock.with(|_| std::thread::sleep(pause)),
                    Some(weak) => {
                        let clone = weak.upgrade();
                        std::thread::sleep(pause);
                        drop(clone);
                    }
                }
                std::thread::sleep(pause);
            }
        });
        Ok(Self {
            shared,
            arc,
            worker: Some(worker),
        })
    }

    /// The object, as the probe holds it.
    fn get(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        match &self.arc {
            Some(arc) => arc.first().map(|o| o.clone_ref(py)),
            None => self
                .shared
                .lock
                .with(|held| held.first().map(|o| o.clone_ref(py))),
        }
    }

    /// Stop the probe's thread.
    fn stop(&mut self, py: Python<'_>) {
        self.shared
            .stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            py.detach(|| drop(worker.join()));
        }
    }

    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        use crate::gc::Trace;
        crate::gc::guarded(|| {
            self.shared.lock.trace(&visit)?;
            self.arc.trace(&visit)
        })
    }
}

impl Drop for GcRaceProbe {
    fn drop(&mut self) {
        self.shared
            .stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// How many traversals panicked and were cut short since the module loaded.
#[pyfunction]
pub(crate) fn _traverse_panics() -> u64 {
    crate::gc::traverse_panics()
}

/// The state a [`GcLockHoldProbe`] shares with its thread.
struct GcLockHoldShared {
    lock: LevelLock<Vec<Py<PyAny>>>,
    /// `arm()` was called: the next collection's first read lets the
    /// thread take the lock.
    armed: std::sync::atomic::AtomicBool,
    /// The probe read the lock in a collection: the thread may take it.
    read: std::sync::atomic::AtomicBool,
    /// The thread holds the lock.
    holding: std::sync::atomic::AtomicBool,
}

/// One host object behind a native lock that a thread of its own takes
/// right after the first traversal of a collection read it, and holds for
/// `hold_ms` - longer than any wait of a traversal: the shape of a lock
/// that is free in a collection's first pass and stays taken through the
/// next ones. `_GcLockHoldProbe(obj, hold_ms)`, then `arm()` right before
/// the collection. The object is reachable through the probe all along.
#[pyclass(module = "protocore.native", name = "_GcLockHoldProbe")]
pub(crate) struct GcLockHoldProbe {
    shared: Arc<GcLockHoldShared>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[pymethods]
impl GcLockHoldProbe {
    #[new]
    fn new(held: Py<PyAny>, hold_ms: u64) -> Self {
        use std::sync::atomic::Ordering;
        let shared = Arc::new(GcLockHoldShared {
            lock: LevelLock::new(Level::Cell, vec![held]),
            armed: std::sync::atomic::AtomicBool::new(false),
            read: std::sync::atomic::AtomicBool::new(false),
            holding: std::sync::atomic::AtomicBool::new(false),
        });
        let theirs = shared.clone();
        let worker = std::thread::spawn(move || {
            while !theirs.read.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_micros(50));
            }
            theirs.lock.with(|_| {
                theirs.holding.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(hold_ms));
            });
            theirs.holding.store(false, Ordering::Release);
        });
        Self {
            shared,
            worker: Some(worker),
        }
    }

    /// Let the thread take the lock after the next collection's first read.
    fn arm(&self) {
        self.shared
            .armed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// The object, as the probe holds it (once the thread let go).
    fn get(&mut self, py: Python<'_>) -> Option<Py<PyAny>> {
        if let Some(worker) = self.worker.take() {
            self.shared
                .read
                .store(true, std::sync::atomic::Ordering::Release);
            py.detach(|| drop(worker.join()));
        }
        self.shared
            .lock
            .with(|held| held.first().map(|o| o.clone_ref(py)))
    }

    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        use std::sync::atomic::Ordering;
        crate::gc::guarded(|| {
            let shared = &self.shared;
            // A later traversal of the collection: the thread has the lock.
            if shared.read.load(Ordering::Acquire) {
                let start = std::time::Instant::now();
                while !shared.holding.load(Ordering::Acquire)
                    && self.worker.as_ref().is_some_and(|w| !w.is_finished())
                    && start.elapsed() < Duration::from_secs(5)
                {
                    std::thread::yield_now();
                }
            }
            let key = std::ptr::from_ref(&shared.lock) as usize;
            let out = crate::gc::traverse_locked(key, &visit, |visit| {
                shared
                    .lock
                    .try_with(|held| crate::gc::Trace::trace(held, visit))
            });
            if crate::gc::in_collection() && shared.armed.load(Ordering::Acquire) {
                shared.read.store(true, Ordering::Release);
            }
            out
        })
    }
}

/// What a finalizer that runs inside a collection does to an object the
/// collection already traversed: `_gc_arc_reuse_answer()`, called from a
/// `__del__` the collector runs. An `Arc` its holder alone holds is asked
/// about (followed), dropped, and new ones are made until one takes the
/// freed allocation's address or `ATTEMPTS` were made; the last one made is
/// then shared (a clone, as a worker clones a port) and asked about. The
/// answer is whether the collection follows it - `False` is the right one,
/// it is shared. `None` outside a collection.
#[pyfunction]
pub(crate) fn _gc_arc_reuse_answer() -> Option<(bool, bool)> {
    const ATTEMPTS: usize = 4096;
    if !crate::gc::in_collection() {
        return None;
    }
    let first = Arc::new([0u64; 4]);
    let address = Arc::as_ptr(&first) as usize;
    let _ = crate::gc::follows(&first);
    drop(first);
    let mut kept = Vec::new();
    let mut reused = false;
    for _ in 0..ATTEMPTS {
        let made = Arc::new([0u64; 4]);
        reused = Arc::as_ptr(&made) as usize == address;
        kept.push(made);
        if reused {
            break;
        }
    }
    let last = kept.last()?;
    let shared = last.clone();
    let answer = crate::gc::follows(last);
    drop(shared);
    Some((reused, answer))
}

enum Step {
    Emit(Shared),
    EmitRange(i64),
    Sleep(Duration),
    SleepShielded(Duration),
    Host {
        host: Shared,
        args: Shared,
        emit: bool,
    },
    HostSync {
        host: Shared,
        args: Shared,
        emit: bool,
    },
    Task {
        host: Shared,
        args: Shared,
        emit: bool,
    },
    Timeout {
        limit: Duration,
        host: Shared,
        args: Shared,
        loop_timer: bool,
    },
    Gather {
        calls: Vec<(Shared, Shared)>,
        limit: Option<Duration>,
    },
    Raise(String),
    Panic(String),
    Log {
        logger: String,
        level: u8,
        msg: String,
        locked: bool,
    },
    StatePush(i64),
    Policy {
        host: Shared,
    },
    LoopSleep(Duration),
    LoopNow,
    LoopJob {
        host: Shared,
    },
    LogExc {
        logger: String,
        msg: String,
        error: PortError,
    },
    Monotonic,
    Return(Shared),
    FailFast(Vec<Arc<Vec<Step>>>),
    Around {
        handler: Shared,
        inner: Shared,
        args: Shared,
    },
    Shield(Arc<Vec<Step>>),
    Detach(Arc<Vec<Step>>),
}

fn secs(v: &Bound<'_, PyAny>) -> PyResult<Duration> {
    let s: f64 = v.extract()?;
    Duration::try_from_secs_f64(s).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn parse(py: Python<'_>, steps: &Bound<'_, PyAny>, hosts: &[Shared]) -> PyResult<Vec<Step>> {
    let host = |i: &Bound<'_, PyAny>| -> PyResult<Shared> {
        let i: usize = i.extract()?;
        hosts
            .get(i)
            .cloned()
            .ok_or_else(|| PyValueError::new_err(format!("no host {i}")))
    };
    let shared = |v: Bound<'_, PyAny>| Shared(Arc::new(v.unbind()));
    let mut out = Vec::new();
    for item in steps.try_iter()? {
        let item = item?;
        let t = item.cast::<PyTuple>()?;
        let kind: String = t.get_item(0)?.extract()?;
        let arg = |n: usize| t.get_item(n);
        let args_at = |n: usize| -> PyResult<Shared> {
            match t.get_item(n) {
                Ok(a) => Ok(shared(
                    PyTuple::new(py, a.try_iter()?.collect::<PyResult<Vec<_>>>()?)?.into_any(),
                )),
                Err(_) => Ok(shared(PyTuple::empty(py).into_any())),
            }
        };
        let emit_at = |n: usize| -> PyResult<bool> {
            match t.get_item(n) {
                Ok(v) => v.is_truthy(),
                Err(_) => Ok(false),
            }
        };
        out.push(match kind.as_str() {
            "emit" => Step::Emit(shared(arg(1)?)),
            "emit_range" => Step::EmitRange(arg(1)?.extract()?),
            "sleep" => Step::Sleep(secs(&arg(1)?)?),
            "sleep_shielded" => Step::SleepShielded(secs(&arg(1)?)?),
            "host" => Step::Host {
                host: host(&arg(1)?)?,
                args: args_at(2)?,
                emit: emit_at(3)?,
            },
            "host_sync" => Step::HostSync {
                host: host(&arg(1)?)?,
                args: args_at(2)?,
                emit: emit_at(3)?,
            },
            "task" => Step::Task {
                host: host(&arg(1)?)?,
                args: args_at(2)?,
                emit: emit_at(3)?,
            },
            "timeout" | "loop_timeout" => Step::Timeout {
                limit: secs(&arg(1)?)?,
                host: host(&arg(2)?)?,
                args: args_at(3)?,
                loop_timer: kind == "loop_timeout",
            },
            "gather" => {
                let mut calls = Vec::new();
                for call in arg(1)?.try_iter()? {
                    let call = call?;
                    let call = call.cast::<PyTuple>()?;
                    let args = PyTuple::new(
                        py,
                        call.get_item(1)?
                            .try_iter()?
                            .collect::<PyResult<Vec<_>>>()?,
                    )?;
                    calls.push((host(&call.get_item(0)?)?, shared(args.into_any())));
                }
                let limit = match t.get_item(2) {
                    Ok(v) if !v.is_none() => Some(secs(&v)?),
                    _ => None,
                };
                Step::Gather { calls, limit }
            }
            "raise" => Step::Raise(arg(1)?.extract()?),
            "panic" => Step::Panic(arg(1)?.extract()?),
            "log" | "log_locked" => Step::Log {
                logger: arg(1)?.extract()?,
                level: arg(2)?.extract()?,
                msg: arg(3)?.extract()?,
                locked: kind == "log_locked",
            },
            "state_push" => Step::StatePush(arg(1)?.extract()?),
            "policy" => Step::Policy {
                host: host(&arg(1)?)?,
            },
            "loop_sleep" => Step::LoopSleep(secs(&arg(1)?)?),
            "monotonic" => Step::Monotonic,
            "loop_now" => Step::LoopNow,
            "loop_job" => Step::LoopJob {
                host: host(&arg(1)?)?,
            },
            "log_exc" => Step::LogExc {
                logger: arg(1)?.extract()?,
                msg: arg(2)?.extract()?,
                error: super::host_error::port_error_from_py(
                    py,
                    PyErr::from_value(arg(3)?.clone()),
                ),
            },
            "return" => Step::Return(shared(arg(1)?)),
            "fail_fast" => Step::FailFast(
                arg(1)?
                    .try_iter()?
                    .map(|branch| Ok(Arc::new(parse(py, &branch?, hosts)?)))
                    .collect::<PyResult<Vec<_>>>()?,
            ),
            "around" => Step::Around {
                handler: host(&arg(1)?)?,
                inner: host(&arg(2)?)?,
                args: args_at(3)?,
            },
            "shield" => Step::Shield(Arc::new(parse(py, &arg(1)?, hosts)?)),
            "detach" => Step::Detach(Arc::new(parse(py, &arg(1)?, hosts)?)),
            other => return Err(PyValueError::new_err(format!("unknown step {other:?}"))),
        });
    }
    Ok(out)
}

struct Script {
    body: Vec<Step>,
    finally: Vec<Step>,
    shared: ScriptShared,
}

/// What the steps of a script share, the ones left running included.
#[derive(Clone)]
struct ScriptShared {
    outcomes: Arc<LevelLock<Vec<String>>>,
    state: Arc<LevelLock<Vec<i64>>>,
    state_obj: Shared,
}

fn said(outcome: &Result<(), TurnFailure>) -> String {
    match outcome {
        Ok(()) => "ok".to_string(),
        Err(TurnFailure::Cancelled) => "cancelled".to_string(),
        Err(TurnFailure::Closed) => "closed".to_string(),
        Err(TurnFailure::Port(err)) => format!("port:{}", err.raised().class()),
        Err(TurnFailure::Raise(_)) => "raise".to_string(),
        Err(TurnFailure::Panic(_)) => "panic".to_string(),
    }
}

type AskedReply = futures::channel::oneshot::Sender<Result<Shared, PortError>>;

/// The body of a `next_()`: ask the turn that made it for the wrapped
/// call's value, and wait for it.
struct AskTheTurn(futures::channel::mpsc::UnboundedSender<AskedReply>);

impl TurnBody for AskTheTurn {
    fn events(&self) -> EventToPy {
        |_py, _ev| Err(PyRuntimeError::new_err("next_ emits no events"))
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn asks_its_maker(&self) -> bool {
        true
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(async move {
            let (reply, answer) = futures::channel::oneshot::channel();
            self.0
                .unbounded_send(reply)
                .map_err(|_| TurnFailure::Closed)?;
            match cancellable(drive.cancel(), answer).await {
                Ok(Ok(Ok(value))) => Ok(Some(Box::new(value) as Box<dyn IntoPy>)),
                Ok(Ok(Err(err))) => Err(TurnFailure::Port(err)),
                Ok(Err(_)) => Err(TurnFailure::Closed),
                Err(Cancelled) => Err(TurnFailure::Cancelled),
            }
        })
    }
}

/// A list of steps as work of its own: a branch of a gather, the inside of
/// a shield, work handed to the drive.
fn run_steps(
    drive: Drive,
    script: ScriptShared,
    steps: Arc<Vec<Step>>,
) -> BoxFuture<'static, Result<(), TurnFailure>> {
    Box::pin(async move {
        for step in steps.iter() {
            run_step(&drive, &script, step).await?;
        }
        Ok(())
    })
}

/// [`run_steps`], saying in `outcomes` how it ended when it ends as work
/// the turn left running (`left`).
fn run_steps_noted(
    drive: Drive,
    script: ScriptShared,
    steps: Arc<Vec<Step>>,
    left: Arc<std::sync::atomic::AtomicBool>,
) -> BoxFuture<'static, Result<(), TurnFailure>> {
    let outcomes = script.outcomes.clone();
    let work = run_steps(drive, script, steps);
    Box::pin(async move {
        let outcome = work.await;
        if left.load(std::sync::atomic::Ordering::Acquire) {
            outcomes.with(|o| o.push(format!("left:{}", said(&outcome))));
        }
        outcome
    })
}

fn call_make(
    host: Shared,
    args: Shared,
) -> impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static {
    move |py| {
        let args = args.0.bind(py).cast::<PyTuple>()?.clone();
        Ok(host.0.bind(py).call1(args)?.unbind())
    }
}

fn keep(_py: Python<'_>, v: Bound<'_, PyAny>) -> Result<Shared, PortError> {
    Ok(Shared(Arc::new(v.unbind())))
}

fn emit_failure(drive: &Drive) -> TurnFailure {
    if drive
        .refuse_events
        .load(std::sync::atomic::Ordering::Acquire)
    {
        TurnFailure::Cancelled
    } else {
        TurnFailure::Closed
    }
}

async fn emit(drive: &Drive, value: Box<dyn IntoPy>) -> Result<(), TurnFailure> {
    drive
        .emit_value(value)
        .await
        .map_err(|_| emit_failure(drive))
}

fn cancelled(_: Cancelled) -> TurnFailure {
    TurnFailure::Cancelled
}

fn log(logger: &str, level: u8, msg: &str) {
    match level {
        l if l >= 40 => {
            tracing::error!(target: "protocore.native", py_logger = logger, py_level = l, "{msg}")
        }
        l if l >= 30 => {
            tracing::warn!(target: "protocore.native", py_logger = logger, py_level = l, "{msg}")
        }
        l if l >= 20 => {
            tracing::info!(target: "protocore.native", py_logger = logger, py_level = l, "{msg}")
        }
        l if l >= 10 => {
            tracing::debug!(target: "protocore.native", py_logger = logger, py_level = l, "{msg}")
        }
        l => tracing::trace!(target: "protocore.native", py_logger = logger, py_level = l, "{msg}"),
    }
}

/// One step; `Ok(Some(v))` ends the body with `v`.
async fn run_step(
    drive: &Drive,
    script: &ScriptShared,
    step: &Step,
) -> Result<Option<Shared>, TurnFailure> {
    let sig = drive.cancel();
    match step {
        Step::Emit(v) => emit(drive, Box::new(v.clone())).await?,
        Step::EmitRange(n) => {
            for i in 0..*n {
                emit(drive, Box::new(Int(i))).await?;
            }
        }
        Step::Sleep(d) => cancellable(sig, tokio::time::sleep(*d))
            .await
            .map_err(cancelled)?,
        Step::SleepShielded(d) => tokio::time::sleep(*d).await,
        Step::Host {
            host,
            args,
            emit: e,
        } => {
            let call = drive.inline(call_make(host.clone(), args.clone()), keep);
            let value = cancellable_task(sig, call).await.map_err(cancelled)??;
            if *e {
                emit(drive, Box::new(value)).await?;
            }
        }
        Step::HostSync {
            host,
            args,
            emit: e,
        } => {
            let value = drive.inline_blocking(call_make(host.clone(), args.clone()), keep)?;
            if *e {
                emit(drive, Box::new(value)).await?;
            }
        }
        Step::Task {
            host,
            args,
            emit: e,
        } => {
            let task = drive.spawn_host(call_make(host.clone(), args.clone()), keep);
            let value = cancellable_task(sig, task).await.map_err(cancelled)??;
            if *e {
                emit(drive, Box::new(value)).await?;
            }
        }
        Step::Timeout {
            limit,
            host,
            args,
            loop_timer,
        } => {
            let call = drive.inline(call_make(host.clone(), args.clone()), keep);
            let timer: Box<dyn Timer> = if *loop_timer {
                Box::new(PyLoopTimer::new(drive.clone()))
            } else {
                Box::new(TokioTimer::new())
            };
            match timeout_task(timer.as_ref(), *limit, call).await {
                Timed::Done(value) => emit(drive, Box::new(value?)).await?,
                Timed::Elapsed => emit(drive, Box::new(Text("timeout"))).await?,
            }
        }
        Step::Gather { calls, limit } => {
            let branches: Vec<_> = calls
                .iter()
                .map(|(host, args)| {
                    let drive = drive.clone();
                    let make = call_make(host.clone(), args.clone());
                    let limit = *limit;
                    Native::new(Box::pin(async move {
                        let call = drive.inline(make, keep);
                        match limit {
                            None => call.await.map(Some),
                            Some(limit) => {
                                let timer = PyLoopTimer::new(drive.clone());
                                match timeout_task(&timer, limit, call).await {
                                    Timed::Done(value) => value.map(Some),
                                    Timed::Elapsed => Ok(None),
                                }
                            }
                        }
                    })
                        as BoxFuture<'static, Result<Option<Shared>, PortError>>)
                })
                .collect();
            let outcomes = gather(sig, branches).await.map_err(cancelled)?;
            let mut values = Vec::new();
            for outcome in outcomes {
                match outcome {
                    Settled::Done(value) => values.push(value?),
                    Settled::Cancelled => return Err(TurnFailure::Cancelled),
                }
            }
            emit(drive, Box::new(Values(values))).await?;
        }
        Step::Raise(msg) => {
            let msg = msg.clone();
            return Err(TurnFailure::Raise(Box::new(move |_py| {
                PyRuntimeError::new_err(msg)
            })));
        }
        Step::Panic(msg) => panic!("{msg}"),
        Step::Log {
            logger,
            level,
            msg,
            locked,
        } => {
            if *locked {
                script.state.with(|_| log(logger, *level, msg));
            } else {
                log(logger, *level, msg);
            }
        }
        Step::LogExc { logger, msg, error } => {
            tracing::warn!(
                target: "protocore.native",
                py_logger = logger.as_str(),
                exc_info = error as &(dyn std::error::Error + 'static),
                "{msg}"
            );
        }
        Step::LoopJob { host } => {
            let host = host.clone();
            drive.on_loop(move |py| {
                if let Err(err) = host.0.bind(py).call0() {
                    err.write_unraisable(py, None);
                }
            });
        }
        Step::StatePush(n) => script.state.with(|v| v.push(*n)),
        Step::Policy { host } => {
            // Snapshot under the lock, release, call the host, apply.
            let len = script.state.with(|v| v.len());
            let host = host.clone();
            let state = script.state_obj.clone();
            let call = drive.inline(
                move |py| {
                    Ok(host
                        .0
                        .bind(py)
                        .call1((state.0.clone_ref(py), len))?
                        .unbind())
                },
                |py, v| v.extract::<i64>().map_err(|e| port_error_from_py(py, e)),
            );
            let value = cancellable_task(sig, call).await.map_err(cancelled)??;
            script.state.with(|v| v.push(value));
        }
        Step::LoopSleep(d) => {
            let timer = PyLoopTimer::new(drive.clone());
            let deadline = timer.now().saturating_add(*d);
            cancellable(sig, timer.sleep_until(deadline))
                .await
                .map_err(cancelled)?;
        }
        Step::LoopNow => {
            let now = PyLoopTimer::new(drive.clone()).now().as_secs_f64();
            emit(drive, Box::new(Float(now))).await?;
        }
        Step::Monotonic => {
            let now = PyClock::new(drive.clone()).monotonic();
            emit(drive, Box::new(Float(now))).await?;
        }
        Step::Return(v) => return Ok(Some(v.clone())),
        Step::FailFast(branches) => {
            let left = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let branches: Vec<_> = branches
                .iter()
                .map(|steps| {
                    Native::new(run_steps_noted(
                        drive.clone(),
                        script.clone(),
                        steps.clone(),
                        left.clone(),
                    ))
                })
                .collect();
            let keeper = protocore::ports::DriveKeeper::of(drive.clone());
            match gather_fail_fast(sig, &keeper, branches).await {
                Ok(_) => {}
                Err(GatherError::Cancelled) => return Err(TurnFailure::Cancelled),
                Err(GatherError::Failed { output, .. }) => {
                    left.store(true, std::sync::atomic::Ordering::Release);
                    return match output {
                        Settled::Done(Err(failure)) => Err(failure),
                        _ => Err(TurnFailure::Cancelled),
                    };
                }
            }
        }
        Step::Around {
            handler,
            inner,
            args,
        } => {
            use futures::{FutureExt, StreamExt};
            // What an around-chain of the engine does: the handler is a call
            // of the host the turn awaits, and its `next_` asks the turn -
            // this very future - to make the wrapped call.
            let (asks, mut asked) = futures::channel::mpsc::unbounded::<AskedReply>();
            let handler = handler.clone();
            let call = drive.inline(
                move |py| {
                    let next_ = PyCFunction::new_closure(
                        py,
                        Some(c"next_"),
                        None,
                        move |called: &Bound<'_, PyTuple>,
                              _kwargs: Option<&Bound<'_, PyDict>>|
                              -> PyResult<Py<super::turn_next::TurnNext>> {
                            super::host_awaitable::host_awaitable(
                                called.py(),
                                Box::new(AskTheTurn(asks.clone())),
                            )
                        },
                    )?;
                    Ok(handler.0.bind(py).call1((next_,))?.unbind())
                },
                keep,
            );
            let around = cancellable_task(sig, call).fuse();
            let mut around = std::pin::pin!(around);
            let handled = loop {
                futures::select! {
                    handled = around => break handled.map_err(cancelled)??,
                    reply = asked.next() => {
                        let Some(reply) = reply else { continue };
                        let wrapped = drive.inline(call_make(inner.clone(), args.clone()), keep);
                        let answer = cancellable_task(sig, wrapped).await.map_err(cancelled)?;
                        let _ = reply.send(answer);
                    }
                }
            };
            emit(drive, Box::new(handled)).await?;
        }
        Step::Shield(steps) => {
            let left = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let work = run_steps_noted(drive.clone(), script.clone(), steps.clone(), left.clone());
            let keeper = protocore::ports::DriveKeeper::of(drive.clone());
            match shield(sig, &keeper, work).await {
                Ok(outcome) => outcome?,
                Err(Cancelled) => {
                    left.store(true, std::sync::atomic::Ordering::Release);
                    return Err(TurnFailure::Cancelled);
                }
            }
        }
        Step::Detach(steps) => {
            let left = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let work = run_steps_noted(drive.clone(), script.clone(), steps.clone(), left);
            drive.detach(Box::pin(async move {
                let _ = work.await;
            }));
        }
    }
    Ok(None)
}

async fn run_script(drive: Drive, script: Script) -> DriveResult {
    let Script {
        body,
        finally,
        shared: script,
    } = script;
    let mut outcome: DriveResult = Ok(None);
    for step in &body {
        match run_step(&drive, &script, step).await {
            Ok(None) => {}
            Ok(Some(v)) => {
                outcome = Ok(Some(Box::new(v)));
                break;
            }
            Err(err) => {
                outcome = Err(err);
                break;
            }
        }
    }
    for step in &finally {
        if let Err(err) = run_step(&drive, &script, step).await {
            outcome = Err(err);
            break;
        }
    }
    let ended = match &outcome {
        Ok(_) => said(&Ok(())),
        Err(_) => {
            let failure = std::mem::replace(&mut outcome, Ok(None));
            let failure = failure.map(|_| ());
            let ended = said(&failure);
            outcome = failure.map(|()| None);
            ended
        }
    };
    script.outcomes.with(|o| o.push(ended));
    outcome
}

impl TurnBody for Script {
    fn events(&self) -> EventToPy {
        |_py, _ev| {
            Err(PyRuntimeError::new_err(
                "a scripted turn emits no TurnEvent",
            ))
        }
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(run_script(drive, *self))
    }
}

/// A scripted native turn.
#[pyclass(module = "protocore.native", name = "_TestTurn")]
pub(crate) struct TestTurn {
    steps: Py<PyAny>,
    finally: Py<PyAny>,
    hosts: Py<PyList>,
    state: Py<TestState>,
    outcomes: Arc<LevelLock<Vec<String>>>,
}

crate::gc::gc_class!(TestTurn {
    traverse: [steps, finally, hosts, state]
});

#[pymethods]
impl TestTurn {
    #[new]
    #[pyo3(signature = (steps, finally_steps=None, hosts=None, state=None))]
    fn new(
        py: Python<'_>,
        steps: Py<PyAny>,
        finally_steps: Option<Py<PyAny>>,
        hosts: Option<Bound<'_, PyAny>>,
        state: Option<Py<TestState>>,
    ) -> PyResult<Self> {
        let hosts = match hosts {
            Some(h) => PyList::new(py, h.try_iter()?.collect::<PyResult<Vec<_>>>()?)?,
            None => PyList::empty(py),
        };
        Ok(Self {
            steps,
            finally: finally_steps.unwrap_or_else(|| PyList::empty(py).into_any().unbind()),
            hosts: hosts.unbind(),
            state: match state {
                Some(s) => s,
                None => Py::new(py, TestState::new())?,
            },
            outcomes: Arc::new(LevelLock::new(Level::Cell, Vec::new())),
        })
    }

    /// How each run of the script ended, in order: `"ok"`, `"cancelled"`,
    /// `"closed"`, `"raise"`, `"port:<exception class>"`; and, as
    /// `"left:<the same>"`, how work a run left running ended.
    #[getter]
    fn outcomes(&self) -> Vec<String> {
        self.outcomes.with(|o| o.clone())
    }

    #[getter]
    fn state(&self, py: Python<'_>) -> Py<TestState> {
        self.state.clone_ref(py)
    }

    /// A stream over a fresh run of the script.
    fn open(&self, py: Python<'_>) -> PyResult<TurnStream> {
        Ok(TurnStream::new(Box::new(self.script(py)?)))
    }

    /// The script as a native coroutine: awaiting it runs the script, and
    /// its value is the value of the `("return", v)` step (or `None`).
    fn awaitable(&self, py: Python<'_>) -> PyResult<Py<TurnNext>> {
        host_awaitable(py, Box::new(self.script(py)?))
    }
}

impl TestTurn {
    fn script(&self, py: Python<'_>) -> PyResult<Script> {
        let hosts: Vec<Shared> = self
            .hosts
            .bind(py)
            .iter()
            .map(|h| Shared(Arc::new(h.unbind())))
            .collect();
        let state = self.state.bind(py);
        Ok(Script {
            body: parse(py, self.steps.bind(py), &hosts)?,
            finally: parse(py, self.finally.bind(py), &hosts)?,
            shared: ScriptShared {
                outcomes: self.outcomes.clone(),
                state: state.get().cell.clone(),
                state_obj: Shared(Arc::new(state.clone().into_any().unbind())),
            },
        })
    }
}

/// Make the consumer's step wait, before it takes the turn's next request,
/// until the turn has pushed one (at most [`SETTLE_LIMIT`]): the order a
/// loaded machine gives at random - the turn ahead of the consumer's step -
/// every time.
static SETTLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long a settled step waits for the turn at most.
const SETTLE_LIMIT: Duration = Duration::from_secs(1);

/// `_settle_before_pop(on)`: see [`settle_before_pop`].
#[pyo3::pyfunction]
pub(crate) fn _settle_before_pop(on: bool) {
    SETTLE.store(on, std::sync::atomic::Ordering::Release);
}

pub(crate) fn settle_before_pop(drive: &Drive) {
    if !SETTLE.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    // A turn its consumer polls has nothing on its way unless the runner
    // is polling it right now.
    let start = std::time::Instant::now();
    while !drive.has_request()
        && (!drive.consumer_polls() || drive.polled_now())
        && start.elapsed() < SETTLE_LIMIT
    {
        std::thread::yield_now();
    }
}

/// `_enter_from_a_worker(n)`: `n` tasks of the runtime, each taking the GIL
/// (to make a Python object and drop it) as soon as a worker runs it; the
/// call returns at once. Called from an `atexit` hook, the tasks ask for
/// the GIL while the interpreter shuts down.
#[pyo3::pyfunction]
pub(crate) fn _enter_from_a_worker(n: usize) -> pyo3::PyResult<()> {
    for _ in 0..n {
        super::runtime::spawn(async {
            let _ = super::gil::py_try_enter(|py| {
                let made = pyo3::types::PyList::new(py, [1, 2, 3]);
                drop(made);
            });
        })?;
    }
    Ok(())
}

/// How many times the calling thread entered the interpreter through the
/// bridge (`py_enter`); `None` in a build without the GIL counter.
#[pyo3::pyfunction]
pub(crate) fn _py_enters() -> Option<u64> {
    #[cfg(feature = "count-gil")]
    {
        Some(super::gil::entries_here())
    }
    #[cfg(not(feature = "count-gil"))]
    {
        None
    }
}

/// Put `limit` in place of the configured history length from which a turn
/// is polled on the runtime only (`None`: the configured one again; 0:
/// every turn is the runtime's). The limit in force before.
#[pyo3::pyfunction]
#[pyo3(signature = (limit = None))]
pub(crate) fn _inline_max_history(limit: Option<u64>) -> u64 {
    let before = super::turn_task::inline_max_history();
    super::turn_task::FORCED_LIMIT.store(
        limit.unwrap_or(u64::MAX),
        std::sync::atomic::Ordering::Relaxed,
    );
    before
}
