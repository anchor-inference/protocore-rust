// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The coroutines and async generators of `protocore.runtime.query` that
//! work on the native engine, as the host calls them: the crate's work runs
//! as a drive of its own, what it yields goes through the drive to the
//! host, and the generator hands each event on as it arrives (a value the
//! pin's generator yields last, the long-file driver's sentinel, after
//! them).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use futures::future::BoxFuture;
use protocore::ports::DriveScope;
use protocore::ports::drive::CallCx;
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::turn_stream::TurnStream;
use crate::surface::unbuilt::{UnbuiltError, note_unbuilt_hit};

/// The crate's work over the engine and a call context of the drive; what
/// it returns is the value of the coroutine (`None` for none), or the last
/// item of the generator.
pub(crate) type Work = Box<
    dyn FnOnce(QueryEngine, CallCx) -> BoxFuture<'static, Result<Option<bool>, TurnError>>
        + Send
        + Sync,
>;

/// What runs on the loop's thread once the generator's drive ended,
/// however it ended: the host's objects take what the work left.
pub(crate) type After = Box<dyn FnOnce(Python<'_>) -> PyResult<()> + Send + Sync>;

/// What runs on the loop's thread after each event the generator hands
/// on, before its consumer has it: the host's objects take what the work
/// wrote so far.
pub(crate) type EachEvent = Arc<dyn Fn(Python<'_>) -> PyResult<()> + Send + Sync>;

const NO_VALUE: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;

fn failure_of(error: TurnError) -> TurnFailure {
    match error {
        TurnError::Port(err) => TurnFailure::Port(err),
        TurnError::Cancelled => TurnFailure::Cancelled,
        TurnError::Closed => TurnFailure::Closed,
        TurnError::Unbuilt { area, what } => TurnFailure::Raise(Box::new(move |_py| {
            note_unbuilt_hit();
            UnbuiltError::new_err(format!(
                "{what} is not built yet: its native translation (area {area}) has not landed \
                 in this wheel"
            ))
        })),
        other => {
            let message = other.to_string();
            TurnFailure::Raise(Box::new(move |_py| {
                pyo3::exceptions::PyRuntimeError::new_err(message)
            }))
        }
    }
}

/// A `bool` handed to the awaiting host.
struct Flag(bool);

impl IntoPy for Flag {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(pyo3::types::PyBool::new(py, self.0)
            .to_owned()
            .into_any()
            .unbind())
    }
}

struct EngineWork {
    engine: QueryEngine,
    /// A weak reference to the engine object: a calibration the work
    /// learned reaches its `config` before the work's end reaches the host,
    /// as a turn's does when it leaves its drive.
    owner: Py<PyAny>,
    work: Option<Work>,
    /// Where a generator's last value is left for the generator to yield.
    value: Option<Arc<AtomicU8>>,
}

impl TurnBody for EngineWork {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let EngineWork {
            engine,
            owner,
            work,
            value,
        } = *self;
        Box::pin(async move {
            let scope: Arc<dyn DriveScope> = drive.clone();
            let cx = engine.call_cx(scope, drive.id());
            let work = work.expect("an engine's work runs once");
            let before = engine.rc().token_estimate_calibration;
            let outcome = work(engine.clone(), cx).await;
            let after = engine.rc().token_estimate_calibration;
            if after != before {
                drive.on_loop(move |py| {
                    crate::engine::host::report_calibration(
                        crate::engine::host::write_calibration(py, &owner, after),
                    );
                });
            }
            match outcome {
                Ok(result) => {
                    if let Some(cell) = value {
                        let code = match result {
                            None => NO_VALUE,
                            Some(false) => FALSE,
                            Some(true) => TRUE,
                        };
                        cell.store(code, Ordering::Release);
                        return Ok(None);
                    }
                    Ok(result.map(|flag| Box::new(Flag(flag)) as Box<dyn IntoPy>))
                }
                Err(error) => Err(failure_of(error)),
            }
        })
    }
}

/// `async for item in gen(...)`: the drive's events, then its value when it
/// left one.
fn generator(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _engine_work_events(opener):\n    turn = opener()\n    try:\n        while True:\n            try:\n                event = await turn.next()\n            except StopAsyncIteration:\n                break\n            opener.each_event()\n            yield event\n    finally:\n        try:\n            await turn.close()\n        finally:\n            opener.finish()\n    if opener.has_value():\n        yield opener.value()\n";
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, code, &file, c"protocore._rs._engine_work_events")?;
        Ok(module.getattr("_engine_work_events")?.unbind())
    })?;
    Ok(made.bind(py))
}

/// Opens the drive at the generator's first step and keeps its last value.
#[pyclass]
struct Opener {
    engine: QueryEngine,
    owner: Py<PyAny>,
    work: Option<Work>,
    value: Arc<AtomicU8>,
    after: Option<After>,
    each_event: Option<EachEvent>,
}

crate::gc::gc_class!(Opener { traverse: [owner] });

#[pymethods]
impl Opener {
    fn each_event(&self, py: Python<'_>) -> PyResult<()> {
        match &self.each_event {
            Some(each) => each(py),
            None => Ok(()),
        }
    }

    fn finish(&mut self, py: Python<'_>) -> PyResult<()> {
        match self.after.take() {
            Some(after) => after(py),
            None => Ok(()),
        }
    }

    fn __call__(&mut self, py: Python<'_>) -> PyResult<Py<TurnStream>> {
        let work = self.work.take();
        Py::new(
            py,
            TurnStream::new(Box::new(EngineWork {
                engine: self.engine.clone(),
                owner: self.owner.clone_ref(py),
                work,
                value: Some(self.value.clone()),
            })),
        )
    }

    fn has_value(&self) -> bool {
        self.value.load(Ordering::Acquire) != NO_VALUE
    }

    fn value(&self) -> bool {
        self.value.load(Ordering::Acquire) == TRUE
    }
}

/// `weakref.ref(owner)`.
fn weak(owner: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    Ok(owner
        .py()
        .import("weakref")?
        .getattr("ref")?
        .call1((owner,))?
        .unbind())
}

/// The async generator of `work`: its events, then its value when it
/// returns one.
pub(crate) fn events(
    owner: &Bound<'_, PyAny>,
    engine: QueryEngine,
    work: Work,
) -> PyResult<Py<PyAny>> {
    events_then(owner, engine, work, None)
}

/// [`events`], and `after` once the drive ended, however it ended.
pub(crate) fn events_then(
    owner: &Bound<'_, PyAny>,
    engine: QueryEngine,
    work: Work,
    after: Option<After>,
) -> PyResult<Py<PyAny>> {
    events_reporting(owner, engine, work, after, None)
}

/// [`events_then`], and `each_event` before each event reaches the
/// consumer.
pub(crate) fn events_reporting(
    owner: &Bound<'_, PyAny>,
    engine: QueryEngine,
    work: Work,
    after: Option<After>,
    each_event: Option<EachEvent>,
) -> PyResult<Py<PyAny>> {
    let py = owner.py();
    let opener = Py::new(
        py,
        Opener {
            engine,
            owner: weak(owner)?,
            work: Some(work),
            value: Arc::new(AtomicU8::new(NO_VALUE)),
            after,
            each_event,
        },
    )?;
    Ok(generator(py)?.call1((opener,))?.unbind())
}

/// The coroutine of `work`: its value (`None` for none). Events it yields
/// are not expected; one would be refused as a coroutine's yield is.
pub(crate) fn awaitable(
    owner: &Bound<'_, PyAny>,
    engine: QueryEngine,
    work: Work,
) -> PyResult<Py<PyAny>> {
    Ok(crate::rt::host_awaitable::host_awaitable(
        owner.py(),
        Box::new(EngineWork {
            engine,
            owner: weak(owner)?,
            work: Some(work),
            value: None,
        }),
    )?
    .into_any())
}
