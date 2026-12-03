// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the stream area: the provider stream, its recovery and the compaction round.
//!
//! Every decision is the crate's; this side converts the Python objects it
//! is handed and registers the names the facade imports from the extension.

mod attempt;

pub(crate) use attempt::{PyRoundContext, PyStreamAttemptResult};
mod calibration;
mod compaction_names;
mod delta_bridge;
pub(crate) mod driven;
mod engine_methods;
mod partial_reply;
mod reasoning;
pub(crate) mod request_budget;
mod request_names;
mod resilience;
mod safety_band;
mod stream_cut;
mod tool_call_ids;
mod watchdog;

use pyo3::prelude::*;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    resilience::register(m)?;
    delta_bridge::register(m)?;
    request_budget::register(m)?;
    reasoning::register(m)?;
    engine_methods::register(m)?;
    attempt::register(m)?;
    watchdog::register(m)?;
    calibration::register(m)?;
    request_names::register(m)?;
    safety_band::register(m)?;
    compaction_names::register(m)?;
    tool_call_ids::register(m)?;
    partial_reply::register(m)?;
    stream_cut::register(m)?;
    Ok(())
}
