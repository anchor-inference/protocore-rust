// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Jobs for the host's event loop, delivered without the GIL on the worker.
//!
//! One queue per asyncio loop, made the first time a turn runs on it. A
//! worker pushes a job onto a lock-free queue and, when no wake-up is on its
//! way yet, writes one byte into a socket pair whose other end the loop
//! watches with `loop.add_reader` - a plain `write(2)`, no GIL. On the loop's
//! thread `_pump` drains the socket, clears the flag and runs every job in
//! the order it was pushed, so the log records a turn writes reach `logging`
//! before the event that follows them.
//!
//! A loop without `add_reader` (the proactor loop, a loop of another kind) is
//! woken by `loop.call_soon_threadsafe(_pump)` instead: one GIL entry on the
//! worker per batch of jobs, not per job. `PROTOCORE_RT_WAKEUP=threadsafe`
//! takes that path on any loop, to debug the bridge without the socket.
//!
//! The queue knows its loop by a weak reference: a collected loop marks the
//! queue gone (`weakref.finalize`), and a job pushed to a gone queue is
//! dropped, which fails whoever waits for it. A closed but still referenced
//! loop never runs `_pump`; the turn finds it by the watchdog of
//! [`super::drive`].

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use crossbeam_queue::SegQueue;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyCFunction, PyDict, PyTuple};

use super::drive::DriveShared;
use super::gil::py_try_enter;
use super::log_bridge::LogRecordBuf;

/// The variable that forces the `call_soon_threadsafe` wake-up.
pub(crate) const WAKEUP_ENV: &str = "PROTOCORE_RT_WAKEUP";
/// Its value that forces it.
pub(crate) const WAKEUP_THREADSAFE: &str = "threadsafe";
/// Bytes read off the wake-up socket per `read(2)` while draining it.
const DRAIN_CHUNK: usize = 256;

/// One thing the loop's thread does for the native side.
pub(crate) enum LoopJob {
    /// A drive has a request for the task that consumes it.
    Wake(Arc<DriveShared>),
    /// A log record of native code, for Python `logging`.
    Log(LogRecordBuf),
    /// Anything else that needs the loop's thread.
    Run(Box<dyn FnOnce(Python<'_>) + Send>),
}

enum Waker {
    Socket {
        tx: std::os::unix::net::UnixStream,
        rx: std::os::unix::net::UnixStream,
    },
    Threadsafe {
        call_soon_threadsafe: Py<PyAny>,
        pump: Py<PyAny>,
    },
}

/// Counters of the bridge, for `runtime_info()`.
#[derive(Default)]
pub(crate) struct QueueStats {
    pub(crate) jobs: AtomicU64,
    pub(crate) socket_wakeups: AtomicU64,
    pub(crate) threadsafe_wakeups: AtomicU64,
    pub(crate) pumps: AtomicU64,
    pub(crate) queues: AtomicU64,
}

pub(crate) static STATS: QueueStats = QueueStats {
    jobs: AtomicU64::new(0),
    socket_wakeups: AtomicU64::new(0),
    threadsafe_wakeups: AtomicU64::new(0),
    pumps: AtomicU64::new(0),
    queues: AtomicU64::new(0),
};

/// The native side of one loop's queue.
pub(crate) struct QueueCore {
    jobs: SegQueue<LoopJob>,
    armed: AtomicBool,
    gone: AtomicBool,
    waker: OnceLock<Waker>,
    /// `weakref.ref(loop)`.
    loop_ref: Arc<Py<PyAny>>,
    pid: u32,
}

impl QueueCore {
    /// Push a job and wake the loop when no wake-up is on its way. A gone
    /// queue drops the job: whoever waits for it is failed by the drop.
    pub(crate) fn push(&self, job: LoopJob) {
        if self.gone.load(Ordering::Acquire) {
            drop(job);
            return;
        }
        self.jobs.push(job);
        STATS.jobs.fetch_add(1, Ordering::Relaxed);
        if !self.armed.swap(true, Ordering::AcqRel) {
            self.wake();
        }
    }

    fn wake(&self) {
        match self.waker.get() {
            Some(Waker::Socket { tx, .. }) => {
                STATS.socket_wakeups.fetch_add(1, Ordering::Relaxed);
                // A full buffer means a wake-up is already pending.
                let _ = (&*tx).write(&[1u8]);
            }
            Some(Waker::Threadsafe {
                call_soon_threadsafe,
                pump,
            }) => {
                STATS.threadsafe_wakeups.fetch_add(1, Ordering::Relaxed);
                let woke = py_try_enter(|py| call_soon_threadsafe.call1(py, (pump.clone_ref(py),)));
                if !matches!(woke, Ok(Ok(_))) {
                    // The loop is closed (or the GIL could not be taken).
                    self.gone.store(true, Ordering::Release);
                }
            }
            None => {}
        }
    }

    /// Whether the loop is gone or closed. Reads `loop.is_closed()` with the
    /// GIL when it has to; the watchdog calls it, rarely.
    pub(crate) fn loop_gone(&self) -> bool {
        if self.gone.load(Ordering::Acquire) || self.pid != std::process::id() {
            return true;
        }
        let closed = py_try_enter(|py| -> bool {
            let Ok(target) = self.loop_ref.bind(py).call0() else {
                return true;
            };
            if target.is_none() {
                return true;
            }
            target
                .call_method0("is_closed")
                .and_then(|v| v.is_truthy())
                .unwrap_or(true)
        })
        .unwrap_or(false);
        if closed {
            self.gone.store(true, Ordering::Release);
        }
        closed
    }

    /// Run every job queued so far, on the loop's thread.
    pub(crate) fn pump(&self, py: Python<'_>) {
        STATS.pumps.fetch_add(1, Ordering::Relaxed);
        // Drain first, then disarm: a byte written after the drain stays for
        // the next pump, and a worker that found the flag still set pushed
        // its job before the flag is cleared, so the loop below takes it.
        // (Disarming first would let a byte written between the two be
        // drained with the flag left set: the next push would wake nobody.)
        if let Some(Waker::Socket { rx, .. }) = self.waker.get() {
            let mut buf = [0u8; DRAIN_CHUNK];
            loop {
                match (&*rx).read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        self.armed.store(false, Ordering::SeqCst);
        while let Some(job) = self.jobs.pop() {
            run_job(py, job);
        }
    }

    /// `"socket"` or `"threadsafe"`: how the loop is woken.
    pub(crate) fn wakeup_kind(&self) -> &'static str {
        match self.waker.get() {
            Some(Waker::Socket { .. }) => "socket",
            Some(Waker::Threadsafe { .. }) => "threadsafe",
            None => "none",
        }
    }

    /// The weak reference to the queue's loop, for jobs that need the loop.
    pub(crate) fn event_loop_ref(&self) -> Arc<Py<PyAny>> {
        self.loop_ref.clone()
    }

    /// Mark the queue gone and drop what it still holds.
    fn release(&self) {
        self.gone.store(true, Ordering::Release);
        while let Some(job) = self.jobs.pop() {
            drop(job);
        }
    }
}

/// The loop behind `loop_ref`, if it is still alive and open.
pub(crate) fn upgrade<'py>(py: Python<'py>, loop_ref: &Py<PyAny>) -> Option<Bound<'py, PyAny>> {
    let target = loop_ref.bind(py).call0().ok()?;
    if target.is_none() {
        return None;
    }
    let closed = target
        .call_method0("is_closed")
        .and_then(|v| v.is_truthy())
        .unwrap_or(true);
    (!closed).then_some(target)
}

fn run_job(py: Python<'_>, job: LoopJob) {
    match job {
        LoopJob::Wake(drive) => drive.wake_on_loop(py),
        LoopJob::Log(record) => record.deliver(py),
        LoopJob::Run(f) => f(py),
    }
}

/// The Python object of a queue: `_pump` is what the loop calls.
#[pyclass(frozen, module = "protocore.native", name = "_LoopQueue")]
pub(crate) struct LoopQueue {
    core: Arc<QueueCore>,
}

#[pymethods]
impl LoopQueue {
    fn _pump(&self, py: Python<'_>) {
        self.core.pump(py);
    }

    fn _release(&self) {
        self.core.release();
    }

    /// `"socket"` or `"threadsafe"`: how the loop is woken.
    #[getter]
    fn wakeup(&self) -> &'static str {
        self.core.wakeup_kind()
    }
}

static REGISTRY: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// `weakref.WeakKeyDictionary` loop -> `_LoopQueue`.
fn registry(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    REGISTRY
        .get_or_try_init(py, || {
            Ok::<_, PyErr>(
                py.import("weakref")?
                    .getattr("WeakKeyDictionary")?
                    .call0()?
                    .unbind(),
            )
        })
        .map(|r| r.bind(py))
}

fn forced_threadsafe() -> bool {
    std::env::var(WAKEUP_ENV).is_ok_and(|v| v.trim() == WAKEUP_THREADSAFE)
}

/// The queue of `event_loop`, made on first use.
pub(crate) fn queue_for(py: Python<'_>, event_loop: &Bound<'_, PyAny>) -> PyResult<Arc<QueueCore>> {
    let reg = registry(py)?;
    if let Ok(found) = reg
        .call_method1("get", (event_loop,))?
        .cast_into::<LoopQueue>()
    {
        let core = found.get().core.clone();
        if core.pid == std::process::id() && !core.gone.load(Ordering::Acquire) {
            return Ok(core);
        }
    }
    let weakref = py.import("weakref")?;
    let core = Arc::new(QueueCore {
        jobs: SegQueue::new(),
        armed: AtomicBool::new(false),
        gone: AtomicBool::new(false),
        waker: OnceLock::new(),
        loop_ref: Arc::new(weakref.getattr("ref")?.call1((event_loop,))?.unbind()),
        pid: std::process::id(),
    });
    let queue = Bound::new(py, LoopQueue { core: core.clone() })?;
    let pump = queue.getattr("_pump")?;
    let mut waker = None;
    if !forced_threadsafe()
        && let Ok((tx, rx)) = std::os::unix::net::UnixStream::pair()
        && tx.set_nonblocking(true).is_ok()
        && rx.set_nonblocking(true).is_ok()
    {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&rx);
        if event_loop.call_method1("add_reader", (fd, &pump)).is_ok() {
            waker = Some(Waker::Socket { tx, rx });
        }
    }
    let waker = match waker {
        Some(w) => w,
        None => {
            // The pump of the fallback holds the queue weakly: the queue owns
            // the waker, and the waker must not keep the queue alive.
            let weak: Weak<QueueCore> = Arc::downgrade(&core);
            let pump = PyCFunction::new_closure(
                py,
                Some(c"_pump"),
                None,
                move |args: &Bound<'_, PyTuple>, _kw: Option<&Bound<'_, PyDict>>| {
                    if let Some(core) = weak.upgrade() {
                        core.pump(args.py());
                    }
                },
            )?;
            Waker::Threadsafe {
                call_soon_threadsafe: event_loop.getattr("call_soon_threadsafe")?.unbind(),
                pump: pump.into_any().unbind(),
            }
        }
    };
    let _ = core.waker.set(waker);
    reg.set_item(event_loop, &queue)?;
    weakref
        .getattr("finalize")?
        .call1((event_loop, queue.getattr("_release")?))?;
    STATS.queues.fetch_add(1, Ordering::Relaxed);
    Ok(core)
}
