// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.observability` under the model base, over the crate's
//! (`protocore::contracts::observability`).

use protocore::contracts::observability::{ManifestValue, RequestManifest};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.observability";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyManifestValue,
    "ManifestValue",
    "protocore.contracts.observability",
    ManifestValue,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyManifestValue, "ManifestValue");
crate::model_pydantic_schema!(PyManifestValue);

frozen_py_model!(
    PyRequestManifest,
    "RequestManifest",
    "protocore.contracts.observability",
    RequestManifest,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyRequestManifest, "RequestManifest");
crate::model_pydantic_schema!(PyRequestManifest);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyManifestValue>()?;
    ns.add_class::<PyRequestManifest>()?;
    Ok(())
}
