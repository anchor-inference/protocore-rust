// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of hooks, shell safety and ingress.

use pyo3::prelude::*;

mod ingress;
mod manager;
mod shell;

pub(crate) use manager::{around_next_to_host, registration_from_host};

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    shell::register(m)?;
    manager::register(m)?;
    ingress::register(m)?;
    Ok(())
}
