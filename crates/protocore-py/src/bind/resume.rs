// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the resume area: resuming a run: snapshots, interrupts, background work, skills and live control.
//!
//! Every decision is the crate's; this side converts the Python objects it
//! is handed and registers the names the facade imports from the extension.
//!
//! * [`skill_index`] - `protocore.runtime.skill_index`;
//! * [`rules_activation`] - `protocore.runtime.rules_activation`;
//! * [`live_control`] - `protocore.runtime.live_control`;
//! * [`engine_methods`] - the public methods of `QueryEngine` that belong to
//!   the area (`snapshot`, the live queue), a `#[pymethods]` block of its own
//!   on the engine object;
//! * [`history_marker`] - what the session store holds as the engine knows
//!   it (the persisted-history marker, its epoch, the session-state notice);
//! * [`interrupts`] - what the run is waiting for (`pending_interrupts`, the
//!   parks and releases);
//! * [`answer`] - `answer_pending`, the engine's and the module's;
//! * [`background`] - the wake check's names and the detach latch;
//! * [`catalog`] - `_ensure_run_skill_catalog` and `_run_catalogue_blocks`;
//! * [`entry`] - `resume(engine, snapshot, ...)` and the closing of a parked
//!   call it does.

use pyo3::prelude::*;

mod answer;
mod awaiting;
mod background;
mod catalog;
mod dataclass;
mod engine_methods;
mod entry;
mod history_marker;
mod interrupts;
mod live_control;
pub(crate) mod records;
mod round;
mod rules_activation;
mod skill_index;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    skill_index::register(m)?;
    rules_activation::register(m)?;
    live_control::register(m)?;
    engine_methods::register(m)?;
    history_marker::register(m)?;
    interrupts::register(m)?;
    answer::register(m)?;
    round::register(m)?;
    records::register(m.py())?;
    background::register(m)?;
    catalog::register(m)?;
    entry::register(m)?;
    Ok(())
}
