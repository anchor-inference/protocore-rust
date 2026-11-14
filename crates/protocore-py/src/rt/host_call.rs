// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A call into the host as the turn awaits it.
//!
//! Two kinds, as in the reference:
//!
//! * **inline** - what the reference awaits in the body of the turn (a tool
//!   without `cancel_event`, a hook, a policy, a store): the consuming task
//!   runs it itself ([`super::turn_stream`]). Interrupting it throws a
//!   `CancelledError` into the host's coroutine - on the future it waits on,
//!   so its `except`/`finally` run - and the call is awaited to its end;
//! * **task** - where the reference makes a task of its own (a tool raced
//!   with `cancel_event`, the branches of `gather`, the history persister,
//!   `shield(retire_own_background_work())`): `loop.create_task(...)` in the
//!   consumer's task, so the task copies the consumer's context the way
//!   `ensure_future` does. Interrupting it is `task.cancel()`.
//!
//! A call starts when it is first polled, as a coroutine of the host starts
//! when it is awaited or made a task: an inline call first polled by code of
//! a branch of a gather (`protocore::exec::join::current_branch`) becomes a
//! task of the host for that branch, as the branch is a task in the
//! reference; a call never polled never reaches the host.
//!
//! Both are [`Interruptible`]: `exec::cancel::cancellable_task`,
//! `exec::timeout::timeout_task` and `exec::join` cancel *and wait* for them,
//! and a value the host returns after swallowing the cancellation is the
//! outcome, as in asyncio. A call made inside a `exec::cancel::Native`
//! (a native branch of a gather) registers with it, so cancelling the branch
//! asks the call to stop and waits for it too. Dropping a call that has not
//! ended cancels it without waiting; outside unwinding that is a mistake of
//! the caller, which a debug build asserts.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};

use super::handoff;
use protocore::exec::cancel::Interruptible;
use protocore::ports::PortError;
use pyo3::prelude::*;

use super::drive::{CallCtl, Drive, WATCHDOG};
use super::runtime::on_runtime_thread;

/// Which kind of call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CallKind {
    Inline,
    Task,
}

/// What puts a call on its way at the first poll, given the branch of a
/// gather that polls it; it says which kind of call it made.
pub(crate) type Start = Box<dyn FnOnce(Option<u64>) -> CallKind + Send>;

/// A call into the host the turn waits for.
pub(crate) struct HostCall<T> {
    drive: Drive,
    ctl: Arc<CallCtl>,
    rx: handoff::Receiver<Result<T, PortError>>,
    start: Option<Start>,
    /// What asks the host's code to stop, made when the call starts and
    /// registered with the native future around it, if any
    /// (`exec::cancel::register_leaf`): a [`Native`] branch of a gather that
    /// is cancelled asks this call to stop and waits for it.
    ///
    /// [`Native`]: protocore::exec::cancel::Native
    leaf: Option<Arc<CallLeaf>>,
    /// Made at the first poll on a worker: a call polled by the consumer
    /// itself needs no look at whether the consumer is still there.
    watchdog: Option<Pin<Box<tokio::time::Sleep>>>,
    done: bool,
}

/// The cancellation of one started call: one `CancelledError` into the
/// host's code, however many ask for it.
pub(crate) struct CallLeaf {
    drive: Drive,
    ctl: Arc<CallCtl>,
    kind: CallKind,
    delivered: std::sync::atomic::AtomicBool,
}

impl CallLeaf {
    /// Ask the host's code to stop: one `CancelledError` into it.
    fn deliver_cancel(&self) {
        if self.delivered.swap(true, Ordering::AcqRel) {
            return;
        }
        self.ctl.cancel_requested.store(true, Ordering::Release);
        let ctl = self.ctl.clone();
        match self.kind {
            CallKind::Inline => {
                let drive = self.drive.clone();
                let id = ctl.id;
                self.drive.on_loop(move |py| {
                    // The drive whose step makes the call holds the future
                    // its coroutine waits on.
                    let drive = ctl.server.with(|s| s.clone()).unwrap_or(drive);
                    let fut = drive.slot.with(|s| match &s.inline {
                        Some((current, Some(fut))) if *current == id => Some(fut.clone_ref(py)),
                        _ => None,
                    });
                    // A call the loop answered itself, the drive having no
                    // consumer any more, is a task of the host.
                    let fut =
                        fut.or_else(|| ctl.task.with(|t| t.as_ref().map(|t| t.clone_ref(py))));
                    if let Some(fut) = fut {
                        let _ = fut.bind(py).call_method0("cancel");
                    }
                });
            }
            CallKind::Task => {
                self.drive.on_loop(move |py| {
                    let task = ctl.task.with(|t| t.as_ref().map(|t| t.clone_ref(py)));
                    if let Some(task) = task {
                        let _ = task.bind(py).call_method0("cancel");
                    }
                });
            }
        }
    }
}

impl protocore::exec::cancel::InterruptLeaf for CallLeaf {
    fn interrupt_leaf(&self) {
        self.deliver_cancel();
    }
}

impl<T> HostCall<T> {
    pub(crate) fn new(
        drive: Drive,
        ctl: Arc<CallCtl>,
        rx: handoff::Receiver<Result<T, PortError>>,
        start: Start,
    ) -> Self {
        Self {
            drive,
            ctl,
            rx,
            start: Some(start),
            leaf: None,
            watchdog: None,
            done: false,
        }
    }

    fn deliver_cancel(&self) {
        if let Some(leaf) = &self.leaf {
            leaf.deliver_cancel();
        }
    }
}

impl<T> Future for HostCall<T> {
    type Output = Result<T, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        if this.done {
            return Poll::Ready(Err(this.drive.gone().into_port()));
        }
        if let Some(start) = this.start.take() {
            let kind = start(protocore::exec::join::current_branch());
            let leaf = Arc::new(CallLeaf {
                drive: this.drive.clone(),
                ctl: this.ctl.clone(),
                kind,
                delivered: std::sync::atomic::AtomicBool::new(false),
            });
            let weak: std::sync::Weak<dyn protocore::exec::cancel::InterruptLeaf> =
                Arc::downgrade(&leaf) as _;
            protocore::exec::cancel::register_leaf(weak);
            this.leaf = Some(leaf);
        }
        if let Poll::Ready(answer) = Pin::new(&mut this.rx).poll(cx) {
            this.done = true;
            this.drive.turn_clock.lap(super::profile::Span::InlineWait);
            return Poll::Ready(answer.unwrap_or_else(|_| Err(this.drive.gone().into_port())));
        }
        if !on_runtime_thread() {
            return Poll::Pending;
        }
        let watchdog = this
            .watchdog
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(WATCHDOG)));
        while watchdog.as_mut().poll(cx).is_ready() {
            if let Some(err) = this.drive.abandoned() {
                this.done = true;
                return Poll::Ready(Err(err.into_port()));
            }
            let next = tokio::time::Instant::now() + WATCHDOG;
            watchdog.as_mut().reset(next);
        }
        Poll::Pending
    }
}

impl<T> Interruptible for HostCall<T> {
    fn interrupt(self: Pin<&mut Self>) {
        if self.done {
            return;
        }
        if self.start.is_some() {
            // Not started: the host's code, once it is asked for, is
            // cancelled before it runs.
            self.ctl.cancel_requested.store(true, Ordering::Release);
            return;
        }
        self.deliver_cancel();
    }
}

impl<T> Drop for HostCall<T> {
    fn drop(&mut self) {
        if self.done || self.start.is_some() {
            return;
        }
        if !std::thread::panicking() {
            debug_assert!(
                self.drive.orphaned.load(Ordering::Acquire),
                "a call into the host was dropped before it ended; await it with cancellable_task, timeout_task or join"
            );
        }
        self.deliver_cancel();
    }
}
