// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The bridge between the native turn and the host's asyncio loop.
//!
//! * [`runtime`] - the process's tokio runtime (`PROTOCORE_TOKIO_WORKERS`),
//!   rebuilt after `fork()`;
//! * [`loop_queue`] - jobs for the host's loop, woken by one `write(2)`
//!   without the GIL;
//! * [`drive`] - one drive of a turn: the binding's `DriveScope`, the
//!   requests the turn makes of its consumer, calls into the host
//!   ([`host_call`]);
//! * [`turn_stream`] and [`turn_next`] - the consumer's side: the trampoline
//!   that runs the turn's inline calls in the consumer's own task;
//!   [`host_awaitable`] - the same for a native coroutine;
//! * [`host_error`] - exceptions across the turn; [`py_clock`] - the host's
//!   clocks as the crate's; [`gil`] - `py_enter`, the one way to the GIL;
//! * the log bridge (`crate::log_bridge`) - `tracing` to `logging`;
//! * [`callable`] - a callable of the host as the crate's `Arc<dyn Fn>`
//!   primitives, and async generators across the bridge both ways;
//! * [`spin`] - the short spin each side of a drive's handshake makes
//!   before it sleeps (`PROTOCORE_RT_SPIN_US`);
//! * [`counters`] - the process counters of the native turn the gate reads
//!   (`protocore._rs.runtime_info()`);
//! * `testing` - a scripted turn for the bridge's own tests (feature
//!   `rt-testing`).
//!
//! Everything is published in `protocore._rs.native`, which the package
//! `protocore.native` reads, except the counters, which are
//! `protocore._rs.runtime_info()`.

// Until the engine drives turns through the bridge, the scripted test turn
// (feature `rt-testing`) is the only user of the drive's host calls, the
// clocks and the host awaitable; a build without it carries them unused.
#![cfg_attr(
    not(feature = "rt-testing"),
    allow(dead_code, reason = "the engine's turns use the drive once they land")
)]

use std::sync::atomic::Ordering;

use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::surface::namespace::{module, publish};

pub(crate) mod callable;
pub(crate) mod counters;
pub(crate) mod depth;
pub(crate) mod drive;
pub(crate) mod gil;
pub(crate) mod handoff;
pub(crate) mod host_awaitable;
pub(crate) mod host_call;
pub(crate) mod host_error;
pub(crate) mod loop_queue;
pub(crate) mod panic;
pub(crate) mod profile;
pub(crate) mod py_clock;
pub(crate) mod pyobj;
pub(crate) mod runtime;
pub(crate) mod snapshot_py;
pub(crate) mod spin;
pub(crate) mod sync_cell;
#[cfg(feature = "rt-testing")]
pub(crate) mod testing;
pub(crate) mod turn_next;
pub(crate) mod turn_stream;
pub(crate) mod turn_task;

/// The package module the bridge publishes into.
const NAMESPACE: &str = "protocore.native";

/// What the bridge has done in this process: the runtime, the turns, the
/// wake-ups of loops and how many times a runtime thread took the GIL.
#[pyfunction]
fn runtime_info(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let info = PyDict::new(py);
    let (built, builds) = runtime::info();
    info.set_item("pid", std::process::id())?;
    info.set_item("runtime_pid", built.map(|b| b.0))?;
    info.set_item("workers", built.map(|b| b.1))?;
    info.set_item("runtimes_built", builds)?;
    info.set_item("gc_hook_installed", crate::gc::hook_installed(py)?)?;
    info.set_item("configured_workers", runtime::configured_workers().ok())?;
    info.set_item(
        "turns_started",
        drive::TURNS_STARTED.load(Ordering::Relaxed),
    )?;
    info.set_item(
        "turns_finished",
        drive::TURNS_FINISHED.load(Ordering::Relaxed),
    )?;
    #[cfg(feature = "count-gil")]
    info.set_item("worker_gil_entries", gil::worker_entries())?;
    let s = &loop_queue::STATS;
    info.set_item("loop_queues", s.queues.load(Ordering::Relaxed))?;
    info.set_item("loop_jobs", s.jobs.load(Ordering::Relaxed))?;
    info.set_item("loop_pumps", s.pumps.load(Ordering::Relaxed))?;
    info.set_item("eventfd_wakeups", s.eventfd_wakeups.load(Ordering::Relaxed))?;
    info.set_item("socket_wakeups", s.socket_wakeups.load(Ordering::Relaxed))?;
    info.set_item(
        "threadsafe_wakeups",
        s.threadsafe_wakeups.load(Ordering::Relaxed),
    )?;
    info.set_item(
        "spin_us",
        u64::try_from(spin::budget().as_micros()).unwrap_or(u64::MAX),
    )?;
    info.set_item("spin_hits", spin::STATS.hits.load(Ordering::Relaxed))?;
    info.set_item("spin_misses", spin::STATS.misses.load(Ordering::Relaxed))?;
    info.set_item("yields", spin::STATS.yields.load(Ordering::Relaxed))?;
    info.set_item("slow_yields", spin::STATS.slow_yields.load(Ordering::Relaxed))?;
    info.set_item("max_yield_us", spin::STATS.max_yield_us.load(Ordering::Relaxed))?;
    info.set_item("inline_max_history", turn_task::inline_max_history())?;
    info.set_item(
        "inline_turns",
        turn_task::INLINE_TURNS.load(Ordering::Relaxed),
    )?;
    info.set_item(
        "remote_turns",
        turn_task::REMOTE_TURNS.load(Ordering::Relaxed),
    )?;
    info.set_item(
        "inline_polls",
        turn_task::INLINE_POLLS.load(Ordering::Relaxed),
    )?;
    info.set_item(
        "runner_polls",
        turn_task::RUNNER_POLLS.load(Ordering::Relaxed),
    )?;

    Ok(info)
}

/// The queue of `event_loop` (made on first use): how the bridge wakes it.
#[pyfunction]
fn _loop_wakeup(py: Python<'_>, event_loop: &Bound<'_, PyAny>) -> PyResult<&'static str> {
    let core = loop_queue::queue_for(py, event_loop)?;
    Ok(core.wakeup_kind())
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    counters::register(m)?;
    // The collector's passes over native objects agree within a collection.
    crate::gc::install(m)?;
    let ns = module(m, NAMESPACE)?;
    ns.add_class::<turn_stream::TurnStream>()?;
    ns.add_class::<turn_next::TurnNext>()?;
    ns.add_class::<loop_queue::LoopQueue>()?;
    #[cfg(feature = "rt-testing")]
    {
        ns.add_class::<testing::TestTurn>()?;
        ns.add_class::<testing::TestState>()?;
        ns.add_class::<testing::TraversePanics>()?;
        ns.add_class::<testing::GcRaceProbe>()?;
        ns.add_class::<testing::GcLockHoldProbe>()?;
        ns.add_function(wrap_pyfunction!(testing::_traverse_panics, &ns)?)?;
        ns.add_function(wrap_pyfunction!(testing::_gc_arc_reuse_answer, &ns)?)?;
        ns.add_function(wrap_pyfunction!(handoff::_hold_wake_relay, &ns)?)?;
        ns.add_function(wrap_pyfunction!(drive::_bridge_state, &ns)?)?;
        ns.add_function(wrap_pyfunction!(handoff::_arm_wake_relay, &ns)?)?;
        ns.add_function(wrap_pyfunction!(handoff::_armed_job_ran_in, &ns)?)?;
        ns.add_function(wrap_pyfunction!(testing::_settle_before_pop, &ns)?)?;
        ns.add_function(wrap_pyfunction!(testing::_panic, &ns)?)?;
        ns.add_function(wrap_pyfunction!(testing::_inline_max_history, &ns)?)?;
        ns.add_function(wrap_pyfunction!(testing::_py_enters, &ns)?)?;
        ns.add_function(wrap_pyfunction!(testing::_enter_from_a_worker, &ns)?)?;
        ns.add_function(wrap_pyfunction!(host_error::testing::_read_llm_error, &ns)?)?;
        ns.add_function(wrap_pyfunction!(
            crate::log_bridge::testing::_log_exc_info,
            &ns
        )?)?;
        ns.add_function(wrap_pyfunction!(
            crate::log_bridge::testing::_log_under_foreign_lock,
            &ns
        )?)?;
        ns.add_function(wrap_pyfunction!(
            crate::log_bridge::testing::_log_from_native_thread,
            &ns
        )?)?;
        ns.add_function(wrap_pyfunction!(
            crate::log_bridge::testing::_log_under_native_lock,
            &ns
        )?)?;
        ns.add_function(wrap_pyfunction!(
            crate::log_bridge::testing::_drain_scheduled,
            &ns
        )?)?;
        ns.add_function(wrap_pyfunction!(callable::testing::_bridge_call, &ns)?)?;
        ns.add_function(wrap_pyfunction!(callable::testing::_bridge_call_here, &ns)?)?;
        ns.add_function(wrap_pyfunction!(
            callable::testing::_bridge_event_source,
            &ns
        )?)?;
        ns.add_function(wrap_pyfunction!(
            callable::testing::_bridge_native_events,
            &ns
        )?)?;
        ns.add_function(wrap_pyfunction!(
            callable::testing::_bridge_native_progress,
            &ns
        )?)?;
    }
    publish(
        m,
        NAMESPACE,
        "HostLoopClosed",
        py.get_type::<host_error::HostLoopClosed>(),
    )?;
    publish(
        m,
        NAMESPACE,
        "DriveClosed",
        py.get_type::<host_error::DriveClosed>(),
    )?;
    ns.add_function(wrap_pyfunction!(runtime_info, &ns)?)?;
    ns.add_function(wrap_pyfunction!(runtime::reset_runtime, &ns)?)?;
    ns.add_function(wrap_pyfunction!(
        crate::log_bridge::log_levels_changed,
        &ns
    )?)?;
    ns.add_function(wrap_pyfunction!(_loop_wakeup, &ns)?)?;
    profile::register(&ns)?;
    // A child of fork() has none of the runtime's threads.
    if let Ok(os) = py.import("os")
        && os.hasattr("register_at_fork")?
    {
        let kwargs = PyDict::new(py);
        kwargs.set_item("after_in_child", ns.getattr("_reset_runtime")?)?;
        os.getattr("register_at_fork")?.call((), Some(&kwargs))?;
    }
    // Runs late (atexit is last-in, first-out): after the host's own hooks.
    ns.add_function(wrap_pyfunction!(gil::shutdown, &ns)?)?;
    py.import("atexit")?
        .getattr("register")?
        .call1((ns.getattr("_shutdown")?,))?;
    handoff::start();
    crate::log_bridge::install(py);
    Ok(())
}
