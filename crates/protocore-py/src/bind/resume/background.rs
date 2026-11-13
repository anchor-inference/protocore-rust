// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The background wake check's names (`query.py:1447-1455`) and the
//! engine's once-per-run detach latch (`_background_detach_reported`).

use protocore::runtime::query::background::{
    BACKGROUND_DETACHED_NO_POOL, BACKGROUND_DETACHED_SESSION_NOT_REATTACHED,
    BACKGROUND_DETACHED_TASKS_NOT_READOPTED, BackgroundDetachReported,
};
use protocore::runtime::query_engine::QueryEngine;
use pyo3::prelude::*;

/// `engine._background_detach_reported`.
fn get_reported(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .slots()
        .with_unwitnessed(|r: &mut BackgroundDetachReported| r.0)
        .into_py_any(py)
}

fn set_reported(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: bool = value.extract()?;
    engine
        .slots()
        .with_unwitnessed(|r: &mut BackgroundDetachReported| r.0 = value);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, "protocore.runtime.query")?;
    ns.add("BACKGROUND_DETACHED_NO_POOL", BACKGROUND_DETACHED_NO_POOL)?;
    ns.add(
        "BACKGROUND_DETACHED_SESSION_NOT_REATTACHED",
        BACKGROUND_DETACHED_SESSION_NOT_REATTACHED,
    )?;
    ns.add(
        "BACKGROUND_DETACHED_TASKS_NOT_READOPTED",
        BACKGROUND_DETACHED_TASKS_NOT_READOPTED,
    )?;
    crate::engine::slot_attrs::register(
        m.py(),
        crate::engine::slot_attrs::SlotAttr {
            name: "_background_detach_reported",
            area: "resume",
            get: get_reported,
            set: set_reported,
            del: None,
        },
    )
}
