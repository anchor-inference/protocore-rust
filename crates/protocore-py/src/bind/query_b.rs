// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` (the second half of the
//! module's list) over the turn's own code in `protocore::runtime::query`.
//!
//! Each name is the function the turn calls, reached from Python: a counter
//! of the run's recovery state, an event a policy emits, a reading of the
//! run's history, a decision about a call. A function of the engine works
//! on the native engine behind the object (any other object is a
//! `TypeError`), except the few the pin documents as reading any object's
//! attributes, which read a foreign object as the pin reads it.

use pyo3::prelude::*;

mod awaited;
mod common;
mod counters;
mod driven;
mod events;
mod pure;
mod reads;
mod round;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    counters::register(m)?;
    events::register(m)?;
    pure::register(m)?;
    reads::register(m)?;
    round::register(m)?;
    awaited::register(m)?;
    Ok(())
}
