// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_resolve_safety_band_value(engine)` (`query.py:13680`), on whatever the
//! caller hands as the engine: what it reads is `engine.config.rc` and
//! `engine.run_state.adaptive_safety_band`, as the reference reads them. The
//! native turn asks the crate's `resolve_safety_band_value` instead, over the
//! same band.

use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::bind::contracts_core::run_state::band_current;
use crate::surface::namespace;

const QUERY: &str = "protocore.runtime.query";

/// The run's band now; 0 with the kill-switch off, without a band, or when
/// `current()` raises an `Exception` (logged with its traceback).
#[pyfunction]
#[pyo3(name = "_resolve_safety_band_value")]
fn resolve_safety_band_value(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    let py = engine.py();
    let rc = engine.getattr("config")?.getattr("rc")?;
    if !rc.getattr("adaptive_safety_band_enabled")?.is_truthy()? {
        return Ok(0);
    }
    let band = engine
        .getattr("run_state")?
        .getattr("adaptive_safety_band")?;
    if band.is_none() {
        return Ok(0);
    }
    match band_current(&band) {
        Ok(current) => Ok(current.max(0)),
        Err(error) if error.is_instance_of::<PyException>(py) => {
            let kwargs = PyDict::new(py);
            kwargs.set_item("exc_info", error.into_value(py))?;
            py.import("logging")?
                .call_method1("getLogger", (QUERY,))?
                .call_method(
                    "warning",
                    ("adaptive_safety_band.current() raised — assuming band=0",),
                    Some(&kwargs),
                )?;
            Ok(0)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, QUERY)?;
    ns.add_function(wrap_pyfunction!(resolve_safety_band_value, &ns)?)?;
    Ok(())
}
