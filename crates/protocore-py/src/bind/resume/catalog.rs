// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_ensure_run_skill_catalog(engine)` (`query.py:13291`) and
//! `_run_catalogue_blocks(engine)` (`:13277`) of the query module: the
//! crate's `runtime/query/skills.rs` on the bridge, each a coroutine that
//! returns the block.

use futures::future::BoxFuture;
use protocore::ports::DriveScope;
use protocore::runtime::query::skills::{ensure_run_skill_catalog, run_catalogue_blocks};
use protocore::runtime::query_engine::QueryEngine;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

use super::answer::failure;
use crate::engine::core::QueryEngineCore;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody};
use crate::rt::host_awaitable::host_awaitable;

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(PyRuntimeError::new_err(
        "the skill catalogue emits no events",
    ))
}

/// The block, made a Python `str` on the loop's thread.
struct Block(String);

impl IntoPy for Block {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        use pyo3::IntoPyObjectExt;
        self.0.into_py_any(py)
    }
}

/// Which of the two functions.
#[derive(Clone, Copy)]
enum Which {
    SkillCatalog,
    CatalogueBlocks,
}

struct Catalogue {
    engine: QueryEngine,
    which: Which,
}

impl TurnBody for Catalogue {
    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let this = *self;
        Box::pin(async move {
            let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
            let mut cx = this.engine.call_cx(scope, drive.id());
            let block = match this.which {
                Which::SkillCatalog => ensure_run_skill_catalog(&this.engine, &mut cx).await,
                Which::CatalogueBlocks => run_catalogue_blocks(&this.engine, &mut cx).await,
            };
            match block {
                Ok(block) => Ok(Some(Box::new(Block(block)) as Box<dyn IntoPy>)),
                Err(error) => Err(failure(error)),
            }
        })
    }
}

fn awaitable(engine: &Bound<'_, PyAny>, which: Which, name: &str) -> PyResult<Py<PyAny>> {
    let engine = engine.cast::<QueryEngineCore>()?;
    let native = engine.get().engine(name)?.clone();
    Ok(host_awaitable(
        engine.py(),
        Box::new(Catalogue {
            engine: native,
            which,
        }),
    )?
    .into_any())
}

/// `await _ensure_run_skill_catalog(engine)`.
#[pyfunction]
#[pyo3(name = "_ensure_run_skill_catalog")]
fn ensure_run_skill_catalog_py(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    awaitable(engine, Which::SkillCatalog, "_ensure_run_skill_catalog")
}

/// `await _run_catalogue_blocks(engine)`.
#[pyfunction]
#[pyo3(name = "_run_catalogue_blocks")]
fn run_catalogue_blocks_py(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    awaitable(engine, Which::CatalogueBlocks, "_run_catalogue_blocks")
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, "protocore.runtime.query")?;
    ns.add_function(wrap_pyfunction!(ensure_run_skill_catalog_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_catalogue_blocks_py, &ns)?)?;
    Ok(())
}
