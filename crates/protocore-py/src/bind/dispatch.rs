// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the dispatch area: tool dispatch, permissions, preconditions, intent and outcomes.
//!
//! Every decision is the crate's; this side converts the Python objects it
//! is handed and registers the names the facade imports from the extension.

use pyo3::prelude::*;

mod child;
mod common;
mod delegation;
mod intent;
mod outcomes;
mod pairing;
mod permission;
mod post_init;
mod preconditions;
mod run_preconditions;
mod widen;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    widen::register(m)?;
    child::register(m)?;
    permission::register(m)?;
    outcomes::register(m)?;
    intent::register(m)?;
    preconditions::register(m)?;
    run_preconditions::register(m)?;
    delegation::register(m)?;
    pairing::register(m)?;
    Ok(())
}
