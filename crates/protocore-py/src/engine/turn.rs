// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The turn `engine.run(msg)` opens on the bridge.
//!
//! The consumer's first `await turn.next()` admits it on the loop's thread,
//! in the consumer's task. The turn itself is the crate's; until its entry
//! point lands, admission refuses with `UnbuiltError`, so `run()` fails at
//! the first `__anext__` - before anything is admitted, and with
//! `_current_turn_task` left as it was - instead of pretending to drive.

use std::sync::Arc;

use futures::future::BoxFuture;
use pyo3::prelude::*;

use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::surface::unbuilt::UnbuiltError;

use super::core::EngineCell;

const RUN: &str = "protocore.runtime.query_engine.QueryEngine.run";

fn unbuilt() -> PyErr {
    UnbuiltError::new_err(format!(
        "{RUN} is not built yet: its native translation has not landed in this wheel"
    ))
}

pub(crate) struct EngineTurn {
    #[allow(dead_code, reason = "the crate's turn runs on it once it lands")]
    cell: Arc<EngineCell>,
    #[allow(dead_code, reason = "the crate's turn admits it once it lands")]
    message: Option<Py<PyAny>>,
}

impl EngineTurn {
    pub(crate) fn new(cell: Arc<EngineCell>, message: Option<Py<PyAny>>) -> Self {
        Self { cell, message }
    }
}

impl TurnBody for EngineTurn {
    fn admit(&mut self, _py: Python<'_>) -> PyResult<()> {
        Err(unbuilt())
    }

    fn events(&self) -> EventToPy {
        |_py, _ev| Err(unbuilt())
    }

    fn run(self: Box<Self>, _drive: Drive) -> BoxFuture<'static, DriveResult> {
        Box::pin(async { Err(TurnFailure::Raise(Box::new(|_py| unbuilt()))) })
    }
}
