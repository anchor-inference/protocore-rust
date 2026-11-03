// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The host's clocks as the crate's [`Clock`] and [`Timer`].
//!
//! A test that patches `time.monotonic` or `time.time`, or a loop that keeps
//! virtual time, is seen by the turn only if the turn reads time from
//! Python. [`PyClock`] reads `time.monotonic()` / `time.time()` through the
//! trampoline (a sync call in the consuming task); [`PyLoopTimer`] reads
//! `loop.time()` the same way and sleeps on `loop.call_at`, which the loop's
//! thread arms without the consumer. Both are slower than the native clocks
//! and are used only where the host asks for them.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use protocore::exec::clock::{Clock, SystemClock, Timer};
use protocore::exec::lock::{Level, LevelLock};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyTuple};
use tokio::sync::oneshot;

use super::drive::{Drive, WATCHDOG};

fn read_f64(drive: &Drive, module: &'static str, func: &'static str) -> Option<f64> {
    drive
        .inline_blocking(
            move |py| Ok(py.import(module)?.getattr(func)?.call0()?.unbind()),
            |_py, v| {
                v.extract::<f64>()
                    .map_err(|e| super::host_error::port_error_from_py(v.py(), e))
            },
        )
        .ok()
}

/// `time.monotonic()` and `time.time()` read from Python.
pub(crate) struct PyClock {
    drive: Drive,
}

impl PyClock {
    pub(crate) fn new(drive: Drive) -> Self {
        Self { drive }
    }
}

impl Clock for PyClock {
    fn monotonic(&self) -> f64 {
        read_f64(&self.drive, "time", "monotonic").unwrap_or_else(|| SystemClock.monotonic())
    }

    fn time(&self) -> f64 {
        read_f64(&self.drive, "time", "time").unwrap_or_else(|| SystemClock.time())
    }
}

/// The host loop's time and timers.
pub(crate) struct PyLoopTimer {
    drive: Drive,
}

impl PyLoopTimer {
    pub(crate) fn new(drive: Drive) -> Self {
        Self { drive }
    }
}

impl Timer for PyLoopTimer {
    fn now(&self) -> Duration {
        let secs = self
            .drive
            .inline_blocking(
                |py| {
                    let asyncio = py.import("asyncio")?;
                    Ok(asyncio
                        .call_method0("get_running_loop")?
                        .call_method0("time")?
                        .unbind())
                },
                |_py, v| {
                    v.extract::<f64>()
                        .map_err(|e| super::host_error::port_error_from_py(v.py(), e))
                },
            )
            .unwrap_or(0.0);
        Duration::from_secs_f64(secs.max(0.0))
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'static, ()> {
        let drive = self.drive.clone();
        let (tx, rx) = oneshot::channel::<()>();
        let handle: Arc<LevelLock<Option<Py<PyAny>>>> = Arc::new(LevelLock::new(Level::Cell, None));
        let armed = handle.clone();
        let event_loop = drive.queue.event_loop_ref();
        drive.on_loop(move |py| {
            let Some(event_loop) = super::loop_queue::upgrade(py, &event_loop) else {
                return;
            };
            let tx = LevelLock::new(Level::Cell, Some(tx));
            let fire = PyCFunction::new_closure(
                py,
                Some(c"_timer_fired"),
                None,
                move |_a: &Bound<'_, PyTuple>, _k: Option<&Bound<'_, PyDict>>| {
                    if let Some(tx) = tx.with(Option::take) {
                        let _ = tx.send(());
                    }
                },
            );
            if let Ok(fire) = fire
                && let Ok(h) = event_loop.call_method1("call_at", (deadline.as_secs_f64(), fire))
            {
                armed.with(|slot| *slot = Some(h.unbind()));
            }
        });
        Box::pin(async move {
            let guard = CancelTimer {
                drive: drive.clone(),
                handle,
            };
            let mut rx = std::pin::pin!(rx);
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    () = tokio::time::sleep(WATCHDOG) => {
                        if drive.abandoned().is_some() {
                            break;
                        }
                    }
                }
            }
            drop(guard);
        })
    }
}

/// Cancels the loop's timer handle when the sleep is dropped (a no-op once
/// it fired).
struct CancelTimer {
    drive: Drive,
    handle: Arc<LevelLock<Option<Py<PyAny>>>>,
}

impl Drop for CancelTimer {
    fn drop(&mut self) {
        let handle = self.handle.clone();
        self.drive.on_loop(move |py| {
            if let Some(h) = handle.with(Option::take) {
                let _ = h.bind(py).call_method0("cancel");
            }
        });
    }
}
