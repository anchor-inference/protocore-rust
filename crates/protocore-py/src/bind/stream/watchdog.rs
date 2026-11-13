// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_iter_with_idle_watchdog(source, ...)` (`query.py:6170`) over a host's
//! async iterator, and `_first_delta_budget(request, rc)` (`:6156`).
//!
//! Every decision is the crate's `IdleWatchdog`: the budget and window of
//! the next wait, the stall warning and the windows a delta moves, the text
//! of the idle error. The wait itself is the host loop's
//! `asyncio.wait_for(iterator.__anext__(), timeout=...)`, as in the
//! reference, so a loop that keeps virtual time jumps exactly where the
//! reference's does; the generator that does the waiting is a few lines of
//! Python glue that asks the native watchdog before and after each wait.

use pyo3::prelude::*;
use pyo3::types::PyDict;

use protocore::contracts::llm::{LLMRequest, ProviderDeltaKind};
use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::query::stream::{IdleWatchdog, first_delta_budget};

use crate::bind::leaves::facade_attr;
use crate::compat::convert::FromHost;
use crate::surface::namespace;

const QUERY: &str = "protocore.runtime.query";

const GENERATOR: &str = r#"
import asyncio


def build(Watchdog):
    async def _iter_with_idle_watchdog(
        source,
        *,
        idle_timeout,
        stall_threshold,
        reasoning_idle_timeout=None,
        first_delta_timeout=None,
    ):
        iterator = source.__aiter__()
        loop = asyncio.get_event_loop()
        dog = Watchdog(idle_timeout, stall_threshold, reasoning_idle_timeout, first_delta_timeout)
        while True:
            active, window = dog.budget()
            try:
                delta = await asyncio.wait_for(iterator.__anext__(), timeout=active)
            except StopAsyncIteration:
                return
            except TimeoutError as exc:
                raise dog.idle_error(active, window) from exc
            dog.observe(delta.kind, loop.time())
            yield delta

    _iter_with_idle_watchdog.__module__ = "protocore.runtime.query"
    _iter_with_idle_watchdog.__qualname__ = "_iter_with_idle_watchdog"
    return _iter_with_idle_watchdog
"#;

/// The crate's watchdog of one stream, for the generator's glue.
#[pyclass(name = "_IdleWatchdog", module = "protocore.runtime.query", frozen)]
struct PyIdleWatchdog {
    dog: LevelLock<IdleWatchdog>,
}

#[pymethods]
impl PyIdleWatchdog {
    #[new]
    fn new(
        idle_timeout: f64,
        stall_threshold: f64,
        reasoning_idle_timeout: Option<f64>,
        first_delta_timeout: Option<f64>,
    ) -> Self {
        Self {
            dog: LevelLock::new(
                Level::Cell,
                IdleWatchdog::with_budgets(
                    idle_timeout,
                    stall_threshold,
                    reasoning_idle_timeout,
                    first_delta_timeout,
                ),
            ),
        }
    }

    /// `(active_timeout, window)` of the next wait.
    fn budget(&self) -> (f64, &'static str) {
        self.dog.with(|d| d.budget())
    }

    /// A delta of `kind` came at the loop's `now`.
    fn observe(&self, kind: &Bound<'_, PyAny>, now: f64) -> PyResult<()> {
        let value: String = kind.getattr("value")?.extract()?;
        let kind = value.parse::<ProviderDeltaKind>().ok();
        let now = std::time::Duration::try_from_secs_f64(now.max(0.0)).unwrap_or_default();
        self.dog.with(|d| d.observe_kind(kind, now));
        // The stall and window warnings were written under the watchdog's
        // lock, so the bridge held them back; delivered now, before the
        // delta reaches the consumer, as the reference logs them.
        crate::log_bridge::flush_pending();
        Ok(())
    }

    /// `LLMStreamIdleError`, classified as a retryable timeout.
    fn idle_error<'py>(
        &self,
        py: Python<'py>,
        active: f64,
        window: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let message = self.dog.with(|d| d.idle_message(active, window));
        let error =
            facade_attr(py, "protocore.contracts.llm", "LLMStreamIdleError")?.call1((message,))?;
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "reason",
            facade_attr(py, "protocore.contracts.llm", "ProviderFailureReason")?
                .getattr("timeout")?,
        )?;
        kwargs.set_item("retryable", true)?;
        let verdict = facade_attr(py, "protocore.contracts.llm", "ProviderFailure")?
            .call((), Some(&kwargs))?;
        error.setattr("classified", verdict)?;
        Ok(error)
    }
}

/// `_first_delta_budget(request, rc)`.
#[pyfunction]
fn _first_delta_budget(request: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<Option<f64>> {
    let request = LLMRequest::from_host(request)?;
    let rc = protocore::contracts::runtime_constants::SharedLoopConstants::from_host(rc)?;
    Ok(first_delta_budget(&request, &rc))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, QUERY)?;
    ns.add_class::<PyIdleWatchdog>()?;
    ns.add_function(wrap_pyfunction!(_first_delta_budget, &ns)?)?;
    let source = std::ffi::CString::new(GENERATOR)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    let module = PyModule::from_code(
        py,
        &source,
        c"<protocore._rs: idle watchdog>",
        c"protocore._rs_idle_watchdog",
    )?;
    module.delattr("__file__")?;
    let generator = module
        .getattr("build")?
        .call1((ns.getattr("_IdleWatchdog")?,))?;
    namespace::publish(m, QUERY, "_iter_with_idle_watchdog", generator)?;
    Ok(())
}
