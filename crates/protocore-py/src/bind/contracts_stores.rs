// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python objects of the store contracts: the models, dataclasses, constants
//! and functions of `protocore.contracts.{memory, workspace, background,
//! search, skills}` over the crate's data (`protocore::contracts`). The other
//! four modules of the area (`blob`, `session`, `todo`, `agent_dispatch`)
//! hold only exception classes, a Protocol and aliases, which the facade
//! copies from the pin as they are.

use protocore::contracts::memory::StoreModel;
use protocore::contracts::types::lax::document;
use pyo3::prelude::*;

mod background;
mod memory;
pub(crate) mod mutable;
mod search;
mod skills;
pub(crate) mod typed;
mod workspace;

/// The checks a model of the area runs after its fields are read: the
/// crate's own, which read the value's own dump as a document.
pub(crate) fn checked<T: StoreModel>(value: &T) -> Result<(), String> {
    document::validate::<T>(&value.to_value())
        .map(|_| ())
        .map_err(|error| error.to_string())
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    memory::register(m)?;
    workspace::register(m)?;
    background::register(m)?;
    search::register(m)?;
    skills::register(m)?;
    Ok(())
}
