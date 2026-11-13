// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Names of `protocore.runtime.query` over the turn's compaction rounds
//! (`query::compaction_round`): the proactive suspension and its gate
//! (`_suspend_proactive_compaction`, `query.py:2757`;
//! `_proactive_llm_tiers_allowed`, `:2784`), one compaction attempt as an
//! async generator (`_run_compaction`, `:2856`) and the exact count near
//! the trigger (`_calibrate_near_compaction_trigger`, `:5885`).

use pyo3::prelude::*;

use protocore::runtime::query::compaction_round;

use crate::bind::terminal::engine_gens;
use crate::engine::view::native_engine;
use crate::surface::namespace;

const QUERY: &str = "protocore.runtime.query";

/// `_suspend_proactive_compaction(engine)`.
#[pyfunction]
fn _suspend_proactive_compaction(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    compaction_round::suspend_proactive_compaction(&native_engine(engine)?);
    Ok(())
}

/// `_proactive_llm_tiers_allowed(engine)`.
#[pyfunction]
fn _proactive_llm_tiers_allowed(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(compaction_round::proactive_llm_tiers_allowed(
        &native_engine(engine)?,
    ))
}

/// `async for evt in _run_compaction(engine, *, force=False,
/// reason="routine", protect_tail_from_index=None)`.
#[pyfunction]
#[pyo3(signature = (engine, *, force = false, reason = String::from("routine"), protect_tail_from_index = None))]
fn _run_compaction(
    engine: &Bound<'_, PyAny>,
    force: bool,
    reason: String,
    protect_tail_from_index: Option<i64>,
) -> PyResult<Py<PyAny>> {
    // The host's manager seams are settled here as when a turn opens.
    engine
        .cast::<crate::engine::core::QueryEngineCore>()?
        .get()
        .refuse_replaced_manager_methods(engine.py())?;
    let native = native_engine(engine)?;
    engine_gens::events(
        engine,
        native,
        Box::new(move |engine, mut cx| {
            Box::pin(async move {
                compaction_round::run_compaction_protecting(
                    &engine,
                    &mut cx,
                    force,
                    &reason,
                    protect_tail_from_index,
                )
                .await
                .map(|()| None)
            })
        }),
    )
}

/// `async _calibrate_near_compaction_trigger(engine)`, on the turn's
/// estimate of the history as it stands.
#[pyfunction]
fn _calibrate_near_compaction_trigger(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    engine_gens::awaitable(
        engine,
        native,
        Box::new(|engine, mut cx| {
            Box::pin(async move {
                let estimate = engine.estimate_history(&engine.history());
                compaction_round::calibrate_near_compaction_trigger(&engine, &mut cx, &estimate)
                    .await
                    .map(|_| None)
            })
        }),
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, QUERY)?;
    ns.add_function(wrap_pyfunction!(_suspend_proactive_compaction, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_proactive_llm_tiers_allowed, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_run_compaction, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_calibrate_near_compaction_trigger, &ns)?)?;
    Ok(())
}
