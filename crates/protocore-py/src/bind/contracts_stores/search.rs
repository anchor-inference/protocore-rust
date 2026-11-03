// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.search`: the document a search index takes and the
//! hit it answers with. `SearchError` stays the facade's Python class.

use protocore::contracts::search as core;
use pyo3::prelude::*;

use super::checked;
use super::typed;
use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.search";

typed::store_hooks!(
    IndexDocHooks,
    PyIndexDoc,
    core::IndexDoc,
    "IndexDoc",
    ["fields"]
);
typed::store_hooks!(HitHooks, PyHit, core::Hit, "Hit", ["fields"]);

frozen_py_model!(
    PyIndexDoc,
    "IndexDoc",
    "protocore.contracts.search",
    core::IndexDoc,
    interned = [],
    host = [],
    validate = checked,
    hooks = IndexDocHooks,
    mirror = ["fields"],
);
crate::model_class_meta!(PyIndexDoc, "IndexDoc");
crate::model_pydantic_schema!(PyIndexDoc);

frozen_py_model!(
    PyHit,
    "Hit",
    "protocore.contracts.search",
    core::Hit,
    interned = [],
    host = [],
    validate = checked,
    hooks = HitHooks,
    mirror = ["fields"],
);
crate::model_class_meta!(PyHit, "Hit");
crate::model_pydantic_schema!(PyHit);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyIndexDoc>()?;
    ns.add_class::<PyHit>()?;
    Ok(())
}
