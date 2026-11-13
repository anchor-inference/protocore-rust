// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Python engine object of a turn in flight.
//!
//! A host policy is handed `turn.engine`: the engine object itself
//! (`ITurnState`, `contracts/turn_policy.py:110`), not a copy of it. The
//! crate's `TurnContext` carries the engine as the port trait, so the
//! binding keeps the object beside the drive: the turn registers
//! `weakref.ref(engine)` under its drive for as long as it runs, and a policy
//! consulted in that drive finds it by `CallCx::drive()`.

use pyo3::prelude::*;

use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::DriveId;

static TURNS: LevelLock<Vec<(DriveId, Py<PyAny>)>> = LevelLock::new(Level::Cell, Vec::new());

/// The turn of `drive` is in flight until this is dropped.
pub(crate) struct InFlight(DriveId);

/// Register `weak` (`weakref.ref(engine)`) as the engine of `drive`. The
/// turn hands over its own reference, so nothing here takes the GIL: the
/// drive runs on a worker of the runtime.
pub(crate) fn enter(drive: DriveId, weak: Py<PyAny>) -> InFlight {
    TURNS.with(|all| all.push((drive, weak)));
    InFlight(drive)
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let gone = TURNS.with(|all| {
            all.iter()
                .position(|(id, _)| *id == self.0)
                .map(|i| all.remove(i))
        });
        drop(gone);
    }
}

/// The engine object of the turn running in `drive`, if it is still alive.
pub(crate) fn engine_of<'py>(
    py: Python<'py>,
    drive: DriveId,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let weak = TURNS.with(|all| {
        all.iter()
            .find(|(id, _)| *id == drive)
            .map(|(_, weak)| weak.clone_ref(py))
    });
    match weak {
        Some(weak) => {
            let engine = weak.bind(py).call0()?;
            Ok((!engine.is_none()).then_some(engine))
        }
        None => Ok(None),
    }
}
