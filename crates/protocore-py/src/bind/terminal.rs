// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the terminal area: how a turn ends: terminal finalize, forced terminal call, soft stop, long-file convergence, narration, candidate delivery and pending reads.
//!
//! Every decision is the crate's; this side converts the Python objects it
//! is handed and registers the names the facade imports from the extension.
//!
//! The module functions that take an `engine` take the native engine
//! (`QueryEngineCore`, the facade's `QueryEngine` and its subclasses) and
//! work on the crate engine behind it; any other object is a `TypeError`.
//! `forced_terminal.is_armed` / `request_mode`, which the pin documents as
//! taking any object, read a foreign object's attributes as the pin does.
//!
//! The engine's private attributes of these modules are slots over the
//! crate's state ([`slots`]).

use pyo3::prelude::*;

mod common;
mod delivery;
pub(crate) mod engine_gens;
mod forced;
mod longfile;
mod narration;
mod pending;
pub(crate) mod policies;
mod query;
mod slots;
mod soft_stop;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    narration::register(m)?;
    delivery::register(m)?;
    forced::register(m)?;
    pending::register(m)?;
    longfile::register(m)?;
    soft_stop::register(m)?;
    query::register(m)?;
    policies::register(m)?;
    slots::register_all(m.py())?;
    Ok(())
}
