// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An async iterator of the host as a [`PortStream`].
//!
//! No prefetch: `__anext__` is called when the turn asks for the next item
//! and only then, in the consumer's task (the trampoline), so the host's
//! generator runs exactly as far as the reference's `async for` would have
//! driven it. A cancelled `next` is awaited to its end (the host's
//! generator sees the `CancelledError` and finishes its `except`/`finally`)
//! before anything else can be asked of the stream, `aclose()` included:
//! `next` borrows the stream for as long as its future lives.
//!
//! `StopAsyncIteration` is the end. After the end, or after `aclose()`, the
//! stream answers `None` without calling the host.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use protocore::contracts::llm::StreamCutNotice;
use protocore::exec::cancel::Interruptible;
use protocore::ports::drive::{CallCx, DriveScope, PortStream};
use protocore::ports::{PortError, PortFuture, ready};
use pyo3::prelude::*;

use super::convert::FromHost;
use super::host::drive_of;
use crate::bind::contracts_core::stream_cut::close_as_cut;
use crate::rt::host_call::HostCall;
use crate::rt::host_error::port_error_from_py;

/// What one item of the host's stream reads as.
pub(crate) enum Item<T> {
    Value(T),
    /// Not an item of this stream: ask for the next one.
    Skip,
    /// The stream ends here (without asking the host for more).
    End,
}

/// How a stream reads its items: `first` is true for the first item.
pub(crate) type ReadItem<T> = fn(&Bound<'_, PyAny>, bool) -> PyResult<Item<T>>;

/// An async iterator of the host.
pub(crate) struct HostStream<T> {
    it: Arc<Py<PyAny>>,
    read: ReadItem<T>,
    first: bool,
    done: bool,
}

impl<T: Send + 'static> HostStream<T> {
    /// The iterator `it` (what `__aiter__` returned), read by `read`.
    pub(crate) fn new(it: &Bound<'_, PyAny>, read: ReadItem<T>) -> PyResult<Self> {
        let it = if it.hasattr("__anext__")? {
            it.clone()
        } else {
            it.call_method0("__aiter__")?
        };
        Ok(Self {
            it: Arc::new(it.unbind()),
            read,
            first: true,
            done: false,
        })
    }
}

fn anext<T: Send + 'static>(
    scope: &Arc<dyn DriveScope>,
    it: &Arc<Py<PyAny>>,
    read: ReadItem<T>,
    first: bool,
) -> Option<HostCall<Option<Item<T>>>> {
    let drive = scope
        .host()?
        .downcast_ref::<crate::rt::drive::DriveShared>()?;
    let it = it.clone();
    Some(drive.inline(
        move |py| Ok(it.bind(py).call_method0("__anext__")?.unbind()),
        move |py, value| {
            read(&value, first)
                .map(Some)
                .map_err(|err| port_error_from_py(py, err))
        },
    ))
}

const STOP: &str = "builtins.StopAsyncIteration";

/// One `next`: `__anext__` until an item of the stream, the end, or an
/// error.
struct Next<'a, T> {
    scope: Arc<dyn DriveScope>,
    stream: &'a mut HostStream<T>,
    call: Option<HostCall<Option<Item<T>>>>,
}

impl<T: Send + 'static> Future for Next<'_, T> {
    type Output = Result<Option<T>, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        loop {
            let Some(call) = this.call.as_mut() else {
                return Poll::Ready(Ok(None));
            };
            let out = match Pin::new(call).poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(out) => out,
            };
            this.call = None;
            match out {
                Ok(Some(Item::Value(v))) => {
                    this.stream.first = false;
                    return Poll::Ready(Ok(Some(v)));
                }
                Ok(Some(Item::Skip)) => {
                    this.stream.first = false;
                    let s = &*this.stream;
                    this.call = anext(&this.scope, &s.it, s.read, false);
                    if this.call.is_none() {
                        return Poll::Ready(Err(no_drive()));
                    }
                }
                Ok(Some(Item::End)) | Ok(None) => {
                    this.stream.done = true;
                    return Poll::Ready(Ok(None));
                }
                Err(err) if err.is_instance(STOP) => {
                    this.stream.done = true;
                    return Poll::Ready(Ok(None));
                }
                Err(err) => return Poll::Ready(Err(err)),
            }
        }
    }
}

impl<T: Send + 'static> Interruptible for Next<'_, T> {
    fn interrupt(mut self: Pin<&mut Self>) {
        if let Some(call) = self.call.as_mut() {
            Pin::new(call).interrupt();
        }
    }
}

fn no_drive() -> PortError {
    PortError::exception(
        [
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        "an async iterator of the host is iterated only in a drive of the binding",
    )
}

impl<T: Send + 'static> PortStream<T> for HostStream<T> {
    fn next<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, Option<T>> {
        if self.done {
            return ready(Ok(None));
        }
        let scope = cx.scope().clone();
        let Some(call) = anext(&scope, &self.it, self.read, self.first) else {
            return ready(Err(no_drive()));
        };
        Box::pin(Next {
            scope,
            stream: self,
            call: Some(call),
        })
    }

    fn aclose<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, ()> {
        if self.done {
            return ready(Ok(()));
        }
        self.done = true;
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive()));
        };
        let it = self.it.clone();
        Box::pin(drive.inline(
            move |py| {
                let it = it.bind(py);
                if it.hasattr("aclose")? {
                    Ok(it.call_method0("aclose")?.unbind())
                } else {
                    Ok(py.None())
                }
            },
            |_py, _value| Ok(()),
        ))
    }

    fn aclose_cut<'a>(
        &'a mut self,
        cx: &CallCx,
        notice: &'a mut StreamCutNotice,
    ) -> PortFuture<'a, ()> {
        if self.done {
            return ready(Ok(()));
        }
        self.done = true;
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive()));
        };
        let it = self.it.clone();
        let finish_reason = notice.finish_reason.clone();
        let call = drive.inline(
            move |py| Ok(close_as_cut(py, it.bind(py), finish_reason.as_deref())?.unbind()),
            |py, value| {
                let (usage, estimated) = value
                    .extract::<(Bound<'_, PyAny>, bool)>()
                    .map_err(|err| port_error_from_py(py, err))?;
                let usage = Option::<serde_json::Map<String, serde_json::Value>>::from_host(&usage)
                    .map_err(|err| port_error_from_py(py, err))?;
                Ok((usage, estimated))
            },
        );
        Box::pin(CutClose { call, notice })
    }
}

/// What a host's stream recorded on the notice of its close as a stream cut:
/// the usage it accounted for and whether that was an estimate.
type Recorded = (Option<serde_json::Map<String, serde_json::Value>>, bool);

/// `aclose()` of a host's stream under `closing_as_stream_cut(notice)`: the
/// notice is recorded on `notice` once the host's close ended.
struct CutClose<'a> {
    call: HostCall<Recorded>,
    notice: &'a mut StreamCutNotice,
}

impl Future for CutClose<'_> {
    type Output = Result<(), PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        match Pin::new(&mut this.call).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Ready(Ok((usage, estimated))) => {
                this.notice.usage = usage;
                this.notice.estimated = estimated;
                Poll::Ready(Ok(()))
            }
        }
    }
}

impl Interruptible for CutClose<'_> {
    fn interrupt(mut self: Pin<&mut Self>) {
        Pin::new(&mut self.call).interrupt();
    }
}

/// Items converted by [`super::convert::FromHost`].
pub(crate) fn read_value<T: super::convert::FromHost>(
    value: &Bound<'_, PyAny>,
    _first: bool,
) -> PyResult<Item<T>> {
    T::from_host(value).map(Item::Value)
}
