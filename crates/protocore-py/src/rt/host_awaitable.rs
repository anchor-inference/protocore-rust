// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A native coroutine as a Python awaitable.
//!
//! The coroutines of the reference (`answer_pending`, `replace_history`,
//! the coroutine helpers of `runtime.query`, `drive`) run their body in the
//! task that awaits them, like the turn generator does. The binding gives
//! them the same trampoline: a drive whose body returns a value, awaited
//! through a [`TurnNext`] in [`Mode::Await`]; inline calls into the host run
//! in the awaiting task, and its value is the value of the `await`. The
//! facade's `async def` wrapper is one line: `return await self._rs_x(...)`.

use pyo3::prelude::*;

use super::drive::TurnBody;
use super::turn_next::TurnNext;
use super::turn_stream::{Mode, TurnStream};

/// The awaitable of a native coroutine over `body`; nothing runs until it is
/// awaited.
pub(crate) fn host_awaitable(py: Python<'_>, body: Box<dyn TurnBody>) -> PyResult<Py<TurnNext>> {
    let stream = Bound::new(py, TurnStream::new(body))?;
    TurnNext::make(&stream, Mode::Await)
}
