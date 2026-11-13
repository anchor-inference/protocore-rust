// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The one tokio runtime of the process, owned by the binding.
//!
//! The crate creates no runtime: a Rust host brings its own. The binding
//! builds one multi-threaded runtime lazily, at the first turn (not at
//! `import protocore`), and remembers the pid it was built in. A child of
//! `fork()` has none of the parent's worker threads, so a runtime seen under
//! another pid is forgotten (never dropped: dropping it would wait for
//! threads that do not exist) and a new one is built; `os.register_at_fork`
//! forgets it eagerly as well. A preloaded server that forks before its first
//! turn never builds one in the parent.
//!
//! The number of workers is a property of the process, not of a tenant, so it
//! is read from `PROTOCORE_TOKIO_WORKERS` and not from the runtime constants.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwapOption;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

/// The environment variable that sets the number of worker threads.
pub(crate) const WORKERS_ENV: &str = "PROTOCORE_TOKIO_WORKERS";
/// Workers when the variable is not set: this many, or fewer CPUs.
pub(crate) const DEFAULT_MAX_WORKERS: usize = 4;
/// Name of the runtime's threads.
const THREAD_NAME: &str = "protocore-rt";

struct Built {
    pid: u32,
    workers: usize,
    runtime: tokio::runtime::Runtime,
}

static RUNTIME: ArcSwapOption<Built> = ArcSwapOption::const_empty();
static BUILDS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static IS_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the current thread is one of the runtime's (workers and blocking
/// pool alike).
pub(crate) fn on_runtime_thread() -> bool {
    IS_WORKER.with(|w| w.get())
}

/// The number of workers `PROTOCORE_TOKIO_WORKERS` asks for, or the default.
pub(crate) fn configured_workers() -> Result<usize, String> {
    match std::env::var(WORKERS_ENV) {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<usize>() {
            Ok(n) if n > 0 => Ok(n),
            _ => Err(format!(
                "{WORKERS_ENV} must be a positive integer, got {raw:?}"
            )),
        },
        _ => {
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            Ok(cpus.min(DEFAULT_MAX_WORKERS))
        }
    }
}

fn build() -> PyResult<Arc<Built>> {
    let workers = configured_workers().map_err(PyValueError::new_err)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name(THREAD_NAME)
        .enable_time()
        .enable_io()
        .on_thread_start(|| IS_WORKER.with(|w| w.set(true)))
        .build()
        .map_err(|e| PyRuntimeError::new_err(format!("cannot build the tokio runtime: {e}")))?;
    BUILDS.fetch_add(1, Ordering::Relaxed);
    Ok(Arc::new(Built {
        pid: std::process::id(),
        workers,
        runtime,
    }))
}

fn current() -> PyResult<Arc<Built>> {
    let pid = std::process::id();
    loop {
        let seen = RUNTIME.load_full();
        if let Some(built) = &seen
            && built.pid == pid
        {
            return Ok(built.clone());
        }
        let fresh = build()?;
        let prev = RUNTIME.compare_and_swap(&seen, Some(fresh.clone()));
        let won = match (&*prev, &seen) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if won {
            if let Some(stale) = seen
                && stale.pid != pid
            {
                // Built in the parent: its threads are not in this process.
                std::mem::forget(stale);
            }
            return Ok(fresh);
        }
        // Another thread built one first; ours has never run a task.
        drop(fresh);
    }
}

/// Spawn `fut` on the runtime, building it first when needed.
/// The runtime's handle: what a thread that is not a worker enters to poll
/// a turn, and what spawns a turn's runner.
pub(crate) fn handle() -> PyResult<tokio::runtime::Handle> {
    Ok(current()?.runtime.handle().clone())
}

pub(crate) fn spawn<F>(fut: F) -> PyResult<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let built = current()?;
    if on_runtime_thread() {
        built.runtime.spawn(fut);
        return Ok(());
    }
    // Scheduled from the loop's thread, the spawn would wait on the
    // scheduler's mutexes; the relay thread makes it (see `handoff`).
    let handle = built.runtime.handle().clone();
    super::handoff::off_loop(Box::new(move || {
        handle.spawn(fut);
    }));
    Ok(())
}

/// Forget the runtime without dropping it: called in a child after `fork()`.
pub(crate) fn forget_after_fork() {
    if let Some(old) = RUNTIME.swap(None) {
        if old.pid != std::process::id() {
            std::mem::forget(old);
        } else {
            // Not a fork after all (called by hand): keep the runtime.
            RUNTIME.store(Some(old));
        }
    }
}

/// `(pid it was built in, workers)` of the live runtime, if any, and how many
/// runtimes this process has built.
pub(crate) fn info() -> (Option<(u32, usize)>, u64) {
    let built = RUNTIME.load();
    (
        built.as_ref().map(|b| (b.pid, b.workers)),
        BUILDS.load(Ordering::Relaxed),
    )
}

/// `_reset_runtime()`: what `os.register_at_fork(after_in_child=...)` calls.
#[pyfunction]
#[pyo3(name = "_reset_runtime")]
pub(crate) fn reset_runtime() {
    forget_after_fork();
    // The relay thread did not survive the fork either: start the child's
    // now, so that no step of its loop pays for making it.
    super::handoff::start();
}
