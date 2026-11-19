// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The query module's `async def`s over the bridge: a coroutine the host
//! awaits ([`awaitable`]) or an async generator of the events the crate's
//! function emits ([`events`], made a generator by [`GENERATORS`]). Either
//! is one drive of the crate's function, with a call context of the drive,
//! on the bridge's runtime; what it returns is made a Python value on the
//! loop's thread.

use futures::future::BoxFuture;
use protocore::ports::DriveScope;
use protocore::ports::drive::CallCx;
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use pyo3::prelude::*;
use pyo3::types::PyModule;

use crate::bind::leaves::events::turn_event_to_py;
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::turn_stream::TurnStream;

use super::common::MODULE;

/// How a drive's answer is made a Python value, on the loop's thread.
type MakeValue = Box<dyn FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send>;

/// What a drive returns, made a Python value on the loop's thread.
pub(super) struct Value(MakeValue);

impl Value {
    pub(super) fn new(
        make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
    ) -> Self {
        Self(Box::new(make))
    }

    /// `None`.
    pub(super) fn none() -> Self {
        Self::new(|py| Ok(py.None()))
    }
}

impl IntoPy for Value {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        (self.0)(py)
    }
}

/// The body of one drive: the crate's function over the engine and the
/// drive's call context.
pub(super) type Job =
    Box<dyn FnOnce(QueryEngine, CallCx) -> BoxFuture<'static, Result<Value, TurnError>> + Send>;

struct Driven {
    engine: QueryEngine,
    job: Job,
}

impl TurnBody for Driven {
    fn events(&self) -> EventToPy {
        turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let Driven { engine, job } = *self;
        Box::pin(async move {
            let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
            let cx = engine.call_cx(scope, drive.id());
            match job(engine, cx).await {
                Ok(value) => Ok(Some(Box::new(value) as Box<dyn IntoPy>)),
                Err(error) => Err(crate::engine::turn::failure(error)),
            }
        })
    }
}

/// The coroutine of `job`: awaited, it runs the drive and gives its value.
pub(super) fn awaitable(py: Python<'_>, engine: QueryEngine, job: Job) -> PyResult<Py<PyAny>> {
    Ok(host_awaitable(py, Box::new(Driven { engine, job }))?.into_any())
}

/// The stream of the events `job` emits; [`GENERATORS`] makes it an async
/// generator.
pub(super) fn events(py: Python<'_>, engine: QueryEngine, job: Job) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, TurnStream::new(Box::new(Driven { engine, job })))?.into_any())
}

/// The async generators of the area, each over the native stream its
/// opener returns: an `async for` over it, `aclose()` on it. An exception
/// `athrow()` raises at its `yield` is thrown in at the event the turn is
/// handing on (`TurnStream.throw`) when the reference's generator yields that
/// event from its own frame (`throws`), where the turn raises it as that
/// generator does; otherwise it leaves the generator, which closes the turn,
/// as it leaves a generator that yields what it iterates.
const GENERATORS: &str = r#"
def build(opener, name, throws):
    async def generator(*args, **kwargs):
        turn = opener(*args, **kwargs)
        try:
            step = turn.next()
            while True:
                try:
                    event = await step
                except StopAsyncIteration:
                    return
                try:
                    yield event
                except Exception as exc:
                    step = turn.throw(exc) if throws else None
                    if step is None:
                        raise
                else:
                    step = turn.next()
        finally:
            await turn.close()

    generator.__module__ = "protocore.runtime.query"
    generator.__name__ = generator.__qualname__ = name
    return generator
"#;

/// Publish the async generator `name` over the opener `opener` of the
/// query namespace `ns`; `throws`: an exception thrown in at its `yield`
/// goes to the turn ([`GENERATORS`]).
pub(super) fn publish_generator(
    m: &Bound<'_, PyModule>,
    ns: &Bound<'_, PyModule>,
    opener: &str,
    name: &str,
    throws: bool,
) -> PyResult<()> {
    let py = m.py();
    let source = std::ffi::CString::new(GENERATORS)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    let module = PyModule::from_code(
        py,
        &source,
        c"<protocore._rs: query generators>",
        c"protocore._rs_query_generators",
    )?;
    module.delattr("__file__")?;
    let generator = module
        .getattr("build")?
        .call1((ns.getattr(opener)?, name, throws))?;
    crate::surface::namespace::publish(m, MODULE, name, generator)
}
