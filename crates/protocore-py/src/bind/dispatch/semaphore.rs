// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_dispatch_subagent_under_semaphore(engine, tool_call, semaphore,
//! budget, *, dispatch_order=None, dispatch_group=None)` of
//! `protocore.runtime.query` (`query.py:7287`).
//!
//! The semaphore is the caller's `asyncio.Semaphore`, so the body is a
//! coroutine of the extension's own Python helpers: hold the group's
//! width, then one tree slot from the budget (`budget.acquire()`, the
//! native `SubagentTreeBudget`), log the charge, drain the deferred
//! dispatch with that permit and release the slot on every way out. The
//! drain is the native `_drain_dispatch_tool_deferred`, looked up on the
//! facade module at the call as the reference reads its global.

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.runtime.query";

const CODE: &std::ffi::CStr = c"import logging

_logger = logging.getLogger('protocore.runtime.query')


async def _dispatch_subagent_under_semaphore(engine, tool_call, semaphore, budget, drain, dispatch_order, dispatch_group):
    async with semaphore:
        permit = await budget.acquire()
        _logger.warning(
            'DIAG query.subagent_tree_budget.charged run=%s tenant=%s group=%s '
            'order=%s capacity=%d charged=%d unlimited=%s',
            engine.config.run_id,
            engine.config.tenant_id,
            dispatch_group,
            dispatch_order,
            budget.capacity,
            budget.in_use,
            budget.unlimited,
        )
        try:
            return await drain(
                engine,
                tool_call,
                dispatch_order=dispatch_order,
                dispatch_group=dispatch_group,
                tree_permit=permit,
            )
        finally:
            await permit.release()
";

fn helper(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let module = super::dispatcher::helper_module(
            py,
            CODE,
            c"protocore._rs._dispatch_subagent_under_semaphore",
        )?;
        Ok(module
            .getattr("_dispatch_subagent_under_semaphore")?
            .unbind())
    })?;
    Ok(made.bind(py))
}

/// `_dispatch_subagent_under_semaphore(engine, tool_call, semaphore,
/// budget, *, dispatch_order=None, dispatch_group=None)`: a coroutine
/// answering `(events, outcome)` as the drain does.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, semaphore, budget, *, dispatch_order=None, dispatch_group=None))]
fn _dispatch_subagent_under_semaphore<'py>(
    engine: &Bound<'py, PyAny>,
    tool_call: &Bound<'py, PyAny>,
    semaphore: &Bound<'py, PyAny>,
    budget: &Bound<'py, PyAny>,
    dispatch_order: Option<Bound<'py, PyAny>>,
    dispatch_group: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let drain = facade_attr(py, MODULE, "_drain_dispatch_tool_deferred")?;
    let none = py.None().into_bound(py);
    helper(py)?.call1((
            engine,
            tool_call,
            semaphore,
            budget,
            drain,
            dispatch_order.unwrap_or_else(|| none.clone()),
            dispatch_group.unwrap_or(none),
    ))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_dispatch_subagent_under_semaphore, &ns)?,
    )?;
    Ok(())
}
