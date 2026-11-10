// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the background
//! work a run left running, woken between assistant messages.
//!
//! `_background_wake_events` (`query.py:1548`) runs the wake check
//! (`_maybe_place_background_wakes`, `:1477`) at the top of every message
//! of the loop and after every tool round, and emits what it found.

use crate::ports::drive::CallCx;
use crate::runtime::query_engine::{QueryEngine, TurnError};

const AREA: &str = "resume";

/// `async for evt in _background_wake_events(engine): yield evt`
/// (`query.py:1548-1582`). Nothing to wake while the feature is off, the
/// run is not the root of its tree, or no pool is bound and the run
/// recorded no commands a pool was holding (the native state records none
/// until the area builds the pool).
pub async fn background_wake_events(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    if !engine.rc().background_tasks_enabled || engine.config().run_depth > 0 {
        return Ok(());
    }
    if cx.ports().background_pool.is_none() {
        return Ok(());
    }
    Err(TurnError::unbuilt(
        AREA,
        "_maybe_place_background_wakes with a background pool",
    ))
}
