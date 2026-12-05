// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Jobs for the host's event loop, delivered without the GIL on the worker.
//!
//! One queue per asyncio loop, made the first time a turn runs on it. A
//! worker pushes a job onto a lock-free queue and, when no wake-up is on its
//! way yet, signals a file descriptor the loop watches with `loop.add_reader`:
//! a plain `write(2)`, no GIL. On Linux that is an `eventfd(2)` (one
//! descriptor, an 8-byte counter); where there is none, or it cannot be made,
//! one byte into a socket pair. On the loop's thread `_pump` drains the
//! descriptor, clears the flag and runs every job in the order it was
//! pushed, so the log records a turn writes reach `logging` before the event
//! that follows them.
//!
//! On Windows the pair is a loopback TCP pair (`socket.socketpair()`), the
//! only kind its loops watch: a selector loop reads it with `add_reader`, and
//! the default proactor loop, which has no `add_reader`, keeps one overlapped
//! receive of its proactor pending on it and pumps when that completes. The
//! worker's side is still one `send` and no GIL. Waking the proactor with
//! `call_soon_threadsafe` instead, as this bridge first did, took the GIL on
//! the worker, and so held back every log record a turn wrote until the
//! turn's next wake-up (see [`QueueCore::push`]): records came after the
//! events they precede.
//!
//! A loop that watches no socket (a loop of another kind) is woken by
//! `loop.call_soon_threadsafe(_pump)`: one GIL entry on the worker per batch
//! of jobs, not per job. In a build with the feature `rt-wakeup-fallback`,
//! `PROTOCORE_RT_WAKEUP=threadsafe` takes that path on any loop, to debug the
//! bridge without the descriptor.
//!
//! The queue knows its loop by a weak reference: a collected loop marks the
//! queue gone (`weakref.finalize`), and a job pushed to a gone queue is
//! dropped, which fails whoever waits for it. A closed but still referenced
//! loop never runs `_pump`; the turn finds it by the watchdog of
//! [`super::drive`].

#[cfg(any(unix, windows))]
use std::io::Write;
#[cfg(unix)]
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use crossbeam_queue::SegQueue;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyCFunction, PyDict, PyTuple};

use super::drive::DriveShared;
use super::gil::py_try_enter;
use crate::log_bridge::LogRecordBuf;

/// The variable that forces the `call_soon_threadsafe` wake-up.
#[cfg(feature = "rt-wakeup-fallback")]
pub(crate) const WAKEUP_ENV: &str = "PROTOCORE_RT_WAKEUP";
/// Its value that forces it.
#[cfg(feature = "rt-wakeup-fallback")]
pub(crate) const WAKEUP_THREADSAFE: &str = "threadsafe";
/// Bytes read off the wake-up socket per `read(2)` while draining it.
#[cfg(unix)]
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
    /// An `eventfd(2)`: a write adds to its counter, a read takes it to zero.
    #[cfg(target_os = "linux")]
    EventFd(std::os::fd::OwnedFd),
    #[cfg(unix)]
    Socket {
        tx: std::os::unix::net::UnixStream,
        rx: std::os::unix::net::UnixStream,
    },
    /// The writing end of a loopback pair; the reading end is the Python
    /// socket the loop watches, which also drains it.
    #[cfg(windows)]
    Socket { tx: std::net::TcpStream },
    Threadsafe {
        call_soon_threadsafe: Py<PyAny>,
        pump: Py<PyAny>,
    },
}

/// Counters of the bridge, for `runtime_info()`.
#[derive(Default)]
pub(crate) struct QueueStats {
    pub(crate) jobs: AtomicU64,
    pub(crate) eventfd_wakeups: AtomicU64,
    pub(crate) socket_wakeups: AtomicU64,
    pub(crate) threadsafe_wakeups: AtomicU64,
    pub(crate) pumps: AtomicU64,
    pub(crate) queues: AtomicU64,
}

pub(crate) static STATS: QueueStats = QueueStats {
    jobs: AtomicU64::new(0),
    eventfd_wakeups: AtomicU64::new(0),
    socket_wakeups: AtomicU64::new(0),
    threadsafe_wakeups: AtomicU64::new(0),
    pumps: AtomicU64::new(0),
    queues: AtomicU64::new(0),
};

/// Failed writes of a wake-up byte and the errno of the last one.
pub(crate) static WAKE_ERRORS: AtomicU64 = AtomicU64::new(0);
pub(crate) static LAST_WAKE_ERROR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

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
        // A log record does not wake a loop that is woken with the GIL
        // (`call_soon_threadsafe`): the thread writing it may hold a lock of
        // a crate the extension links, and the loop's thread may be waiting
        // for that lock with the GIL held. The record waits for the next job
        // that wakes the loop, which every turn pushes before its end.
        let quiet = matches!(job, LoopJob::Log(_))
            && matches!(self.waker.get(), Some(Waker::Threadsafe { .. }));
        self.jobs.push(job);
        STATS.jobs.fetch_add(1, Ordering::Relaxed);
        if quiet {
            return;
        }
        // A job the turn pushes while the consumer of this very loop polls
        // it needs no wake-up: that step runs the queue's jobs before it
        // takes a request, calls the host or leaves.
        if !self.armed.swap(true, Ordering::AcqRel) && !super::turn_task::serves(self) {
            self.wake();
        }
    }

    /// Whether the queue was marked gone (its loop closed, or it belongs to
    /// the parent of a `fork()`); reads a flag only.
    pub(crate) fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Acquire) || self.pid != std::process::id()
    }

    /// Wake the loop for jobs pushed without a wake-up, when the step that
    /// was to run them cannot.
    pub(crate) fn wake_for_pushed(&self) {
        if self.armed.load(Ordering::Acquire) {
            self.wake();
        }
    }

    fn wake(&self) {
        match self.waker.get() {
            #[cfg(target_os = "linux")]
            Some(Waker::EventFd(fd)) => {
                STATS.eventfd_wakeups.fetch_add(1, Ordering::Relaxed);
                // A counter at its ceiling means a wake-up is already pending.
                eventfd::signal(fd);
            }
            #[cfg(any(unix, windows))]
            Some(Waker::Socket { tx, .. }) => {
                STATS.socket_wakeups.fetch_add(1, Ordering::Relaxed);
                // A full buffer means a wake-up is already pending.
                if let Err(err) = (&*tx).write(&[1u8]) {
                    WAKE_ERRORS.fetch_add(1, Ordering::Relaxed);
                    LAST_WAKE_ERROR.store(err.raw_os_error().unwrap_or(-1), Ordering::Relaxed);
                }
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
        match self.waker.get() {
            #[cfg(target_os = "linux")]
            Some(Waker::EventFd(fd)) => eventfd::drain(fd),
            #[cfg(unix)]
            Some(Waker::Socket { rx, .. }) => {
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
            _ => {}
        }
        // Acquire pairs with the Release of the worker's `swap(true)`: every
        // job pushed before a worker armed the flag is visible to the pops
        // below (a plain store would order nothing on a weak memory model).
        self.armed.swap(false, Ordering::AcqRel);
        while let Some(job) = self.jobs.pop() {
            run_job(py, job);
        }
    }

    /// Whether jobs wait for the next pump (a wake-up is on its way).
    pub(crate) fn has_jobs(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    /// `"eventfd"`, `"socket"` or `"threadsafe"`: how the loop is woken.
    pub(crate) fn wakeup_kind(&self) -> &'static str {
        match self.waker.get() {
            #[cfg(target_os = "linux")]
            Some(Waker::EventFd(_)) => "eventfd",
            #[cfg(any(unix, windows))]
            Some(Waker::Socket { .. }) => "socket",
            Some(Waker::Threadsafe { .. }) => "threadsafe",
            None => "none",
        }
    }

    /// The queue's flags and length, for `_bridge_state()`.
    #[cfg(feature = "rt-testing")]
    pub(crate) fn describe(&self) -> String {
        #[allow(unused_mut)]
        let mut fd: i64 = -1;
        #[cfg(unix)]
        match self.waker.get() {
            #[cfg(target_os = "linux")]
            Some(Waker::EventFd(eventfd)) => {
                fd = i64::from(std::os::fd::AsRawFd::as_raw_fd(eventfd));
            }
            Some(Waker::Socket { rx, .. }) => fd = i64::from(std::os::fd::AsRawFd::as_raw_fd(rx)),
            _ => {}
        }
        format!(
            "queue@{:x} fd={fd} kind={} armed={} gone={} jobs={} wake_errors={} last_errno={} pumps={}",
            std::ptr::from_ref(self) as usize,
            self.wakeup_kind(),
            self.armed.load(Ordering::SeqCst),
            self.gone.load(Ordering::SeqCst),
            self.jobs.len(),
            WAKE_ERRORS.load(Ordering::Relaxed),
            LAST_WAKE_ERROR.load(Ordering::Relaxed),
            STATS.pumps.load(Ordering::Relaxed),
        )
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

    /// `"eventfd"`, `"socket"` or `"threadsafe"`: how the loop is woken.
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

#[cfg(feature = "rt-wakeup-fallback")]
fn forced_threadsafe() -> bool {
    std::env::var(WAKEUP_ENV).is_ok_and(|v| v.trim() == WAKEUP_THREADSAFE)
}

#[cfg(not(feature = "rt-wakeup-fallback"))]
fn forced_threadsafe() -> bool {
    false
}

/// A descriptor waker `loop.add_reader` watches: an eventfd where there is
/// one, else a socket pair; `None` when neither can be made or the loop does
/// not watch descriptors.
#[cfg(unix)]
fn fd_waker(event_loop: &Bound<'_, PyAny>, pump: &Bound<'_, PyAny>) -> Option<Waker> {
    #[cfg(target_os = "linux")]
    if let Some(fd) = eventfd::open() {
        let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
        return add_reader(event_loop, raw, pump)
            .is_ok()
            .then_some(Waker::EventFd(fd));
    }
    let (tx, rx) = std::os::unix::net::UnixStream::pair().ok()?;
    if tx.set_nonblocking(true).is_err() || rx.set_nonblocking(true).is_err() {
        return None;
    }
    let fd = std::os::fd::AsRawFd::as_raw_fd(&rx);
    add_reader(event_loop, fd, pump)
        .is_ok()
        .then_some(Waker::Socket { tx, rx })
}

/// A loopback socket pair the loop watches (see the head of this file);
/// `None` when it cannot be made or the loop watches no socket.
#[cfg(windows)]
fn fd_waker(event_loop: &Bound<'_, PyAny>, pump: &Bound<'_, PyAny>) -> Option<Waker> {
    use std::os::windows::io::{FromRawSocket, RawSocket};
    static WATCH: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let py = event_loop.py();
    let watch = WATCH
        .get_or_try_init(py, || {
            Ok::<_, PyErr>(
                pyo3::types::PyModule::from_code(
                    py,
                    WINDOWS_WATCH,
                    c"<protocore wake-up>",
                    c"_protocore_wake_up",
                )?
                .getattr("watch")?
                .unbind(),
            )
        })
        .ok()?
        .bind(py);
    let (tx, rx): (Bound<'_, PyAny>, Bound<'_, PyAny>) = py
        .import("socket")
        .ok()?
        .call_method0("socketpair")
        .ok()?
        .extract()
        .ok()?;
    let handle: RawSocket = tx.call_method0("detach").ok()?.extract().ok()?;
    // SAFETY: `detach` gave the socket up: the Python object no longer
    // closes it, so the stream is its one owner.
    let tx = unsafe { std::net::TcpStream::from_raw_socket(handle) };
    if tx.set_nonblocking(true).is_err() || rx.call_method1("setblocking", (false,)).is_err() {
        return None;
    }
    let watched = watch
        .call1((event_loop, &rx, pump))
        .and_then(|answer| answer.is_truthy())
        .unwrap_or(false);
    if !watched {
        let _ = rx.call_method0("close");
        return None;
    }
    Some(Waker::Socket { tx })
}

/// How a loop on Windows watches the reading end: `add_reader` where the
/// loop has it, else a receive of its proactor kept pending. The callbacks
/// run in an empty context, for the reason [`add_reader`] gives. A receive
/// that ends without data (the queue and its socket went), cancelled (the
/// loop closed) or failed is not made again.
#[cfg(windows)]
const WINDOWS_WATCH: &std::ffi::CStr = c"import contextvars


def watch(loop, sock, pump):
    empty = contextvars.Context()

    def ready():
        try:
            sock.recv(4096)
        except (BlockingIOError, InterruptedError):
            pass
        except OSError:
            loop.remove_reader(sock)
            return
        pump()

    try:
        empty.run(loop.add_reader, sock, ready)
        return True
    except NotImplementedError:
        pass
    proactor = getattr(loop, '_proactor', None)
    if proactor is None:
        return False

    def received(future):
        if future.cancelled() or future.exception() is not None or not future.result():
            return
        pump()
        arm()

    def arm():
        try:
            future = proactor.recv(sock, 4096)
        except OSError:
            return
        future.add_done_callback(received, context=empty)

    arm()
    return True
";

/// No descriptor waker elsewhere: the loop is woken with
/// `call_soon_threadsafe` (see the head of this file).
#[cfg(not(any(unix, windows)))]
fn fd_waker(_event_loop: &Bound<'_, PyAny>, _pump: &Bound<'_, PyAny>) -> Option<Waker> {
    None
}

/// `loop.add_reader(fd, pump)` run in an empty context: the loop keeps the
/// reader's handle, and a handle keeps the context it was made in, for the
/// loop's life. Made in the caller's, it would keep the first consumer's
/// context and what its context vars refer to (a request scope, the task)
/// as long as the loop runs.
#[cfg(unix)]
fn add_reader<'py>(
    event_loop: &Bound<'py, PyAny>,
    fd: std::os::fd::RawFd,
    pump: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = event_loop.py();
    let empty = py.import("contextvars")?.getattr("Context")?.call0()?;
    empty.call_method1("run", (event_loop.getattr("add_reader")?, fd, pump))
}

/// `eventfd(2)` through libc: the only unsafe calls of the wake-up.
#[cfg(target_os = "linux")]
mod eventfd {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// A non-blocking, close-on-exec eventfd at zero.
    pub(super) fn open() -> Option<OwnedFd> {
        // SAFETY: eventfd takes two integers and returns a new descriptor
        // or -1; nothing else is touched.
        let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        // SAFETY: a non-negative result is a descriptor this process now
        // owns and nothing else refers to.
        (raw >= 0).then(|| unsafe { OwnedFd::from_raw_fd(raw) })
    }

    /// Add one to the counter. A full counter (`EAGAIN`) already wakes.
    pub(super) fn signal(fd: &OwnedFd) {
        let one: u64 = 1;
        // SAFETY: writes the 8 bytes of `one`, which outlives the call, to
        // a descriptor `fd` keeps open.
        let _ = unsafe {
            libc::write(
                fd.as_raw_fd(),
                std::ptr::from_ref(&one).cast(),
                std::mem::size_of::<u64>(),
            )
        };
    }

    /// Take the counter to zero; one read does it (no `EFD_SEMAPHORE`).
    pub(super) fn drain(fd: &OwnedFd) {
        let mut count: u64 = 0;
        // SAFETY: reads at most 8 bytes into `count`, which outlives the
        // call, from a descriptor `fd` keeps open; `EAGAIN` (already zero)
        // and `EINTR` leave it untouched, and a later signal wakes again.
        let _ = unsafe {
            libc::read(
                fd.as_raw_fd(),
                std::ptr::from_mut(&mut count).cast(),
                std::mem::size_of::<u64>(),
            )
        };
    }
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
    let waker = if forced_threadsafe() {
        None
    } else {
        fd_waker(event_loop, &pump)
    };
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
