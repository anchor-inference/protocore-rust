// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The consumer's side of a drive: `TurnStream`, stepped by `TurnNext`.
//!
//! In the reference `QueryEngine.run` is an async generator: its body runs in
//! the task that iterates it, so a tool, a hook or a store the body awaits
//! runs in that task, with its context, and `asyncio.current_task()` there is
//! the consumer's. The native turn keeps that: the consumer awaits
//! `turn.next()` (a [`super::turn_next::TurnNext`]), and while it waits it
//! takes the turn's requests and runs them itself - it makes the host's
//! coroutine and steps it, yielding out whatever the coroutine yields, so the
//! consumer's task waits on the host's own futures. Cancelling that task
//! throws into the host's coroutine; the host's `except`/`finally` run before
//! the turn takes another step.
//!
//! When the consumer waits on the native turn itself (no host code being
//! stepped), a cancellation is a request on the drive's one-shot signal: the
//! turn's next cancellable await fails, the turn runs only its `finally`
//! part and emits nothing more, and the consumer then gets the very
//! `CancelledError` object it was cancelled with.
//!
//! Lockstep: an event is handed out as the value of `turn.next()`, and the
//! turn stays at its `emit` until the consumer asks for the next one; there
//! is no prefetch.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::handoff;
use pyo3::exceptions::{PyRuntimeError, PyStopAsyncIteration, PyStopIteration};
use pyo3::panic::PanicException;
use pyo3::prelude::*;

use super::drive::{
    CallCtl, Drive, DriveResult, FinishCall, Request, TurnBody, TurnFailure, attach_task, launch,
    new_drive,
};
use super::host_error::{new_cancelled, port_error_from_py, port_error_into_py};
use super::loop_queue::queue_for;
use super::profile::Span;
use super::sync_cell::SyncCell;
use super::turn_task::Inline;
use protocore::ports::DriveScope;

/// What an awaitable of the stream is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// `turn.next()`: the next event, or `StopAsyncIteration`.
    Next,
    /// `turn.close()`: run the turn's `finally` part, refuse its events.
    Close,
    /// A coroutine over a native body: its value.
    Await,
}

/// How the awaiting task resumed us.
pub(crate) enum Resume {
    Send,
    Throw(PyErr),
}

/// What one step of an awaitable ends with.
pub(crate) enum Outcome {
    /// Suspend the task on this (a future, or what a host coroutine yielded).
    Yield(Py<PyAny>),
    /// The awaitable's value: an event, or a coroutine's result.
    Item(Py<PyAny>),
    /// The stream (or the close) is over.
    End,
    Raise(PyErr),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    NotStarted,
    Running,
    Done,
}

struct Stepping {
    ctl: Arc<CallCtl>,
    iter: Py<PyAny>,
    finish: FinishCall,
    cancel_thrown: bool,
}

struct State {
    phase: Phase,
    body: Option<Box<dyn TurnBody>>,
    drive: Option<Drive>,
    pending_ack: Option<handoff::Sender<bool>>,
    stepping: Option<Stepping>,
    saved_cancel: Option<PyErr>,
    /// When the consumer's task last came back from a suspension: the
    /// start of the step of the loop it is running in.
    running_since: Option<std::time::Instant>,
    /// The drive whose call into the host made this awaitable, when it was
    /// made inside the step of one.
    made_in: Option<Drive>,
}

/// The Python objects a stream holds that a cycle can run through: the
/// consumer's event loop and its task. Apart from [`State`], which a shared
/// reference cannot read, so the collector reads these.
#[derive(Default)]
struct Held {
    event_loop: Option<Py<PyAny>>,
    /// The task that made the first step, by a weak reference: a task that
    /// keeps the stream it stepped (its result, an attribute) is then no
    /// cycle, and goes with its last reference, as the pin's task that keeps
    /// the async generator it stepped does - not at the collector's next
    /// pass, which on an interpreter with an incremental collector may be
    /// thousands of turns later. A task that takes no weak reference (a
    /// host's task factory may make such tasks) is held as it is.
    task: Option<super::drive::ConsumerTask>,
    /// The drive this stream made: what it keeps of the consumer's contexts
    /// is the stream's to tell the collector of
    /// ([`DriveShared::trace_contexts`](super::drive::DriveShared::trace_contexts)).
    drive: Option<Drive>,
}

/// A native turn as the consumer sees it.
#[pyclass(module = "protocore.native", name = "TurnStream")]
pub(crate) struct TurnStream {
    state: SyncCell<State>,
    held: Held,
}

impl crate::gc::Trace for Held {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        self.event_loop.trace(visit)?;
        if let Some(task) = &self.task {
            task.trace_strong(visit)?;
        }
        match &self.drive {
            Some(drive) => drive.trace_contexts(visit),
            None => Ok(()),
        }
    }
}

/// What the collector sees of a stream: its event loop and task, and the
/// consumer's contexts its drive keeps ([`Held`]). A clear drops them: a stream the collector clears is garbage
/// nobody awaits again, and what its drive still asks of the host is
/// refused for want of a loop, as it is once the turn has ended.
#[pymethods]
impl TurnStream {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::guarded(|| crate::gc::Trace::trace(&self.held, &visit))
    }

    fn __clear__(&mut self) {
        drop(std::mem::take(&mut self.held));
    }
}

impl TurnStream {
    pub(crate) fn new(body: Box<dyn TurnBody>) -> Self {
        Self {
            state: SyncCell::new(State {
                phase: Phase::NotStarted,
                body: Some(body),
                drive: None,
                pending_ack: None,
                stepping: None,
                saved_cancel: None,
                running_since: None,
                made_in: stepped_now(),
            }),
            held: Held::default(),
        }
    }
}

fn with<R>(slf: &Bound<'_, TurnStream>, f: impl FnOnce(&mut State) -> R) -> R {
    let mut this = slf.borrow_mut();
    f(this.state.get_mut())
}

fn event_loop(slf: &Bound<'_, TurnStream>) -> Option<Py<PyAny>> {
    let py = slf.py();
    slf.borrow()
        .held
        .event_loop
        .as_ref()
        .map(|l| l.clone_ref(py))
}

#[pymethods]
impl TurnStream {
    /// The awaitable of the next event.
    fn next(slf: &Bound<'_, Self>) -> PyResult<Py<super::turn_next::TurnNext>> {
        super::turn_next::TurnNext::make(slf, Mode::Next)
    }

    /// The awaitable that closes the stream: the turn runs its `finally`
    /// part (host calls in it are served), emits nothing more, and ends.
    fn close(slf: &Bound<'_, Self>) -> PyResult<Py<super::turn_next::TurnNext>> {
        super::turn_next::TurnNext::make(slf, Mode::Close)
    }

    /// Throw `exc` in at the event the turn is waiting to hand on (what
    /// `athrow` of the reference's generator raises at its `yield`), and
    /// give the awaitable of what comes next. `None` when no event is
    /// waiting (the turn has not started, or ended): there is no `yield` to
    /// raise it at.
    fn throw(
        slf: &Bound<'_, Self>,
        exc: &Bound<'_, PyAny>,
    ) -> PyResult<Option<Py<super::turn_next::TurnNext>>> {
        let py = slf.py();
        let taken = with(slf, |s| {
            if s.phase != Phase::Running || s.pending_ack.is_none() {
                return None;
            }
            Some((s.pending_ack.take(), s.drive.clone()))
        });
        let Some((Some(ack), Some(drive))) = taken else {
            return Ok(None);
        };
        let thrown = port_error_from_py(py, PyErr::from_value(exc.clone()));
        drive.thrown.with(|slot| *slot = Some(thrown));
        drive.closed.store(true, Ordering::Release);
        let _ = ack.send(false);
        super::turn_next::TurnNext::make(slf, Mode::Next).map(Some)
    }

    /// The task that made the first step (`asyncio.current_task()` there).
    #[getter]
    fn task(slf: &Bound<'_, Self>) -> Option<Py<PyAny>> {
        let py = slf.py();
        slf.borrow()
            .held
            .task
            .as_ref()
            .and_then(|t| t.task(py))
            .map(Bound::unbind)
    }

    /// Whether the turn has ended and its end was delivered.
    #[getter]
    fn done(slf: &Bound<'_, Self>) -> bool {
        with(slf, |s| s.phase == Phase::Done)
    }

    /// Whether the turn was started.
    #[getter]
    fn started(slf: &Bound<'_, Self>) -> bool {
        with(slf, |s| s.phase != Phase::NotStarted)
    }
}

impl Drop for TurnStream {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        if let Some(ack) = state.pending_ack.take() {
            let _ = ack.send(false);
        }
        state.stepping = None;
        if let Some(drive) = state.drive.take()
            && state.phase != Phase::Done
        {
            drive.orphan();
        }
    }
}

enum IterStep {
    Yield(Py<PyAny>),
    Return(Py<PyAny>),
    Raise(PyErr),
}

thread_local! {
    /// The drives whose call into the host is being stepped on this thread
    /// right now, the innermost last: code of the host that begins to await
    /// a native awaitable does so inside the step of the last one.
    static STEPPED: std::cell::RefCell<Vec<Drive>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The drive whose call into the host is being stepped right now, if the
/// running code is inside such a step.
fn stepped_now() -> Option<Drive> {
    STEPPED.with(|stack| stack.borrow().last().cloned())
}

/// Run `f` as code of a call into the host `drive` steps: what it begins to
/// await, or makes to be awaited, was made inside that drive's step.
fn in_step_of<R>(drive: Option<&Drive>, f: impl FnOnce() -> R) -> R {
    struct Stepped(bool);
    impl Drop for Stepped {
        fn drop(&mut self) {
            if self.0 {
                STEPPED.with(|stack| stack.borrow_mut().pop());
            }
        }
    }
    let _stepped = Stepped(match drive {
        Some(drive) => {
            STEPPED.with(|stack| stack.borrow_mut().push(drive.clone()));
            true
        }
        None => false,
    });
    f()
}

fn step_iter(
    py: Python<'_>,
    drive: Option<&Drive>,
    iter: &Bound<'_, PyAny>,
    resume: Resume,
) -> IterStep {
    let res = in_step_of(drive, || match resume {
        Resume::Send => iter.call_method1("send", (py.None(),)),
        Resume::Throw(err) => iter.call_method1("throw", (err.into_value(py),)),
    });
    match res {
        Ok(yielded) => IterStep::Yield(yielded.unbind()),
        Err(err) if err.is_instance_of::<PyStopIteration>(py) => {
            let value = err
                .value(py)
                .getattr("value")
                .map(Bound::unbind)
                .unwrap_or_else(|_| py.None());
            IterStep::Return(value)
        }
        Err(err) => IterStep::Raise(err),
    }
}

/// Start the turn on the first step: take the running loop and task, make
/// the drive, admit, launch.
fn start(slf: &Bound<'_, TurnStream>) -> Result<(), PyErr> {
    let py = slf.py();
    let asyncio = py.import("asyncio")?;
    let event_loop = asyncio.call_method0("get_running_loop")?;
    let task = asyncio.call_method0("current_task")?;
    let queue = queue_for(py, &event_loop)?;
    let body = with(slf, |s| s.body.take());
    let Some(mut body) = body else {
        return Err(PyRuntimeError::new_err(
            "the native turn was already started",
        ));
    };
    // An awaitable that waits for the turn whose call made it, awaited by
    // another task while that call is still being stepped: the turn's
    // consumer is inside the call and cannot come here.
    let made_in = with(slf, |s| s.made_in.take());
    if body.asks_its_maker()
        && let Some(maker) = &made_in
        && maker.steps_a_call()
        && !maker.consumed_by(&task)
    {
        with(slf, |s| s.phase = Phase::Done);
        return Err(crate::surface::unbuilt::UnbuiltError::new_err(
            "awaiting the next_ of an around handler from a task other than the one the handler \
             runs in is not built yet: its native translation (area bridge) has not landed in \
             this wheel",
        ));
    }
    let drive = new_drive(queue, body.events());
    drive.step_clock.restart();
    drive.set_consumer_task((!task.is_none()).then(|| super::drive::ConsumerTask::new(&task)));
    // Begun inside a call of the host another drive's consumer - this very
    // task - is stepping: that drive's calls are made here meanwhile.
    if let Some(outer) = stepped_now() {
        outer.lend(&drive);
    }
    let admitted = body.admit(py);
    {
        let mut this = slf.borrow_mut();
        this.held.event_loop = Some(event_loop.unbind());
        this.held.drive = Some(drive.clone());
        this.held.task = if task.is_none() {
            None
        } else {
            Some(super::drive::ConsumerTask::task_only(&task))
        };
    }
    if let Err(err) = admitted {
        with(slf, |s| s.phase = Phase::Done);
        return Err(err);
    }
    launch(slf.py(), body, drive.clone())?;
    drive.step_clock.lap(Span::Start);
    with(slf, |s| {
        s.drive = Some(drive);
        s.phase = Phase::Running;
    });
    Ok(())
}

/// The first step of an awaitable: what its mode does before any request.
fn begin(slf: &Bound<'_, TurnStream>, mode: Mode) -> Option<Outcome> {
    let phase = with(slf, |s| s.phase);
    match (mode, phase) {
        (Mode::Next | Mode::Await, Phase::NotStarted) => match start(slf) {
            Ok(()) => None,
            Err(err) => Some(Outcome::Raise(err)),
        },
        (Mode::Next, Phase::Running) => {
            if let Some(ack) = with(slf, |s| s.pending_ack.take()) {
                let _ = ack.send(true);
            }
            None
        }
        (Mode::Next, Phase::Done) => Some(Outcome::End),
        (Mode::Await, _) => Some(Outcome::Raise(PyRuntimeError::new_err(
            "cannot reuse an already awaited native coroutine",
        ))),
        (Mode::Close, Phase::NotStarted) => {
            with(slf, |s| {
                s.phase = Phase::Done;
                s.body = None;
            });
            Some(Outcome::End)
        }
        (Mode::Close, Phase::Done) => Some(Outcome::End),
        (Mode::Close, Phase::Running) => {
            let (ack, drive) = with(slf, |s| (s.pending_ack.take(), s.drive.clone()));
            if let Some(drive) = drive {
                drive.closed.store(true, Ordering::Release);
            }
            if let Some(ack) = ack {
                let _ = ack.send(false);
            }
            None
        }
    }
}

/// A cancellation thrown at the consumer while it waits on the native turn.
fn cancel_native(slf: &Bound<'_, TurnStream>, exc: PyErr) {
    let py = slf.py();
    let drive = with(slf, |s| {
        let previous = s.saved_cancel.take();
        if let Some(previous) = previous
            && exc
                .value(py)
                .getattr("__context__")
                .is_ok_and(|c| c.is_none())
        {
            exc.set_context(py, Some(previous));
        }
        s.saved_cancel = Some(exc);
        s.drive.clone()
    });
    if let Some(drive) = drive {
        drive.refuse_events.store(true, Ordering::Release);
        drive.cancel().request();
    }
}

fn chain(py: Python<'_>, err: PyErr, saved: Option<PyErr>) -> PyErr {
    if let Some(saved) = saved {
        let same = err.value(py).is(saved.value(py));
        if !same
            && err
                .value(py)
                .getattr("__context__")
                .is_ok_and(|c| c.is_none())
        {
            err.set_context(py, Some(saved));
        }
    }
    err
}

/// The end of the turn as the awaitable of `mode` reports it.
fn end(slf: &Bound<'_, TurnStream>, mode: Mode, result: DriveResult) -> Outcome {
    let py = slf.py();
    let (saved, drive) = with(slf, |s| {
        s.phase = Phase::Done;
        (s.saved_cancel.take(), s.drive.take())
    });
    // Nobody steps the drive from here: what the turn left running calls
    // the host through the loop.
    let mut untaken = None;
    if let Some(drive) = drive {
        drive.release(py);
        untaken = drive.thrown.with(Option::take);
    }
    // A throw the turn ended under without taking it (it was closed at
    // that event instead) leaves the generator with the thrown exception,
    // as a `yield` that raised it does.
    if let Some(thrown) = untaken
        && matches!(result, Ok(_) | Err(TurnFailure::Closed))
    {
        return Outcome::Raise(port_error_into_py(py, &thrown));
    }
    match result {
        Ok(value) => {
            if let Some(saved) = saved {
                return Outcome::Raise(saved);
            }
            match mode {
                Mode::Await => match value {
                    Some(value) => match value.into_py(py) {
                        Ok(v) => Outcome::Item(v),
                        Err(e) => Outcome::Raise(e),
                    },
                    None => Outcome::Item(py.None()),
                },
                Mode::Next | Mode::Close => Outcome::End,
            }
        }
        Err(TurnFailure::Cancelled) => match (saved, mode) {
            (Some(saved), _) => Outcome::Raise(saved),
            (None, Mode::Close) => Outcome::End,
            (None, _) => Outcome::Raise(new_cancelled(py)),
        },
        Err(TurnFailure::Closed) => match saved {
            Some(saved) => Outcome::Raise(saved),
            None => Outcome::End,
        },
        Err(TurnFailure::Port(err)) => {
            Outcome::Raise(chain(py, port_error_into_py(py, &err), saved))
        }
        Err(TurnFailure::Raise(make)) => Outcome::Raise(chain(py, make(py), saved)),
        Err(TurnFailure::Panic(msg)) => {
            Outcome::Raise(chain(py, PanicException::new_err(msg), saved))
        }
    }
}

fn set_inline(drive: &Option<Drive>, value: Option<(u64, Option<Py<PyAny>>)>) {
    if let Some(drive) = drive {
        // The previous object is released after the lock: with the GIL held
        // its decref runs at once, and a finaliser it runs must not find the
        // slot locked.
        let previous = drive.slot.with(|s| std::mem::replace(&mut s.inline, value));
        drop(previous);
    }
}

/// Make a separate host task in the consumer's task (so it copies the
/// consumer's context, as `ensure_future` does) and report its end through
/// `finish`.
fn spawn_task(
    py: Python<'_>,
    event_loop: &Bound<'_, PyAny>,
    make: super::drive::MakeCall,
    finish: FinishCall,
    ctl: Arc<CallCtl>,
) {
    let coro = match make(py) {
        Ok(c) => c,
        Err(err) => return finish(py, Err(err)),
    };
    let task = match event_loop.call_method1("create_task", (coro,)) {
        Ok(t) => t,
        Err(err) => return finish(py, Err(err)),
    };
    attach_task(py, &task, finish, &ctl);
}

/// One step of an awaitable of `slf` in `mode`. While it runs the consumer
/// is in its step: the turn is the consumer's to poll, and is handed back
/// to the runtime when the step ends, whatever it ends with.
pub(crate) fn step(
    slf: &Bound<'_, TurnStream>,
    mode: Mode,
    first: bool,
    resume: Resume,
) -> Outcome {
    let mut in_step = InStep {
        drive: with(slf, |s| s.drive.clone()),
        comes_back: false,
    };
    if let Some(drive) = &in_step.drive {
        drive.enter_step();
    }
    step_in(slf, mode, first, resume, &mut in_step)
}

/// The consumer's step, left when this is dropped.
struct InStep {
    drive: Option<Drive>,
    /// The step only lets the loop's other tasks run and comes back in the
    /// loop's next iteration: the turn stays the consumer's.
    comes_back: bool,
}

impl Drop for InStep {
    fn drop(&mut self) {
        if let Some(drive) = &self.drive {
            if self.comes_back {
                drive.pause_step();
            } else {
                drive.leave_step();
            }
        }
    }
}

fn step_in(
    slf: &Bound<'_, TurnStream>,
    mode: Mode,
    first: bool,
    resume: Resume,
    in_step: &mut InStep,
) -> Outcome {
    let py = slf.py();
    with(slf, |s| {
        // A resumption is a new step of the task; a first step of a new
        // awaitable may continue the step that made it.
        if !first || s.running_since.is_none() {
            s.running_since = Some(std::time::Instant::now());
        }
    });
    let clock = with(slf, |s| s.drive.clone());
    if let Some(drive) = &clock {
        drive
            .step_clock
            .lap(if first { Span::Consumer } else { Span::Asleep });
        // The consumer's own code ran since its last step.
        drive.after_host(py);
    }
    if first {
        if mode == Mode::Next {
            crate::log_bridge::refresh_levels(py);
        }
        if let Some(outcome) = begin(slf, mode) {
            return outcome;
        }
        match &clock {
            Some(drive) => drive.step_clock.lap(Span::StepToAck),
            None => {
                // The turn this very step started.
                if let Some(drive) = with(slf, |s| s.drive.clone()) {
                    drive.enter_step();
                    in_step.drive = Some(drive);
                }
            }
        }
    }
    drop(clock);
    let mut resume = Some(resume);
    loop {
        // A host coroutine being stepped gets the resumption.
        if let Some(mut st) = with(slf, |s| s.stepping.take()) {
            let mut how = resume.take().unwrap_or(Resume::Send);
            if matches!(how, Resume::Send)
                && st.ctl.cancel_requested.load(Ordering::Acquire)
                && !st.cancel_thrown
            {
                st.cancel_thrown = true;
                how = Resume::Throw(new_cancelled(py));
            } else if matches!(how, Resume::Throw(_))
                && st.ctl.cancel_requested.load(Ordering::Acquire)
            {
                // The cancellation the turn asked for, arriving through the
                // future the coroutine waited on: delivered, not again.
                st.cancel_thrown = true;
            }
            let drive = with(slf, |s| s.drive.clone());
            let stepped = step_iter(py, drive.as_ref(), st.iter.bind(py), how);
            if !matches!(stepped, IterStep::Yield(_))
                && let Some(drive) = &drive
            {
                // The call returned: the task is inside no awaitable it
                // began in it any more.
                drive.take_back();
            }
            match stepped {
                IterStep::Yield(yielded) => {
                    let id = st.ctl.id;
                    set_inline(&drive, Some((id, Some(yielded.clone_ref(py)))));
                    with(slf, |s| s.stepping = Some(st));
                    return Outcome::Yield(yielded);
                }
                IterStep::Return(value) => {
                    set_inline(&drive, None);
                    (st.finish)(py, Ok(value));
                }
                IterStep::Raise(err) => {
                    set_inline(&drive, None);
                    (st.finish)(py, Err(err));
                }
            }
            if let Some(drive) = &drive {
                drive.step_clock.lap(Span::InlineCall);
            }
            continue;
        }
        // Otherwise the task was waiting on the turn itself.
        if let Some(how) = resume.take() {
            let drive = with(slf, |s| s.drive.clone());
            if let Some(drive) = &drive {
                // Released after the lock (see `set_inline`).
                let previous = drive.slot.with(|s| s.waiting.take());
                drop(previous);
            }
            if let Resume::Throw(exc) = how {
                cancel_native(slf, exc);
            }
        }
        let Some(drive) = with(slf, |s| s.drive.clone()) else {
            return Outcome::End;
        };
        #[cfg(feature = "rt-testing")]
        super::testing::settle_before_pop(&drive);
        // What the turn queued for the loop before its next request - its
        // log records, the jobs it made on the loop - runs before the
        // request is taken, as the wake-up that brings the request would
        // have run it: the turn may push both while this task still steps
        // (its first step, the step that answered an event).
        if drive.queue.has_jobs() {
            drive.step_clock.lap(Span::RequestWait);
            drive.queue.pump(py);
            // The log records the turn wrote went to the host's handlers.
            drive.after_host(py);
            drive.step_clock.lap(Span::Pump);
        }
        let refuse = mode != Mode::Next
            || drive.closed.load(Ordering::Acquire)
            || drive.refuse_events.load(Ordering::Acquire);
        let request = drive.pop();
        if request.is_some() {
            drive.step_clock.lap(Span::RequestWait);
            // Whatever it is, code of the host runs next.
            drive.before_host(py);
        }
        match request {
            Some(Request::Event { event, ack }) => {
                if refuse {
                    let _ = ack.send(false);
                    continue;
                }
                match event.into_py(py) {
                    Ok(obj) => {
                        with(slf, |s| s.pending_ack = Some(ack));
                        drive.step_clock.lap(Span::EventToPy);
                        return Outcome::Item(obj);
                    }
                    Err(err) => {
                        let _ = ack.send(false);
                        return Outcome::Raise(err);
                    }
                }
            }
            Some(Request::Inline {
                make, finish, ctl, ..
            }) => {
                if ctl.cancel_requested.load(Ordering::Acquire) {
                    finish(py, Err(new_cancelled(py)));
                    continue;
                }
                // A sync callable runs in this step too: an awaitable it
                // makes (`next_()` of an around handler handed to
                // `ensure_future`) was made inside the call.
                let made = match in_step_of(Some(&drive), || make(py)) {
                    Ok(made) => made,
                    Err(err) => {
                        finish(py, Err(err));
                        continue;
                    }
                };
                let made = made.bind(py);
                if made.hasattr("__await__").unwrap_or(false) {
                    match made.call_method0("__await__") {
                        Ok(iter) => {
                            // This drive's step makes the call, whichever
                            // drive asked for it.
                            ctl.server.with(|s| *s = Some(drive.clone()));
                            set_inline(&Some(drive.clone()), Some((ctl.id, None)));
                            with(slf, |s| {
                                s.stepping = Some(Stepping {
                                    ctl,
                                    iter: iter.unbind(),
                                    finish,
                                    cancel_thrown: false,
                                })
                            });
                            resume = Some(Resume::Send);
                        }
                        Err(err) => finish(py, Err(err)),
                    }
                } else {
                    finish(py, Ok(made.clone().unbind()));
                    drive.step_clock.lap(Span::InlineCall);
                }
            }
            Some(Request::Spawn { make, finish, ctl }) => {
                let event_loop = event_loop(slf);
                match event_loop {
                    Some(event_loop) => spawn_task(py, event_loop.bind(py), make, finish, ctl),
                    None => finish(
                        py,
                        Err(PyRuntimeError::new_err("the drive has no event loop")),
                    ),
                }
            }
            Some(Request::Done(result)) => return end(slf, mode, result),
            None => {
                // The turn has nothing for the consumer yet. Within the
                // step's budget the consumer polls it right here, or spins
                // for the request of a worker that is polling it.
                let within_budget = with(slf, |s| {
                    s.running_since
                        .is_some_and(|t| t.elapsed() < super::spin::MAX_STEP_THROUGH_SPINS)
                });
                if within_budget {
                    let moved = match drive.poll_inline() {
                        Inline::Woken => true,
                        Inline::Waits => false,
                        Inline::Remote => drive.spin_for_request(),
                    };
                    drive.step_clock.lap(Span::RequestWait);
                    if moved || drive.has_request() || drive.queue.has_jobs() {
                        continue;
                    }
                }
                let event_loop = event_loop(slf);
                let Some(event_loop) = event_loop else {
                    return Outcome::Raise(PyRuntimeError::new_err("the drive has no event loop"));
                };
                let fut = match event_loop.bind(py).call_method0("create_future") {
                    Ok(f) => f,
                    Err(err) => return Outcome::Raise(err),
                };
                if let Err(err) = fut.setattr("_asyncio_future_blocking", true) {
                    return Outcome::Raise(err);
                }
                let fut = fut.unbind();
                let fresh = fut.clone_ref(py);
                if !within_budget && drive.consumer_polls() && drive.woken() {
                    // The step spent its budget and the turn can go on: the
                    // loop's other tasks get their turn, and the consumer
                    // comes back in the loop's next iteration to poll again.
                    // No thread is woken for that.
                    let previous = drive.slot.with(|s| s.waiting.replace(fresh));
                    drop(previous);
                    let soon = drive
                        .waker_callback(py)
                        .and_then(|wake| event_loop.bind(py).call_method1("call_soon", (wake,)));
                    if let Err(err) = soon {
                        return Outcome::Raise(err);
                    }
                    in_step.comes_back = true;
                    drive.before_host(py);
                    drive.step_clock.lap(Span::RequestWait);
                    return Outcome::Yield(fut);
                }
                // Released after the lock (see `set_inline`).
                let previous = drive.slot.with(|s| s.waiting.replace(fresh));
                drop(previous);
                // From here a request wakes the loop, and the runtime polls
                // the turn. What came before the step was left: within the
                // budget the step goes on with it, past the budget the loop
                // is woken for it and gets its other tasks' turn first.
                drive.leave_step();
                if drive.has_request() || drive.queue.has_jobs() || drive.woken() {
                    if within_budget {
                        drive.enter_step();
                        let withdrawn = drive.slot.with(|s| s.waiting.take());
                        drop(withdrawn);
                        continue;
                    }
                    if drive.has_request() {
                        drive.wake_consumer();
                    }
                }
                // The loop's other tasks run next.
                drive.before_host(py);
                drive.step_clock.lap(Span::RequestWait);
                return Outcome::Yield(fut);
            }
        }
    }
}

/// The awaitable was closed (its awaiting coroutine was closed): stop the
/// host coroutine it was stepping.
pub(crate) fn abandon(slf: &Bound<'_, TurnStream>) {
    let py = slf.py();
    if let Some(st) = with(slf, |s| s.stepping.take()) {
        let _ = st.iter.bind(py).call_method0("close");
        (st.finish)(py, Err(new_cancelled(py)));
    }
}

/// `StopIteration(value)` with the value as its one argument: a tuple value
/// must not become the exception's argument list.
pub(crate) fn stop_iteration(value: Py<PyAny>) -> PyErr {
    PyStopIteration::new_err((value,))
}

pub(crate) fn stop_async_iteration() -> PyErr {
    PyStopAsyncIteration::new_err(())
}
