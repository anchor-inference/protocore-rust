// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.skills`: the index entry, the bundle, the payload of
//! an upsert and the reference to one file of a bundle. The error classes
//! stay the facade's Python classes; the two constants are published by the
//! types area's `constants` module.

use protocore::contracts::skills as core;
use pyo3::prelude::*;

use super::checked;
use super::typed;
use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.skills";

typed::store_hooks!(
    SkillIndexEntryHooks,
    PySkillIndexEntry,
    core::SkillIndexEntry,
    "SkillIndexEntry",
    []
);
typed::store_hooks!(
    SkillBundleHooks,
    PySkillBundle,
    core::SkillBundle,
    "SkillBundle",
    []
);
typed::store_hooks!(
    SkillUpsertInputHooks,
    PySkillUpsertInput,
    core::SkillUpsertInput,
    "SkillUpsertInput",
    []
);
typed::store_hooks!(
    SkillFileRefHooks,
    PySkillFileRef,
    core::SkillFileRef,
    "SkillFileRef",
    []
);

frozen_py_model!(
    PySkillIndexEntry,
    "SkillIndexEntry",
    "protocore.contracts.skills",
    core::SkillIndexEntry,
    interned = [],
    host = [],
    validate = checked,
    hooks = SkillIndexEntryHooks,
);
crate::model_class_meta!(PySkillIndexEntry, "SkillIndexEntry");
crate::model_pydantic_schema!(PySkillIndexEntry);

frozen_py_model!(
    PySkillBundle,
    "SkillBundle",
    "protocore.contracts.skills",
    core::SkillBundle,
    interned = [],
    host = [],
    validate = checked,
    hooks = SkillBundleHooks,
);
crate::model_class_meta!(PySkillBundle, "SkillBundle");
crate::model_pydantic_schema!(PySkillBundle);

frozen_py_model!(
    PySkillUpsertInput,
    "SkillUpsertInput",
    "protocore.contracts.skills",
    core::SkillUpsertInput,
    interned = [],
    host = [],
    validate = checked,
    hooks = SkillUpsertInputHooks,
);
crate::model_class_meta!(PySkillUpsertInput, "SkillUpsertInput");
crate::model_pydantic_schema!(PySkillUpsertInput);

frozen_py_model!(
    PySkillFileRef,
    "SkillFileRef",
    "protocore.contracts.skills",
    core::SkillFileRef,
    interned = [],
    host = [],
    validate = checked,
    hooks = SkillFileRefHooks,
);
crate::model_class_meta!(PySkillFileRef, "SkillFileRef");
crate::model_pydantic_schema!(PySkillFileRef);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PySkillIndexEntry>()?;
    ns.add_class::<PySkillBundle>()?;
    ns.add_class::<PySkillUpsertInput>()?;
    ns.add_class::<PySkillFileRef>()?;
    Ok(())
}
