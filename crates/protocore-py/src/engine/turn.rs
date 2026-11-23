// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The turn `engine.run(msg)` opens on the bridge: the crate's drive.
//!
//! The consumer's first `await turn.next()` admits the run on the loop's
//! thread, in the consumer's task (`QueryEngine::admit`: the continuation
//! check, the append, `turn_count += 1`, the per-turn reset), with the
//! crate's config made again from the Python object first, so what
//! `object.__setattr__` changed before the run is what the turn reads. Then
//! the drive runs on a worker of the binding's runtime and hands its events
//! to the consumer one at a time.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::future::BoxFuture;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use protocore::ports::DriveScope;
use protocore::ports::contract::{Message, TurnEvent};
use protocore::ports::drive::Delivery;
use protocore::runtime::query::RoundContext;
use protocore::runtime::query_engine::{Admitted, QueryEngine, TurnError};

use crate::bind::leaves::events::turn_event_to_py;
use crate::compat::convert::FromHost;
use crate::rt::drive::{AfterHost, Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::surface::unbuilt::UnbuiltError;

use super::convert::engine_config;
use super::core::QueryEngineCore;
use super::history::{Watch, look_failure};

pub(crate) struct EngineTurn {
    engine: QueryEngine,
    config: Py<PyAny>,
    /// `weakref.ref(engine)`: the object the config's host callables are
    /// called with.
    weak: Py<PyAny>,
    message: Option<Py<PyAny>>,
    admitted: Option<Admitted>,
    /// Whether the running loop keeps time of its own (`loop.time()` is not
    /// the monotonic clock), read at admission.
    virtual_loop: bool,
    /// `_query(engine)`: a turn its caller prepared, driven without
    /// admission, snapshots or `_current_turn_task`.
    prepared: bool,
    /// How the prepared turn's events reach the consumer: through the public
    /// delivery boundary (`_query`) or raw (`_query_raw`), fixed when the
    /// turn is opened.
    delivery: Delivery,
    /// `_stream_one_assistant_message(engine, context)`: the prepared drive
    /// is the loop of assistant messages for this context, not the turn.
    context: Option<RoundContext>,
    /// What `engine.history` watches, taken at admission: a look of the
    /// turn that cannot read a message ends the turn ([`until_look_fails`]).
    watch: Option<Arc<Watch>>,
}

impl EngineTurn {
    /// The Python engine the turn runs for, while it is alive.
    fn core<'py>(&self, py: Python<'py>) -> Option<Bound<'py, QueryEngineCore>> {
        let engine = self.weak.bind(py).call0().ok()?;
        engine.cast_into::<QueryEngineCore>().ok()
    }

    pub(crate) fn new(
        engine: QueryEngine,
        config: Py<PyAny>,
        weak: Py<PyAny>,
        message: Option<Py<PyAny>>,
    ) -> Self {
        Self {
            engine,
            config,
            weak,
            message,
            admitted: None,
            virtual_loop: false,
            prepared: false,
            delivery: Delivery::Projected,
            context: None,
            watch: None,
        }
    }

    /// The turn `_query(engine)` returns (`query.py:2249`): the per-turn
    /// reset is the caller's, made when `_query` is called.
    pub(crate) fn prepared(
        engine: QueryEngine,
        config: Py<PyAny>,
        weak: Py<PyAny>,
        delivery: Delivery,
    ) -> Self {
        Self {
            prepared: true,
            delivery,
            ..Self::new(engine, config, weak, None)
        }
    }

    /// The drive `_stream_one_assistant_message(engine, context)` iterates:
    /// the loop of assistant messages for `context`, its events raw.
    pub(crate) fn assistant_messages(
        engine: QueryEngine,
        config: Py<PyAny>,
        weak: Py<PyAny>,
        context: RoundContext,
    ) -> Self {
        Self {
            context: Some(context),
            ..Self::prepared(engine, config, weak, Delivery::Raw)
        }
    }
}

/// The crate's event as the facade's `TurnEvent`: the leaves area's native
/// model holding the event itself, no JSON on the way.
fn event_to_py(py: Python<'_>, event: TurnEvent) -> PyResult<Py<PyAny>> {
    turn_event_to_py(py, event)
}

/// `InvalidStateTransitionError(from_state, to_state)` of the facade.
fn invalid_transition(py: Python<'_>, from: String, to: String) -> PyErr {
    let made = py.import("protocore.runtime.loop_state").and_then(|m| {
        let state = m.getattr("LoopState")?;
        let from = state.call1((from,))?;
        let to = state.call1((to,))?;
        m.getattr("InvalidStateTransitionError")?.call1((from, to))
    });
    match made {
        Ok(err) => PyErr::from_value(err),
        Err(err) => err,
    }
}

/// Whether the running loop's `time()` is its own rather than the monotonic
/// clock: anything but `asyncio.BaseEventLoop.time` or a loop of `uvloop`.
/// The turn's waits (`asyncio.wait_for` in the reference) then read the
/// loop's time and arm the loop's timers.
pub(crate) fn keeps_virtual_time(py: Python<'_>) -> PyResult<bool> {
    let asyncio = py.import("asyncio")?;
    let running = asyncio.call_method0("get_running_loop")?;
    let class = running.get_type();
    let module: String = class.getattr("__module__")?.extract()?;
    if module == "uvloop" || module.starts_with("uvloop.") {
        return Ok(false);
    }
    let own = class.getattr("time")?;
    let base = asyncio.getattr("BaseEventLoop")?.getattr("time")?;
    Ok(!own.is(&base))
}

/// How a drive's error reaches the consumer.
/// The facade's `UnsupportedTurnDirectiveError(coordinate, directive)`.
pub(crate) fn unsupported_directive(
    py: Python<'_>,
    refused: &protocore::runtime::turn_policies::UnsupportedTurnDirectiveError,
) -> PyResult<PyErr> {
    use crate::compat::convert::{ToHost, facade_class};
    let class = facade_class(
        py,
        "protocore.runtime.turn_policies.UnsupportedTurnDirectiveError",
    )?;
    let directive = crate::compat::convert::enum_to_host(
        py,
        "protocore.contracts.turn_policy.TurnDirective",
        refused.directive.as_str(),
    )?;
    let error = class.call1((refused.coordinate.to_host(py)?, directive))?;
    Ok(PyErr::from_value(error))
}

pub(crate) fn failure(error: TurnError) -> TurnFailure {
    match error {
        TurnError::Cancelled => TurnFailure::Cancelled,
        TurnError::Closed => TurnFailure::Closed,
        TurnError::Port(e) => {
            let native = e.raised().native();
            if let Some(refused) = native
                .and_then(|n| {
                    n.downcast_ref::<protocore::runtime::turn_policies::UnsupportedTurnDirectiveError>()
                })
                .cloned()
            {
                // `UnsupportedTurnDirectiveError(coordinate, directive)` takes
                // the two, not a message.
                return TurnFailure::Raise(Box::new(move |py| {
                    unsupported_directive(py, &refused).unwrap_or_else(|err| err)
                }));
            }
            if let Some(masked) = native
                .and_then(|n| {
                    n.downcast_ref::<protocore::runtime::context::compaction::MaskedFormError>()
                })
                .cloned()
            {
                // A seed's masked form the model refuses, met by the turn's
                // compaction pass: `Message.model_validate`'s own error.
                return TurnFailure::Raise(Box::new(move |py| {
                    crate::bind::context::tiers::masked_form_raise(py, &masked)
                }));
            }
            TurnFailure::Port(e)
        }
        TurnError::Admission(e) => TurnFailure::Raise(Box::new(move |_py| admission_error(&e))),
        TurnError::InvalidTransition(e) => {
            let (from, to) = (
                e.from_state.as_str().to_string(),
                e.to_state.as_str().to_string(),
            );
            TurnFailure::Raise(Box::new(move |py| invalid_transition(py, from, to)))
        }
        TurnError::Unbuilt { area, what } => TurnFailure::Raise(Box::new(move |_py| {
            // Counted as a use of something not built, as a stand-in's use
            // is, even when nobody awaits the run that raised it.
            crate::surface::unbuilt::note_unbuilt_hit();
            UnbuiltError::new_err(format!(
                "{what} is not built yet: its native translation (area {area}) has not \
                 landed in this wheel"
            ))
        })),
        TurnError::Internal(text) => {
            TurnFailure::Raise(Box::new(move |_py| PyRuntimeError::new_err(text)))
        }
    }
}

/// The error `run()`'s admission raises: `ValueError`, but the `IndexError`
/// of a precondition index before the start of the entries.
fn admission_error(error: &protocore::runtime::query_engine::AdmissionError) -> PyErr {
    match error {
        protocore::runtime::query_engine::AdmissionError::PreconditionIndex => {
            pyo3::exceptions::PyIndexError::new_err(error.to_string())
        }
        _ => PyValueError::new_err(error.to_string()),
    }
}

/// Drive `turn` and end it the moment a look of its own could not read a
/// message of the history (`history::look_failure`): the read that look
/// came before went on with the message as it was, which is not what the
/// reference reads. The turn is cancelled at its next await, as a
/// cancellation of the consumer's task would cancel it, its events are
/// refused from then on, and it ends with the error, whatever it ended
/// with otherwise.
async fn until_look_fails(
    watch: Option<Arc<Watch>>,
    drive: &Drive,
    turn: impl std::future::Future<Output = Result<(), TurnError>>,
) -> DriveResult {
    let mut turn = std::pin::pin!(turn);
    let mut stopped: Option<String> = None;
    let ended = std::future::poll_fn(|cx| {
        let polled = turn.as_mut().poll(cx);
        if stopped.is_none()
            && polled.is_pending()
            && let Some(what) = watch.as_ref().and_then(|w| w.failure())
        {
            stopped = Some(what);
            drive.refuse_events.store(true, Ordering::Release);
            drive.cancel().request();
        }
        polled
    })
    .await;
    if let Some(what) = stopped.or_else(|| watch.as_ref().and_then(|w| w.failure())) {
        return Err(TurnFailure::Raise(Box::new(move |_py| look_failure(&what))));
    }
    match ended {
        Ok(()) => Ok(None),
        Err(error) => Err(failure(error)),
    }
}

impl EngineTurn {
    /// The loop's own clock when it keeps virtual time, tokio's otherwise.
    fn set_timer(&self, drive: &Drive) {
        if self.virtual_loop {
            self.engine
                .set_timer(Box::new(crate::rt::py_clock::PyLoopTimer::new(
                    drive.clone(),
                )));
        } else {
            self.engine
                .set_timer(Box::new(protocore::exec::clock::TokioTimer::new()));
        }
    }
}

impl TurnBody for EngineTurn {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        // The run starts here, as the reference's generator body does: an
        // admission that refuses is still a run of the native engine.
        crate::rt::counters::note_native_turn();
        let core = self.core(py);
        self.watch = core.as_ref().and_then(|core| core.get().history_watch());
        self.engine
            .set_config(engine_config(self.config.bind(py), &self.weak)?);
        // What the host changed in place in a message of the history is
        // what the run starts from: admission looks before it reads, and
        // a message that does not read as one refuses the run.
        let look = || core.as_ref().map_or(Ok(()), |core| core.get().look_now());
        if self.prepared {
            look()?;
            self.virtual_loop = keeps_virtual_time(py)?;
            return Ok(());
        }
        // The message the host passed is the one the history holds
        // (`self.history.append(initial_message)`): its allocation, with
        // the object remembered as the message's object, so
        // `engine.history[-1] is msg` and the provider's request hands that
        // object too.
        let message = match self.message.take() {
            Some(m) => Some(match core.as_ref() {
                Some(core) => match core.get().history_object(py)? {
                    Some(history) => history.borrow().message_of(m.bind(py))?,
                    None => Arc::new(Message::from_host(m.bind(py))?),
                },
                None => Arc::new(Message::from_host(m.bind(py))?),
            }),
            None => None,
        };
        look()?;
        let admitted = self
            .engine
            .admit_shared(message)
            .map_err(|e| admission_error(&e))?;
        self.admitted = Some(admitted);
        self.virtual_loop = keeps_virtual_time(py)?;
        Ok(())
    }

    fn events(&self) -> EventToPy {
        event_to_py
    }

    /// After code of the host: the turn's next native read of the history
    /// looks at the messages that code may have changed in place
    /// (`history::look`), so that read is what the reference's would be.
    fn after_host(&self, py: Python<'_>) -> Option<AfterHost> {
        let core = self.core(py)?;
        let watch = core.get().history_watch()?;
        let queues = core.get().queue_watch()?;
        Some(Box::new(move |_py| {
            watch.mark();
            queues.mark();
        }))
    }

    /// Before code of the host: the objects of the messages a write of the
    /// turn left out of the history (a compaction, a rewrite) are let go
    /// of, so that code finds them freed, as the reference's list dropped
    /// them (`EngineHistory::forget_dropped`). A read of the engine's state
    /// while the turn only appended.
    fn before_host(&self, py: Python<'_>) -> Option<crate::rt::drive::BeforeHost> {
        let weak = self.weak.clone_ref(py);
        Some(Box::new(move |py| {
            let Ok(engine) = weak.bind(py).call0() else {
                return;
            };
            if let Ok(core) = engine.cast::<QueryEngineCore>()
                && let Ok(Some(history)) = core.get().history_object(py)
            {
                // Nothing of the host to raise to here: what is not let go
                // of now is at the next place.
                let _ = history.borrow().forget_dropped(py);
            }
        }))
    }

    fn history_len(&self) -> usize {
        // The length only: no look at the messages for it.
        self.engine.history_len()
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let mut this = *self;
        Box::pin(async move {
            if this.prepared {
                this.set_timer(&drive);
                let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
                let cx = this
                    .engine
                    .call_cx(scope, drive.id())
                    .with_delivery(this.delivery);
                let _in_flight = crate::bind::policies::turn_engine::enter(drive.id(), this.weak);
                let engine = this.engine.clone();
                let turn: BoxFuture<'static, Result<(), TurnError>> = match this.context.take() {
                    Some(context) => Box::pin(protocore::runtime::query::drive_assistant_messages(
                        engine, cx, context,
                    )),
                    None => Box::pin(protocore::runtime::query::drive_prepared(engine, cx)),
                };
                return until_look_fails(this.watch.take(), &drive, turn).await;
            }
            let Some(admitted) = this.admitted.take() else {
                return Err(TurnFailure::Raise(Box::new(|_py| {
                    PyRuntimeError::new_err("the native turn was driven without admission")
                })));
            };
            this.set_timer(&drive);
            let scope: std::sync::Arc<dyn DriveScope> = drive.clone();
            let cx = this.engine.call_cx(scope, drive.id());
            let _in_flight = crate::bind::policies::turn_engine::enter(drive.id(), this.weak);
            let turn = this.engine.drive(cx, admitted);
            until_look_fails(this.watch.take(), &drive, turn).await
        })
    }
}
