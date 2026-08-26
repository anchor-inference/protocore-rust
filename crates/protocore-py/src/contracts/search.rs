// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::search::{Hit, IndexDoc};

use crate::compat::register_submodule;
use crate::frozen_py_model;

frozen_py_model!(PyIndexDoc, "IndexDoc", "protocore.contracts.search", IndexDoc);
frozen_py_model!(PyHit, "Hit", "protocore.contracts.search", Hit);

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "search", "protocore._native.contracts.search")?;
    m.add_class::<PyIndexDoc>()?;
    m.add_class::<PyHit>()?;
    Ok(())
}
