// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `engine.last_request_manifest` (`query_engine.py:4622`): the reference
//! to the last request the run manifested, a copy, read-only.

use protocore::runtime::query_engine::QueryEngine;
use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;

use crate::engine::slot_attrs::{self, SlotAttr};

fn get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    match engine.with_state_host(|s| s.last_request_manifest.clone()) {
        None => Ok(py.None()),
        Some(reference) => Ok(pythonize::pythonize(py, &reference)?.unbind()),
    }
}

/// A property without a setter, as in the reference.
fn set(_: &QueryEngine, _: &Bound<'_, PyAny>) -> PyResult<()> {
    Err(PyAttributeError::new_err(
        "property 'last_request_manifest' of 'QueryEngine' object has no setter",
    ))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    slot_attrs::register(
        m.py(),
        SlotAttr {
            name: "last_request_manifest",
            area: "stream",
            get,
            set,
            del: None,
        },
    )
}
