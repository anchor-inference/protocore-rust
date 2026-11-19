// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `tracing` records of native code, delivered to Python `logging`.
//!
//! The crate logs with `tracing`, its `target` the name of the Python logger
//! of the reference module (`protocore.runtime.query`, ...), so `caplog`
//! filters by the same names. This layer is the bridge to `logging`:
//!
//! * **Filter without the GIL.** A table `target -> route` decides in
//!   `enabled()` whether a record is built at all: a target that writes to
//!   the logger of its name is filtered by the copy of that logger's
//!   `isEnabledFor` cache ([`levels_watch`]), so a record is dropped here
//!   exactly when the reference's `logger.warning(...)` would find `False`
//!   cached for its level - a level changed by `setLevel`, by
//!   `logging.disable` or by an assignment (`logger.level = ...`) is seen by
//!   the next record as the reference sees it. A record dropped costs one
//!   hash lookup and two atomic loads. A target the table does not know yet
//!   is let through and learnt when its record is delivered; a target that
//!   wrote to a logger other than the one of its name (`py_logger`, the
//!   fallback) is never filtered here, since one of its loggers says nothing
//!   of the others. The logger of a name is
//!   `protocore.logging_utils.get_logger(name)` the first time - which keeps
//!   the reference's WARNING default, as a module of the reference gets its
//!   logger once at import - and that same object afterwards.
//!   `_log_levels_changed()` makes every next record ask `logging` again.
//! * **Delivery in order.** A record written by a turn goes to the queue of
//!   the turn's loop ([`scoped`] tells the layer which one, around every
//!   poll of the turn) and reaches `logger.handle()` on the loop's thread
//!   before the event that follows it. A record written outside any turn - a
//!   native function called from Python - is delivered at once, on the
//!   calling thread.
//! * **Nothing under a lock.** A record written while the thread holds a
//!   native lock is kept in a thread-local buffer and delivered after the
//!   lock is released (at the thread's next record, or when the turn's poll
//!   returns), so a `logging.Handler` that reads the engine never waits for
//!   a lock its own thread holds.
//!
//! * **Never the GIL on a thread Python does not know.** A thread of the
//!   runtime (or any other native thread) that writes a record outside a
//!   turn does not take the GIL for it: it may be inside code that holds a
//!   lock of its own - a crate the extension links, a waker, a callback - and
//!   the thread holding the GIL may be waiting for that lock. The record goes
//!   to a bounded queue ([`OFF_LOOP_CAPACITY`]; what does not fit is counted
//!   and reported by one record) that a thread with the GIL empties: every
//!   step of a native awaitable on the loop's thread (the last step of a
//!   turn included), every record written on a thread of Python (before that
//!   record, so a thread's records keep their order), `_log_levels_changed()`
//!   and `_shutdown()`; and a record that finds the queue without a drain on
//!   its way schedules one on the loop that last launched native work, woken
//!   by its file descriptor, so work that outlives its turn (a release of a
//!   dropped stream, the connection pool) is logged without a next turn. A thread of
//!   Python delivers its own records at once, as before.
//! * **Only the extension's own records.** A record of a crate the
//!   extension links (`hyper`, `reqwest`, `rustls`, `tokio`, ...) is never
//!   built: those crates write records while they hold locks of their own -
//!   the connection pool of `hyper` puts a connection back under its mutex
//!   and logs there - and taking the GIL under such a lock deadlocks against
//!   the loop's thread, which holds the GIL while it polls a turn that checks
//!   a connection out of the same pool. [`own_target`] names the targets that
//!   are delivered; the reference does not log through these crates either.
//!
//! A record's logger can be named by a `py_logger` field instead of its
//! target (the binding's own tests do this), `exc` carries the text a
//! `logger.exception` of the reference attaches (`record.exc_text`), and
//! `py_level` a Python level `tracing` has no name for (`CRITICAL`).
//!
//! `exc_info` is the reference's `exc_info=exc` (`logger.exception`,
//! `logger.warning(..., exc_info=True)` in an `except`): the field holds the
//! error as `&dyn std::error::Error` (`exc_info = &err as &(dyn Error +
//! 'static)`), and the record gets `record.exc_info = (type, value,
//! traceback)` of the Python exception it stands for - the host's own object
//! with its traceback when the error is a [`PortError`] the host raised, an
//! exception of the first importable class of its chain otherwise (a
//! [`PortError`] of native code, or an `LlmError`, through
//! `llm_port_error`). Any other error type is kept as text only
//! (`record.exc_text`), as `exc` is.
//!
//! [`PortError`]: protocore::ports::PortError
//!
//! A Rust host installs its own subscriber; the binding installs this one
//! only when none is installed yet.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use arc_swap::ArcSwapOption;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use tracing::field::{Field, Visit};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata};
use tracing_subscriber::layer::{Context as LayerContext, Layer};

use protocore::exec::lock::{Level as LockLevel, LevelLock};
use protocore::ports::PortError;

use crate::rt::gil::py_enter;
use crate::rt::host_error::port_error_into_py;
use crate::rt::loop_queue::{LoopJob, QueueCore};

mod levels_watch;

/// Python's numeric levels.
const PY_CRITICAL: u8 = 50;
const PY_ERROR: u8 = 40;
const PY_WARNING: u8 = 30;
const PY_INFO: u8 = 20;
const PY_DEBUG: u8 = 10;
/// `tracing`'s TRACE, below `logging.DEBUG`.
const PY_TRACE: u8 = 5;

/// The logger a record goes to when its target is not a Python name.
const FALLBACK_LOGGER: &str = "protocore";

/// Whether `target` is a record of the extension itself: a Python logger name
/// of the reference (`protocore.runtime.query`) or a module path of one of
/// the extension's crates (`protocore::...`, `protocore_openai::...`,
/// `_rs::...`). Every other target is a crate the extension links, and its
/// records do not reach `logging` (see the module documentation).
fn own_target(target: &str) -> bool {
    target.starts_with(FALLBACK_LOGGER) || target == "_rs" || target.starts_with("_rs::")
}

fn py_level(level: &Level) -> u8 {
    match *level {
        Level::ERROR => PY_ERROR,
        Level::WARN => PY_WARNING,
        Level::INFO => PY_INFO,
        Level::DEBUG => PY_DEBUG,
        Level::TRACE => PY_TRACE,
    }
}

/// How the records of a target are filtered before they are built.
#[derive(Clone)]
enum Route {
    /// By the copy of the cache of the logger of the target's name.
    Logger(Arc<levels_watch::Mirror>),
    /// Not at all: the target wrote to another logger too, or its logger's
    /// cache cannot be watched.
    Any,
}

/// `target -> route`. Empty until the first record is delivered.
static LEVELS: ArcSwapOption<HashMap<String, Route>> = ArcSwapOption::const_empty();

/// The logger of each name records went to, with the copy of its cache:
/// `get_logger(name)` the first time, the same object afterwards.
static LOGGERS: LevelLock<Option<HashMap<String, KnownLogger>>> =
    LevelLock::new(LockLevel::Cell, None);

/// A logger records went to, and the copy of its cache.
type KnownLogger = (Py<PyAny>, Option<Arc<levels_watch::Mirror>>);

/// One record on its way to `logging`.
pub(crate) struct LogRecordBuf {
    logger: String,
    /// The `tracing` target the record was written with (empty for a record
    /// the bridge makes itself): its logger's level goes into the threshold
    /// of the target.
    target: String,
    level: u8,
    msg: String,
    exc: Option<String>,
    exc_info: Option<PortError>,
}

static GET_LOGGER: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// How many records written on native threads outside a turn wait for a
/// thread with the GIL at most; the ones past it are dropped and counted.
pub(crate) const OFF_LOOP_CAPACITY: usize = 4096;

/// Records written on native threads outside a turn, in the order they were
/// written, and how many did not fit.
struct OffLoop {
    records: VecDeque<LogRecordBuf>,
    dropped: u64,
}

static OFF_LOOP: LevelLock<OffLoop> = LevelLock::new(
    LockLevel::Cell,
    OffLoop {
        records: VecDeque::new(),
        dropped: 0,
    },
);

/// Whether the current thread is one of Python's: it has a thread state
/// (whether it holds the GIL now or released it around native code). A
/// thread of the runtime that entered the interpreter has one only while it
/// holds the GIL (`PyGILState_Ensure` makes it, `PyGILState_Release` drops
/// it), so `false` means a native thread that does not hold the GIL.
fn python_thread() -> bool {
    // SAFETY: `PyGILState_GetThisThreadState` may be called from any thread
    // with or without the GIL (it reads the thread-local state of the
    // gilstate API and touches no object); the pointer is only compared to
    // NULL, never dereferenced.
    !unsafe { pyo3::ffi::PyGILState_GetThisThreadState() }.is_null()
}

/// The queue of the loop that last launched native work: where a drain of
/// [`OFF_LOOP`] is scheduled when records arrive between two turns.
static HOME: ArcSwapOption<QueueCore> = ArcSwapOption::const_empty();
/// The queue (its address) a drain is queued on that has not started yet;
/// `0` for none. A drain dropped without running (its loop went) clears it,
/// and a queue that is not the home one any more does not hold it up.
static DRAIN_SCHEDULED: AtomicUsize = AtomicUsize::new(0);

/// Clears [`DRAIN_SCHEDULED`] for its queue when the job that holds it runs
/// or is dropped unrun.
struct DrainScheduled(usize);

impl Drop for DrainScheduled {
    fn drop(&mut self) {
        let _ = DRAIN_SCHEDULED.compare_exchange(self.0, 0, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// `queue` is the loop native work was just launched on (`rt::drive::launch`).
pub(crate) fn home(queue: &Arc<QueueCore>) {
    let same = HOME
        .load()
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, queue));
    if !same {
        HOME.store(Some(queue.clone()));
    }
}

fn queue_off_loop(record: LogRecordBuf) {
    OFF_LOOP.with(|q| {
        if q.records.len() >= OFF_LOOP_CAPACITY {
            q.dropped += 1;
        } else {
            q.records.push_back(record);
        }
    });
    schedule_drain();
}

/// Have the home loop empty [`OFF_LOOP`] soon, without the GIL here: a job of
/// its queue, which wakes it by its file descriptor (eventfd or socket). A
/// loop woken only with the GIL (`call_soon_threadsafe`) is not woken from
/// here; its records wait for its next step, as do the records of a process
/// whose loops have all gone.
fn schedule_drain() {
    let Some(queue) = HOME.load_full() else {
        return;
    };
    if queue.is_gone() || queue.wakeup_kind() == "threadsafe" {
        return;
    }
    let at = Arc::as_ptr(&queue) as usize;
    if DRAIN_SCHEDULED.swap(at, Ordering::AcqRel) == at {
        return;
    }
    let scheduled = DrainScheduled(at);
    queue.push(LoopJob::Run(Box::new(move |py| {
        // Cleared before the drain: a record that arrives while it runs
        // schedules a drain of its own.
        drop(scheduled);
        drain_off_loop(py);
    })));
}

/// Deliver the records native threads wrote outside a turn, on a thread
/// with the GIL that holds no native lock.
pub(crate) fn drain_off_loop(py: Python<'_>) {
    if protocore::exec::lock::locks_held() > 0 {
        // Not here: the records stay for the next drain, which the next
        // record (or the next step of a turn) makes.
        return;
    }
    loop {
        let (records, dropped) = OFF_LOOP.with(|q| {
            (
                std::mem::take(&mut q.records),
                std::mem::take(&mut q.dropped),
            )
        });
        if records.is_empty() && dropped == 0 {
            return;
        }
        for record in records {
            record.deliver(py);
        }
        if dropped > 0 {
            LogRecordBuf {
                logger: "protocore.native".to_string(),
                target: String::new(),
                level: PY_WARNING,
                msg: format!(
                    "{dropped} log record(s) written on native threads were dropped: more than {OFF_LOOP_CAPACITY} were waiting for the GIL"
                ),
                exc: None,
                exc_info: None,
            }
            .deliver(py);
        }
    }
}

/// `protocore.logging_utils.get_logger`, or `logging.getLogger` when the
/// package is not importable.
fn get_logger<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    let factory = GET_LOGGER.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        match py.import("protocore.logging_utils") {
            Ok(m) => Ok(m.getattr("get_logger")?.unbind()),
            Err(_) => Ok(py.import("logging")?.getattr("getLogger")?.unbind()),
        }
    })?;
    factory.bind(py).call1((name,))
}

/// The logger of `name` and the copy of its cache, made the first time.
fn logger_of<'py>(
    py: Python<'py>,
    name: &str,
) -> PyResult<(Bound<'py, PyAny>, Option<Arc<levels_watch::Mirror>>)> {
    let known = LOGGERS.with(|loggers| {
        loggers
            .as_ref()
            .and_then(|l| l.get(name))
            .map(|(logger, mirror)| (logger.clone_ref(py), mirror.clone()))
    });
    let logger = match known {
        Some((logger, mirror)) => {
            let logger = logger.into_bound(py);
            // The cache is the dictionary the mirror copies, or the logger
            // has no mirror: the same answers as before. Another dictionary
            // assigned as `_cache` is mirrored afresh.
            let same = match &mirror {
                None => true,
                Some(mirror) => logger
                    .getattr("_cache")
                    .is_ok_and(|cache| mirror.mirrors(&cache)),
            };
            if same {
                return Ok((logger, mirror));
            }
            logger
        }
        None => get_logger(py, name)?,
    };
    let mirror = levels_watch::mirror(&logger);
    let kept = (logger.clone().unbind(), mirror.clone());
    let displaced = LOGGERS.with(|loggers| {
        loggers
            .get_or_insert_with(HashMap::new)
            .insert(name.to_string(), kept)
    });
    // Released after the lock.
    drop(displaced);
    Ok((logger, mirror))
}

/// Learn how the records of `target` are filtered from one delivered to
/// `logger`: by `logger`'s cache while every record of the target went to
/// the logger of its name, not at all once one went elsewhere.
fn learn(target: &str, logger: &str, mirror: Option<&Arc<levels_watch::Mirror>>) {
    if target.is_empty() {
        return;
    }
    let route = match mirror {
        Some(mirror) if logger == target => Route::Logger(mirror.clone()),
        _ => Route::Any,
    };
    let known = LEVELS.load().as_ref().and_then(|m| m.get(target)).cloned();
    let next = match (known, route) {
        (Some(Route::Any), _) => return,
        (Some(Route::Logger(have)), Route::Logger(new)) if Arc::ptr_eq(&have, &new) => return,
        // The logger of the target's name with a mirror made afresh (its
        // `_cache` was another dictionary): filtered by the new one.
        (Some(Route::Logger(_)), Route::Logger(new)) => Route::Logger(new),
        (Some(Route::Logger(_)), Route::Any) => Route::Any,
        (None, route) => route,
    };
    let levels = LEVELS.rcu(|map| {
        let mut map = map.as_deref().cloned().unwrap_or_default();
        map.insert(target.to_string(), next.clone());
        Some(Arc::new(map))
    });
    drop(levels);
}

impl LogRecordBuf {
    /// `logger.handle(logger.makeRecord(...))`, on a thread with the GIL.
    pub(crate) fn deliver(self, py: Python<'_>) {
        let result = (|| -> PyResult<()> {
            let (logger, mirror) = logger_of(py, &self.logger)?;
            learn(&self.target, &self.logger, mirror.as_ref());
            if !logger
                .call_method1("isEnabledFor", (self.level,))?
                .is_truthy()?
            {
                return Ok(());
            }
            let exc_info = match &self.exc_info {
                Some(err) => exc_info_tuple(py, err)?,
                None => py.None(),
            };
            let record = logger.call_method1(
                "makeRecord",
                (
                    &self.logger,
                    self.level,
                    "",
                    0,
                    &self.msg,
                    pyo3::types::PyTuple::empty(py),
                    exc_info,
                ),
            )?;
            if let Some(exc) = &self.exc {
                record.setattr("exc_text", exc)?;
            }
            logger.call_method1("handle", (record,))?;
            Ok(())
        })();
        if let Err(err) = result {
            err.write_unraisable(py, None);
        }
    }
}

/// `(type(exc), exc, exc.__traceback__)` of the exception `err` stands for.
fn exc_info_tuple(py: Python<'_>, err: &PortError) -> PyResult<Py<PyAny>> {
    let value = port_error_into_py(py, err).into_value(py).into_bound(py);
    let traceback = value.getattr("__traceback__")?;
    Ok(pyo3::types::PyTuple::new(
        py,
        [value.get_type().into_any(), value.into_any(), traceback],
    )?
    .into_any()
    .unbind())
}

/// Deliver what waits before a step of a turn: the records a thread
/// buffered under a lock and those native threads wrote outside a turn.
pub(crate) fn refresh_levels(py: Python<'_>) {
    flush_pending();
    drain_off_loop(py);
}

/// `_log_levels_changed()`: every next record of native code is built and
/// asks `logging` whether it is enabled, after a change of levels made
/// where the copies of the loggers' caches do not see it.
#[pyfunction]
#[pyo3(name = "_log_levels_changed")]
pub(crate) fn log_levels_changed(py: Python<'_>) {
    flush_pending();
    drain_off_loop(py);
    levels_watch::forget_all();
}

thread_local! {
    /// The queue of the turn this thread is polling.
    static SINK: RefCell<Option<Arc<QueueCore>>> = const { RefCell::new(None) };
    /// Records written under a native lock, in order.
    static PENDING: RefCell<Vec<LogRecordBuf>> = const { RefCell::new(Vec::new()) };
}

fn send(record: LogRecordBuf) {
    let queued = SINK.with(|s| match s.borrow().as_ref() {
        Some(queue) => {
            queue.push(LoopJob::Log(record));
            None
        }
        None => Some(record),
    });
    let Some(record) = queued else {
        return;
    };
    if python_thread() {
        py_enter(|py| {
            // What native threads wrote before this record goes first.
            drain_off_loop(py);
            record.deliver(py);
        });
    } else {
        queue_off_loop(record);
    }
}

/// Deliver what this thread buffered under a lock, when it holds none now.
pub(crate) fn flush_pending() {
    if protocore::exec::lock::locks_held() > 0 {
        return;
    }
    let pending = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    for record in pending {
        send(record);
    }
}

#[derive(Default)]
struct Fields {
    message: Option<String>,
    exc: Option<String>,
    exc_info: Option<PortError>,
    py_logger: Option<String>,
    py_level: Option<u8>,
}

/// The name of the field that carries an error as `exc_info`.
const EXC_INFO: &str = "exc_info";

/// The Python exception an error of native code stands for: a
/// [`PortError`] as it is, an `LlmError` as the port error it is raised as.
fn as_port_error(error: &(dyn std::error::Error + 'static)) -> Option<PortError> {
    if let Some(err) = error.downcast_ref::<PortError>() {
        return Some(err.clone());
    }
    error
        .downcast_ref::<protocore::contracts::llm::LlmError>()
        .map(|err| protocore::runtime::turn_policies::llm_port_error(err.clone()))
}

/// The text of an error and of its sources, one per line.
fn error_text(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push('\n');
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

impl Visit for Fields {
    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        match field.name() {
            EXC_INFO => match as_port_error(value) {
                Some(err) => self.exc_info = Some(err),
                None => self.exc = Some(error_text(value)),
            },
            "exc" => self.exc = Some(error_text(value)),
            _ => self.record_debug(field, &tracing::field::display(value)),
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message = Some(value.to_string()),
            "exc" => self.exc = Some(value.to_string()),
            "py_logger" => self.py_logger = Some(value.to_string()),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "py_level" {
            self.py_level = u8::try_from(value).ok();
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "py_level" {
            self.py_level = u8::try_from(value).ok();
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = Some(format!("{value:?}")),
            "exc" => self.exc = Some(format!("{value:?}")),
            "py_logger" => self.py_logger = Some(format!("{value:?}")),
            _ => {}
        }
    }
}

/// The layer that hands records to Python `logging`.
pub(crate) struct LogBridge;

impl<S: tracing::Subscriber> Layer<S> for LogBridge {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if !own_target(metadata.target()) {
            return Interest::never();
        }
        // Levels change at run time (`caplog.set_level`): ask every time.
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>, _ctx: LayerContext<'_, S>) -> bool {
        if !metadata.is_event() || !own_target(metadata.target()) {
            return false;
        }
        match LEVELS
            .load()
            .as_ref()
            .and_then(|m| m.get(metadata.target()))
        {
            Some(Route::Logger(mirror)) => mirror.may_be_enabled(py_level(metadata.level())),
            Some(Route::Any) | None => true,
        }
    }

    fn on_event(&self, event: &Event<'_>, _ctx: LayerContext<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let metadata = event.metadata();
        let target = metadata.target();
        let logger = fields.py_logger.unwrap_or_else(|| {
            if target.starts_with(FALLBACK_LOGGER) {
                target.to_string()
            } else {
                FALLBACK_LOGGER.to_string()
            }
        });
        let record = LogRecordBuf {
            target: target.to_string(),
            logger,
            level: fields
                .py_level
                .unwrap_or_else(|| py_level(metadata.level()))
                .min(PY_CRITICAL),
            msg: fields.message.unwrap_or_default(),
            exc: fields.exc,
            exc_info: fields.exc_info,
        };
        if protocore::exec::lock::locks_held() > 0 {
            PENDING.with(|p| p.borrow_mut().push(record));
            // Delivered when the thread lets go of its last native lock, not
            // at its next record, which may never come.
            protocore::exec::lock::after_last_unlock();
            return;
        }
        flush_pending();
        send(record);
    }
}

/// Install the layer as the global subscriber unless the process has one.
pub(crate) fn install(py: Python<'_>) {
    use tracing_subscriber::layer::SubscriberExt;
    // What a thread buffered under a native lock goes when it lets go of
    // the last one.
    protocore::exec::lock::set_on_last_unlock(flush_pending);
    let subscriber = tracing_subscriber::registry().with(LogBridge);
    if tracing::subscriber::set_global_default(subscriber).is_err()
        && let Ok(logger) = get_logger(py, "protocore.native")
    {
        let _ = logger.call_method1(
            "warning",
            ("a tracing subscriber was already installed; native log records do not reach logging",),
        );
    }
}

/// `fut` as the code of a turn whose loop is `queue`: records written while
/// it is polled go to that queue, and what was buffered under a lock goes
/// after each poll.
pub(crate) fn scoped<F: Future>(queue: Arc<QueueCore>, fut: F) -> Scoped<F> {
    Scoped {
        queue,
        fut: Box::pin(fut),
    }
}

pub(crate) struct Scoped<F> {
    queue: Arc<QueueCore>,
    fut: Pin<Box<F>>,
}

impl<F: Future> Future for Scoped<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let queue = self.queue.clone();
        let previous = SINK.with(|s| s.replace(Some(queue)));
        let out = self.fut.as_mut().poll(cx);
        flush_pending();
        SINK.with(|s| *s.borrow_mut() = previous);
        out
    }
}

/// Records with an error as `exc_info`, for the bridge's tests (feature
/// `rt-testing`).
#[cfg(feature = "rt-testing")]
pub(crate) mod testing {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use protocore::ports::PortError;
    use pyo3::prelude::*;

    use crate::rt::host_error::port_error_from_py;

    /// `_log_under_foreign_lock(logger, own, wait_seconds, count=1) -> bool`: what the
    /// connection pool of `hyper` does to the loop's thread. A native thread
    /// takes a mutex that is not a native lock of the extension and, holding
    /// it, writes `count` WARNING records (`written under a foreign lock <i>`): with `own`, a record of the extension
    /// (target `protocore.native`, logger `logger`), otherwise one of a linked
    /// crate (target `hyper_util::client::legacy::pool`). This thread, the
    /// GIL held, waits up to `wait_seconds` for the same mutex. `True` when it
    /// got it - writing the record did not take the GIL - and `False` when the
    /// writer still held it, waiting for the GIL this thread holds. The writer
    /// is joined with the GIL released either way, and what it queued is
    /// delivered before the call returns.
    #[pyfunction]
    #[pyo3(signature = (logger, own, wait_seconds, count=1))]
    pub(crate) fn _log_under_foreign_lock(
        py: Python<'_>,
        logger: String,
        own: bool,
        wait_seconds: f64,
        count: usize,
    ) -> bool {
        // The foreign crate's mutex, as a flag the writer holds while it
        // writes: a LevelLock would be seen by `locks_held()` and never
        // reach the path under test, and what is under test is only whether
        // the writer gets to let go while this thread holds the GIL.
        let pool = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (taken_tx, taken_rx) = std::sync::mpsc::channel::<()>();
        let writer = {
            let pool = Arc::clone(&pool);
            std::thread::spawn(move || {
                pool.store(true, std::sync::atomic::Ordering::Release);
                let _ = taken_tx.send(());
                for index in 0..count {
                    if own {
                        tracing::warn!(
                            target: "protocore.native",
                            py_logger = logger.as_str(),
                            "written under a foreign lock {index}"
                        );
                    } else {
                        tracing::warn!(
                            target: "hyper_util::client::legacy::pool",
                            "pooling idle connection for (\"http\", 127.0.0.1:{index})"
                        );
                    }
                }
                pool.store(false, std::sync::atomic::Ordering::Release);
            })
        };
        let _ = py.detach(move || taken_rx.recv());
        let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds.max(0.0));
        let got = loop {
            if !pool.load(std::sync::atomic::Ordering::Acquire) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        let _ = py.detach(|| writer.join());
        super::drain_off_loop(py);
        got
    }

    /// `_log_from_native_thread(logger, msg)`: a WARNING record for `logger`
    /// written on a native thread that is joined before the call returns,
    /// with nothing delivered here: what reaches `logging` afterwards came
    /// through the queue of native threads' records and its drain.
    #[pyfunction]
    pub(crate) fn _log_from_native_thread(py: Python<'_>, logger: String, msg: String) {
        let writer = std::thread::spawn(move || {
            tracing::warn!(target: "protocore.native", py_logger = logger.as_str(), "{msg}");
        });
        let _ = py.detach(move || writer.join());
    }

    /// `_drain_scheduled() -> bool`: a drain of the records of native threads
    /// is queued on a loop and has not started.
    #[pyfunction]
    pub(crate) fn _drain_scheduled() -> bool {
        super::DRAIN_SCHEDULED.load(std::sync::atomic::Ordering::Acquire) != 0
    }

    /// `_log_under_native_lock(logger, msg)`: a WARNING record for `logger`
    /// written on this thread while it holds a native lock, and nothing
    /// written after it: the record may not be delivered under the lock,
    /// and is when the lock is let go.
    #[pyfunction]
    pub(crate) fn _log_under_native_lock(py: Python<'_>, logger: String, msg: String) {
        let lock = protocore::exec::lock::LevelLock::new(protocore::exec::lock::Level::Engine, ());
        py.detach(|| {
            lock.with(|()| {
                tracing::warn!(target: "protocore.native", py_logger = logger.as_str(), "{msg}");
            });
        });
    }

    /// `_log_exc_info(logger, msg, exc, native)`: a WARNING record for
    /// `logger` with `exc` as its `exc_info` - the host's exception itself,
    /// or with `native`, a native error of its class chain and message (no
    /// object of the host) - written on this thread, outside a turn.
    #[pyfunction]
    #[pyo3(signature = (logger, msg, exc, native=false))]
    pub(crate) fn _log_exc_info(
        py: Python<'_>,
        logger: &str,
        msg: &str,
        exc: &Bound<'_, PyAny>,
        native: bool,
    ) {
        let err = port_error_from_py(py, PyErr::from_value(exc.clone()));
        let err = if native {
            let raised = err.raised();
            PortError::exception(
                raised.classes().iter().map(|c| c.to_string()),
                raised.message().to_owned(),
            )
        } else {
            err
        };
        py.detach(|| {
            tracing::warn!(
                target: "protocore.native",
                py_logger = logger,
                exc_info = &err as &(dyn std::error::Error + 'static),
                "{msg}"
            );
        });
    }
}
